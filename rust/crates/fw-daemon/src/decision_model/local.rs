use super::{Backend, DecisionBackendKind, Question};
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
    fn predict(&self, q: &Question) -> Option<(String, f64)> {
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
                return decode(&serde_json::from_slice(&buf[start..end]).ok()?);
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
    let encoded = serde_json::to_string(&answer.label).ok()?;
    let start = content.rfind(&encoded)? + 1;
    let end = start + encoded.len() - 2;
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
