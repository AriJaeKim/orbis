use super::{Backend, DecisionBackendKind, Prediction, Question};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::{Ipv4Addr, TcpStream},
    time::{Duration, Instant},
};

const TIMEOUT: Duration = Duration::from_secs(3);
const MAX_RESPONSE: usize = 65536;
const MAX_REQUEST: usize = 131072;
const MAX_TOKENS: u32 = 64;
const HEADER_COUNT: usize = 64;

/// OpenAI-compatible loopback server. Unsupported framing or missing token
/// evidence is an abstention. No redirects, proxies or DNS resolution.
pub struct LocalLlmLogprobClassifier {
    pub port: u16,
    pub model: String,
}
impl Backend for LocalLlmLogprobClassifier {
    const KIND: DecisionBackendKind = DecisionBackendKind::LocalLlm;
    const MIN_CONFIDENCE: f64 = super::MIN_CONFIDENCE_THRESHOLD;
    fn predict(&self, q: &Question) -> Option<Prediction> {
        if self.model.len() > super::MAX_LABEL_BYTES {
            return None;
        }
        let body=serde_json::to_string(&json!({
"model":self.model,"temperature":0,"max_tokens":MAX_TOKENS,"logprobs":true,
"messages":[{"role":"system","content":"Classify the prompt using the supplied label enum."},{"role":"user","content":q.prompt}],
"response_format":{"type":"json_schema","json_schema":{"name":"route","strict":true,"schema":{
"type":"object","properties":{"label":{"type":"string","enum":q.allowed_labels}},"required":["label"],"additionalProperties":false}}}
})).ok()?;
        if body.len() > MAX_REQUEST {
            return None;
        }
        let deadline = Instant::now() + TIMEOUT;
        let mut stream =
            TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, self.port).into(), TIMEOUT).ok()?;
        let request = format!(
            "POST /v1/chat/completions HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
            self.port,
            body.len(),
            body
        );
        let mut remaining = request.as_bytes();
        while !remaining.is_empty() {
            stream
                .set_write_timeout(Some(deadline.checked_duration_since(Instant::now())?))
                .ok()?;
            let n = stream.write(remaining).ok()?;
            if n == 0 {
                return None;
            }
            remaining = &remaining[n..];
        }
        let mut buf = vec![0; MAX_RESPONSE];
        let mut used = 0;
        let mut offset = None;
        loop {
            stream
                .set_read_timeout(Some(deadline.checked_duration_since(Instant::now())?))
                .ok()?;
            let n = stream.read(&mut buf[used..]).ok()?;
            if n == 0 {
                return None;
            }
            used += n;
            if offset.is_none() {
                let mut headers = [httparse::EMPTY_HEADER; HEADER_COUNT];
                let mut response = httparse::Response::new(&mut headers);
                if let httparse::Status::Complete(start) = response.parse(&buf[..used]).ok()? {
                    if response.code != Some(200)
                        || response
                            .headers
                            .iter()
                            .any(|h| h.name.eq_ignore_ascii_case("transfer-encoding"))
                    {
                        return None;
                    }
                    let mut lengths = response
                        .headers
                        .iter()
                        .filter(|h| h.name.eq_ignore_ascii_case("content-length"));
                    let size = std::str::from_utf8(lengths.next()?.value)
                        .ok()?
                        .parse::<usize>()
                        .ok()?;
                    if lengths.next().is_some() || size > MAX_RESPONSE - start {
                        return None;
                    }
                    offset = Some((start, start + size));
                }
            }
            if let Some((start, end)) = offset
                && used >= end
            {
                let (label, confidence) = decode(&serde_json::from_slice(&buf[start..end]).ok()?)?;
                return Some(Prediction {
                    label,
                    confidence: Some(confidence),
                });
            }
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    label: String,
}
/// Sum log probabilities for tokens overlapping the label, excluding
/// unrelated JSON syntax. Require exact reconstruction of the answer.
pub(super) fn decode(value: &Value) -> Option<(String, f64)> {
    let choice = &value["choices"][0];
    if choice["finish_reason"] != "stop" {
        return None;
    }
    let content = choice["message"]["content"].as_str()?;
    let answer: Answer = serde_json::from_str(content).ok()?;
    let (start, end) = label_value_span(content)?;
    let mut pos = 0;
    let mut sum = 0.;
    for entry in choice["logprobs"]["content"].as_array()? {
        let token = entry["token"].as_str()?;
        let lp = entry["logprob"].as_f64()?;
        if token.is_empty() || !content.get(pos..)?.starts_with(token) || !lp.is_finite() || lp > 0.
        {
            return None;
        }
        let next = pos + token.len();
        if next > start && pos < end {
            sum += lp
        }
        pos = next;
    }
    (pos == content.len() && sum.is_finite()).then(|| (answer.label, sum.exp()))
}

/// Locate the inner byte span of the JSON string value for `"label"` after `:`,
/// avoiding false matches against the `"label"` property key when values use escapes.
fn label_value_span(content: &str) -> Option<(usize, usize)> {
    let bytes = content.as_bytes();
    let mut i = 0;
    let skip_ws = |mut idx: usize| {
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        idx
    };
    let scan_str = |start_quote: usize| -> Option<usize> {
        if bytes.get(start_quote) != Some(&b'"') {
            return None;
        }
        let mut idx = start_quote + 1;
        while idx < bytes.len() {
            match bytes[idx] {
                b'\\' => idx = idx.checked_add(2)?,
                b'"' => return Some(idx),
                _ => idx += 1,
            }
        }
        None
    };
    i = skip_ws(i);
    if bytes.get(i) != Some(&b'{') {
        return None;
    }
    i = skip_ws(i + 1);
    let key_end = scan_str(i)?;
    i = skip_ws(key_end + 1);
    if bytes.get(i) != Some(&b':') {
        return None;
    }
    let val_open = skip_ws(i + 1);
    let val_close = scan_str(val_open)?;
    Some((val_open + 1, val_close))
}
