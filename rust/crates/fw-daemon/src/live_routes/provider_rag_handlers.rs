//! HTTP handlers for `/v1/providers/{test,script}` and `/v1/rag/{contents,probe}`.
use super::live_handler::parse_refresh_query;
use super::probes::{
    ALLOWED_PROVIDERS, LocalProviderTester, MAX_PROVIDER_TEST_BODY_BYTES, ProviderTestBackend,
};
use super::rag::{
    MAX_RAG_QUERY_BYTES, RagContentsReport, RagProbeReport, extract_rag_terms,
};
use super::rag_vectors::populate_vector_stats;
use super::services::LiveServices;
use crate::http::{Head, Response, SCHEMA_VERSION, error, json_response};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::json;
use std::path::Path;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderTestRequest {
    provider: String,
}

/// Handle `POST /v1/providers/test`.
pub(crate) fn respond_provider_test(
    head: &Head<'_>,
    live: Option<&LiveServices>,
    skill_dir: Option<&Path>,
    t3_quota: &crate::t3_quota::T3QuotaConfig,
) -> Response {
    if head.query.is_some() {
        return error(400, "unexpected_query");
    }
    if head.body.len() > MAX_PROVIDER_TEST_BODY_BYTES {
        return error(413, "body_too_large");
    }
    let req: ProviderTestRequest = match serde_json::from_slice(head.body) {
        Ok(parsed) => parsed,
        Err(_) => return error(400, "invalid_payload"),
    };
    let provider = req.provider.trim().to_ascii_lowercase();
    let api_id = t3_quota.codex_api_id(&provider);
    if !ALLOWED_PROVIDERS.contains(&provider.as_str()) && api_id.is_none() {
        return json_response(
            400,
            &json!({
                "ok": false,
                "error": "unknown_provider",
                "allowed": ALLOWED_PROVIDERS,
            }),
        );
    }
    let provider = api_id.unwrap_or(&provider).to_owned();
    let result = match live.and_then(|s| s.provider_tester.as_ref()) {
        Some(tester) => tester.test_provider(&provider),
        None => LocalProviderTester::with_skill_dir(skill_dir.map(Path::to_path_buf))
            .test_provider(&provider),
    };
    json_response(200, &json!(result))
}

fn provider_script_command(provider: &str) -> &'static str {
    match provider {
        "bonsai" => "TCP 127.0.0.1:8089",
        "ollama" => "TCP 127.0.0.1:11434",
        "claude" => "Check claude CLI / ANTHROPIC_API_KEY",
        "codex" => "Check codex CLI / OPENAI_API_KEY",
        "gemini" => "Check gemini/agy CLI / GEMINI_API_KEY",
        _ => "Probe provider",
    }
}

pub(super) fn provider_script_next_hint(provider: &str, status: &str) -> Option<&'static str> {
    if status == "connected" {
        return None;
    }
    match provider {
        "bonsai" => Some("Start Bonsai on http://127.0.0.1:8089, then run this again."),
        "ollama" => Some("Start Ollama on http://127.0.0.1:11434, then run this again."),
        "claude" => Some(
            "Update or install the Claude CLI (claude update when installed), sign in, or set ANTHROPIC_API_KEY.",
        ),
        "codex" if cfg!(windows) => Some(
            "Update or install the Codex CLI (npm.cmd install -g @openai/codex@latest), sign in, or set OPENAI_API_KEY.",
        ),
        "codex" => Some(
            "Update or install the Codex CLI (npm install -g @openai/codex@latest), sign in, or set OPENAI_API_KEY.",
        ),
        "gemini" if cfg!(windows) => Some(
            "Update or install the Gemini/Antigravity CLI (npm.cmd install -g @google/gemini-cli@latest), sign in, or set GEMINI_API_KEY.",
        ),
        "gemini" => Some(
            "Update or install the Gemini/Antigravity CLI (npm install -g @google/gemini-cli@latest), sign in, or set GEMINI_API_KEY.",
        ),
        _ => None,
    }
}

/// Handle `POST /v1/providers/script`.
pub(crate) fn respond_provider_script(
    head: &Head<'_>,
    live: Option<&LiveServices>,
    skill_dir: Option<&Path>,
    t3_quota: &crate::t3_quota::T3QuotaConfig,
    now: DateTime<Utc>,
) -> Response {
    if head.query.is_some() {
        return error(400, "unexpected_query");
    }
    if head.body.len() > MAX_PROVIDER_TEST_BODY_BYTES {
        return error(413, "body_too_large");
    }
    let req: ProviderTestRequest = match serde_json::from_slice(head.body) {
        Ok(parsed) => parsed,
        Err(_) => return error(400, "invalid_payload"),
    };
    let provider = req.provider.trim().to_ascii_lowercase();
    let api_id = t3_quota.codex_api_id(&provider);
    if !ALLOWED_PROVIDERS.contains(&provider.as_str()) && api_id.is_none() {
        return json_response(
            400,
            &json!({
                "ok": false,
                "error": "unknown_provider",
                "allowed": ALLOWED_PROVIDERS,
            }),
        );
    }
    let provider = api_id.unwrap_or(&provider).to_owned();
    let result = match live.and_then(|s| s.provider_tester.as_ref()) {
        Some(tester) => tester.test_provider(&provider),
        None => LocalProviderTester::with_skill_dir(skill_dir.map(Path::to_path_buf))
            .test_provider(&provider),
    };
    let step = json!({
        "name": "Probe provider",
        "command": provider_script_command(&provider),
        "ok": result.ok,
        "output": result.message,
        "duration_ms": result.latency_ms,
    });
    let next = provider_script_next_hint(&provider, &result.status);
    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "ok": result.ok,
            "provider": result.provider,
            "status": result.status,
            "steps": [step],
            "next": next,
            "duration_ms": result.latency_ms,
            "ran_at": now.to_rfc3339(),
        }),
    )
}

/// Handle `GET/HEAD /v1/rag/contents`.
pub(crate) fn respond_rag_contents(
    head: &Head<'_>,
    live: Option<&LiveServices>,
    policy_dir: Option<&Path>,
) -> Response {
    let refresh = match parse_refresh_query(head.query) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let mut report = match live.and_then(|s| s.rag.as_ref()) {
        Some(rag) => rag.contents(refresh),
        None => RagContentsReport::unavailable(),
    };
    if report.available {
        populate_vector_stats(&mut report, live.and_then(|s| s.fw_dir.as_deref()));
    }
    let db = live
        .and_then(|s| s.rag.as_deref())
        .and_then(|b| b.sync_path());
    let Some(policy) = crate::file_policy::Disclosure::current(policy_dir, db) else {
        return error(403, "file_policy_blocked");
    };
    let before = report.files.len();
    report.files.retain(|file| {
        file["path"]
            .as_str()
            .is_some_and(|path| policy.allows(file["source"].as_str().unwrap_or_default(), path))
    });
    if policy.restricted() || before != report.files.len() {
        // Aggregate labels and the index name can contain hidden paths.
        report.index_path = None;
        report.sources.clear();
        report.collections.clear();
    }
    json_response(200, &json!(report))
}

/// Handle `GET/HEAD /v1/rag/probe?q=...`.
pub(crate) fn respond_rag_probe(
    head: &Head<'_>,
    live: Option<&LiveServices>,
    policy_dir: Option<&Path>,
) -> Response {
    let (raw_query, project) = match parse_rag_probe_query(head.query) {
        Ok(q) => q,
        Err(resp) => return resp,
    };
    if raw_query.len() > MAX_RAG_QUERY_BYTES {
        return error(400, "query_too_long");
    }
    let terms = extract_rag_terms(&raw_query);
    if terms.is_empty() {
        return json_response(200, &json!(RagProbeReport::unavailable(terms)));
    }
    let mut report = match live.and_then(|s| s.rag.as_ref()) {
        Some(rag) => match project {
            Some(id) => rag.probe_project(&terms, &id, true),
            None => rag.probe(&terms),
        },
        None => RagProbeReport::unavailable(terms),
    };
    let db = live
        .and_then(|s| s.rag.as_deref())
        .and_then(|b| b.sync_path());
    let Some(policy) = crate::file_policy::Disclosure::current(policy_dir, db) else {
        return error(403, "file_policy_blocked");
    };
    let count = report.hits.len();
    report
        .hits
        .retain(|hit| policy.allows(&hit.source, &hit.path));
    if count != report.hits.len() {
        report.topk_tokens_est = None;
        report.full_file_tokens_est = None;
        report.savings_pct_est = None;
    }
    json_response(200, &json!(report))
}

fn parse_rag_probe_query(query: Option<&str>) -> Result<(String, Option<String>), Response> {
    let Some(q) = query else {
        return Ok((String::new(), None));
    };
    if q.is_empty() {
        return Ok((String::new(), None));
    }
    let mut project = None;
    let mut out = String::new();
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let Some((k, v)) = pair.split_once('=') else {
            return Err(error(400, "invalid_query"));
        };
        if k == "project" && project.is_none() {
            project = Some(
                percent_decode(v)
                    .filter(|v| {
                        !v.trim().is_empty() && v.len() <= 128 && !v.chars().any(char::is_control)
                    })
                    .ok_or_else(|| error(400, "invalid_project"))?,
            );
            continue;
        }
        if k != "q" {
            return Err(error(400, "unknown_query_param"));
        }
        out = percent_decode(v).ok_or_else(|| error(400, "invalid_query_encoding"))?;
    }
    Ok((out, project))
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return None;
                }
                let hi = hex_nibble(bytes[i + 1])?;
                let lo = hex_nibble(bytes[i + 2])?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
