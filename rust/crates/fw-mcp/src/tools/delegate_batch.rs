//! Batched `delegate_task`: one call starts several delegates and returns one sub-receipt
//! per item.
//!
//! `items` holds 2 to 16 objects. The top-level `prompt` is the shared brief and each item's
//! `prompt` is its own work. Between them, include only the named `sections` in the item's
//! `include` list, in order. Every other top-level argument
//! applies to each item unless the item overrides it. All items share one batch group, so
//! the parent gets one inbox wake for the group. Every item is validated before the first
//! request is sent. Requests go to the daemon in item order, one `POST /v1/delegates` each,
//! and one item's rejection does not stop the rest.
#![forbid(unsafe_code)]

use super::delegate_tools::{
    execute, load_endpoint, parse_request, DelegateRequest, DELEGATE_TASK, MAX_DELEGATE_BATCH_SIZE, MAX_ID_BYTES,
    MAX_MODEL_BYTES, MAX_PROMPT_BYTES, MAX_PROVIDER_BYTES, MAX_WORKTREE_BYTES,
    MIN_DELEGATE_BATCH_SIZE, REQUEST_TIMEOUT_MS, SAFE_ID_PATTERN,
};
use super::{BadArguments, ToolOutput};
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Argument that selects the batched form.
pub const ITEMS: &str = "items";
/// Item keys that replace the top-level argument of the same name for that item.
const ITEM_OVERRIDES: [&str; 4] = ["provider", "model", "worktree", "client_request_id"];
/// Top-level arguments that cannot be combined with `items`.
const TOP_LEVEL_CONFLICTS: [&str; 2] = ["batch_size", "client_request_id"];
/// Sub-receipt status for an item the daemon accepted.
const ACCEPTED: &str = "accepted";
/// Sub-receipt status for an item the daemon refused or that never reached it.
const REJECTED: &str = "rejected";

/// Whether this `delegate_task` call uses the batched form.
pub fn is_batch(args: &Map<String, Value>) -> bool {
    args.contains_key(ITEMS) || args.contains_key("sections")
}

/// JSON Schema for the `items` argument.
pub fn schema_property() -> Value {
    json!({
        "type": "array",
        "minItems": MIN_DELEGATE_BATCH_SIZE,
        "maxItems": MAX_DELEGATE_BATCH_SIZE,
        "description": concat!(
            "Start one delegate per item in one call. The top-level prompt is the shared brief; each item adds its own prompt. ",
            "Other top-level arguments apply to every item unless the item overrides them. Returns one sub-receipt per item. ",
            "Do not combine with batch_size or a top-level client_request_id."
        ),
        "items": {
            "type": "object",
            "additionalProperties": false,
            "required": ["prompt"],
            "properties": {
                "id": {
                    "type": "string", "minLength": 1, "maxLength": MAX_ID_BYTES,
                    "pattern": SAFE_ID_PATTERN,
                    "description": "Caller label echoed in the item's sub-receipt. Unique within the call."
                },
                "prompt": {
                    "type": "string", "minLength": 1, "maxLength": MAX_PROMPT_BYTES,
                    "description": "This item's work. The shared brief plus this text must fit the prompt byte limit."
                },
                "include": {
                    "type": "array", "items": {"type": "string"},
                    "description": "Names of optional sections to append to the shared brief, in order."
                },
                "provider": {"type": "string", "minLength": 1, "maxLength": MAX_PROVIDER_BYTES},
                "model": {"type": "string", "minLength": 1, "maxLength": MAX_MODEL_BYTES},
                "worktree": {"type": "string", "minLength": 1, "maxLength": MAX_WORKTREE_BYTES},
                "client_request_id": {
                    "type": "string", "minLength": 1, "maxLength": MAX_ID_BYTES,
                    "pattern": SAFE_ID_PATTERN
                }
            }
        }
    })
}

fn bad(index: usize, message: &str) -> BadArguments {
    BadArguments(format!("items[{index}]: {message}"))
}

fn safe_id(text: &str) -> bool {
    (1..=MAX_ID_BYTES).contains(&text.len())
        && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// Id for a call that did not name one. Unique per process and nanosecond.
pub(super) fn generated_id(prefix: &str) -> String {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    format!("{prefix}-{nanos:x}-{:x}", std::process::id())
}

/// One validated item: its caller label and the single-delegate arguments it expands to.
#[derive(Debug)]
struct Item {
    label: Option<String>,
    request: DelegateRequest,
}

/// Expand `args` into one single-delegate argument map per item, validating all of them.
fn expand(args: &Map<String, Value>, group_id: &str) -> Result<Vec<Item>, BadArguments> {
    if let Some(key) = TOP_LEVEL_CONFLICTS.iter().find(|key| args.contains_key(**key)) {
        return Err(BadArguments(format!("{key} cannot be combined with items")));
    }
    let items = args
        .get(ITEMS)
        .and_then(Value::as_array)
        .filter(|items| {
            (MIN_DELEGATE_BATCH_SIZE..=MAX_DELEGATE_BATCH_SIZE).contains(&(items.len() as u64))
        })
        .ok_or_else(|| {
            BadArguments(format!(
                "items must be an array of {MIN_DELEGATE_BATCH_SIZE} through {MAX_DELEGATE_BATCH_SIZE} objects"
            ))
        })?;
    let shared = args
        .get("prompt")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| BadArguments("prompt is required as the shared brief for items".to_owned()))?;
    let mut base = args.clone();
    base.remove(ITEMS);
    let sections = base.remove("sections")
        .map(serde_json::from_value::<HashMap<String, String>>)
        .transpose()
        .map_err(|_| BadArguments("sections must map names to strings".to_owned()))?
        .unwrap_or_default();
    base.insert("batch_group_id".to_owned(), json!(group_id));
    base.insert("batch_size".to_owned(), json!(items.len()));

    let mut labels = BTreeSet::new();
    let mut expanded = Vec::with_capacity(items.len());
    for (index, raw) in items.iter().enumerate() {
        let item = raw.as_object().ok_or_else(|| bad(index, "must be an object"))?;
        if item.keys().any(|key| {
            !matches!(key.as_str(), "id" | "prompt" | "include")
                && !ITEM_OVERRIDES.contains(&key.as_str())
        }) {
            return Err(bad(index, "unknown argument"));
        }
        let label = match item.get("id") {
            None => None,
            Some(Value::String(text)) if safe_id(text) => {
                if !labels.insert(text.clone()) {
                    return Err(bad(index, "id repeats an earlier item"));
                }
                Some(text.clone())
            }
            Some(_) => return Err(bad(index, "id must be 1-128 characters of A-Z, a-z, 0-9, '.', '_' or '-'")),
        };
        let own = item
            .get("prompt")
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .ok_or_else(|| bad(index, "prompt is required and must be a non-empty string"))?;
        let mut brief = shared.to_owned();
        if let Some(include) = item.get("include") {
            let names = include.as_array().ok_or_else(|| bad(index, "include must be an array"))?;
            for name in names {
                let name = name.as_str().ok_or_else(|| bad(index, "include must contain strings"))?;
                let section = sections
                    .get(name)
                    .ok_or_else(|| bad(index, "unknown section in include"))?;
                if brief.len() + 2 + section.len() > MAX_PROMPT_BYTES {
                    return Err(bad(index, "included sections exceed the prompt byte limit"));
                }
                brief.push_str("\n\n");
                brief.push_str(section);
            }
        }
        let mut single = base.clone();
        single.insert(
            "prompt".to_owned(),
            json!(format!("{brief}\n\n## Item {} of {}\n{own}", index + 1, items.len())),
        );
        for key in ITEM_OVERRIDES {
            if let Some(value) = item.get(key) {
                single.insert(key.to_owned(), value.clone());
            }
        }
        let request = parse_request(DELEGATE_TASK, &single).map_err(|err| bad(index, &err.0))?;
        expanded.push(Item { label, request });
    }
    Ok(expanded)
}

/// Sub-receipt for one item from the single-delegate tool answer.
fn sub_receipt(index: usize, label: Option<&str>, output: &ToolOutput) -> Value {
    let payload = &output.payload;
    let delegate = &payload["result"]["delegate"];
    let (status, summary) = if output.is_error {
        let reason = payload["reason"].as_str().unwrap_or("unknown");
        (REJECTED, format!("not started: {reason}"))
    } else {
        let state = delegate["state"].as_str().unwrap_or("unknown");
        (ACCEPTED, format!("started, state {state}"))
    };
    json!({
        "index": index,
        "id": label,
        "status": status,
        "task_id": delegate["id"].as_str(),
        "state": delegate["state"].as_str(),
        "summary": summary,
        "reason": payload["reason"],
        "http_status": payload["http_status"],
        "error": payload.get("error").cloned().unwrap_or(Value::Null),
    })
}

/// Validate a batched `delegate_task` call without contacting the daemon.
pub fn validate(args: &Map<String, Value>) -> Result<(), BadArguments> {
    let group_id = match args.get("batch_group_id") {
        None => "batch-validate",
        Some(Value::String(text)) if safe_id(text) => text.as_str(),
        Some(_) => return Err(BadArguments("invalid batch_group_id".to_owned())),
    };
    expand(args, group_id).map(|_| ())
}

/// Handle a batched `delegate_task` call against an explicit `daemon_dir`.
pub fn handle_call_in(
    args: &Map<String, Value>,
    daemon_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    let group_id = match args.get("batch_group_id") {
        None => generated_id("batch"),
        Some(Value::String(text)) if safe_id(text) => text.clone(),
        Some(_) => return Err(BadArguments("invalid batch_group_id".to_owned())),
    };
    let items = expand(args, &group_id)?;
    let endpoint = load_endpoint(daemon_dir);
    let timeout = Duration::from_millis(REQUEST_TIMEOUT_MS);
    let mut receipts = Vec::with_capacity(items.len());
    let mut accepted = 0usize;
    for (index, item) in items.iter().enumerate() {
        let receipt = match &endpoint {
            Ok(endpoint) => {
                let output = execute(endpoint, &item.request, timeout);
                accepted += usize::from(!output.is_error);
                sub_receipt(index, item.label.as_deref(), &output)
            }
            Err(reason) => json!({
                "index": index, "id": item.label, "status": REJECTED, "task_id": null,
                "state": null, "summary": format!("not started: {reason}"), "reason": reason,
                "http_status": null, "error": null,
            }),
        };
        receipts.push(receipt);
    }
    let rejected = items.len() - accepted;
    let reason = match (&endpoint, rejected) {
        (Err(reason), _) => json!(reason),
        (Ok(_), 0) => Value::Null,
        (Ok(_), _) => json!("items_rejected"),
    };
    Ok(ToolOutput {
        payload: json!({
            "available": endpoint.is_ok(),
            "reason": reason,
            "tool": DELEGATE_TASK,
            "batch_group_id": group_id,
            "batch_size": items.len(),
            "accepted": accepted,
            "rejected": rejected,
            "items": receipts,
        }),
        is_error: rejected > 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::delegate_tools::{HTTP_PORT_FILE, HTTP_TOKEN_FILE};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::thread::{self, JoinHandle};

    const TEST_TOKEN: &str = "fwtok_0123456789abcdefghijklmnopqrstuvwxyz";
    const READ_TIMEOUT_MS: u64 = 5_000;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("fw-mcp-batch-{label}-{}", generated_id("batch")));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Mock daemon answering one request per `(status_line, body)` in order. Returns the
    /// request bodies it received.
    fn mock_daemon(
        label: &str,
        answers: Vec<(&'static str, Value)>,
    ) -> (TempDir, JoinHandle<Vec<Value>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let dir = TempDir::new(label);
        let port = listener.local_addr().unwrap().port();
        std::fs::write(dir.0.join(HTTP_PORT_FILE), format!("{port}\n")).unwrap();
        std::fs::write(dir.0.join(HTTP_TOKEN_FILE), format!("{TEST_TOKEN}\n")).unwrap();
        let server = thread::spawn(move || {
            let mut bodies = Vec::new();
            for (status_line, answer) in answers {
                let (stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_millis(READ_TIMEOUT_MS))).unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut content_length = 0usize;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let line = line.trim_end();
                    if line.is_empty() {
                        break;
                    }
                    if let Some((key, value)) = line.split_once(':') {
                        if key.eq_ignore_ascii_case("content-length") {
                            content_length = value.trim().parse().unwrap();
                        }
                    }
                }
                let mut buf = vec![0u8; content_length];
                reader.read_exact(&mut buf).unwrap();
                bodies.push(serde_json::from_slice(&buf).unwrap());
                let body = answer.to_string();
                let mut out = stream;
                write!(
                    out,
                    "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
                out.flush().unwrap();
            }
            bodies
        });
        (dir, server)
    }

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn batch_returns_one_sub_receipt_per_item_and_keeps_going_after_a_rejection() {
        let (dir, server) = mock_daemon("receipts", vec![
            ("HTTP/1.1 201 Created", json!({"delegate": {"id": "del_a", "state": "working"}})),
            ("HTTP/1.1 409 Conflict", json!({"ok": false, "error": "quota_hold", "echo": TEST_TOKEN})),
            ("HTTP/1.1 201 Created", json!({"delegate": {"id": "del_c", "state": "queued"}})),
        ]);
        let out = handle_call_in(&args(json!({
            "prompt": "Shared brief",
            "sections": {"api":"API details", "ui":"UI details"},
            "provider": "codex",
            "permission_mode": "read_only",
            "batch_group_id": "wave-2",
            "items": [
                {"id": "a", "prompt": "Check A", "include": ["api"]},
                {"id": "b", "prompt": "Check B", "include": ["ui", "api"], "provider": "claude", "model": "m-1"},
                {"prompt": "Check C", "client_request_id": "req-c"}
            ]
        })), &dir.0).unwrap();
        let sent = server.join().unwrap();

        assert_eq!(sent.len(), 3);
        for (index, body) in sent.iter().enumerate() {
            assert_eq!(body["batch_group_id"], "wave-2");
            assert_eq!(body["batch_size"], 3);
            assert_eq!(body["permission_mode"], "read_only");
            assert!(body.get(ITEMS).is_none());
            let prompt = body["prompt"].as_str().unwrap();
            let expected = ["API details\n\n", "UI details\n\nAPI details\n\n", ""][index];
            assert!(prompt.starts_with(&format!("Shared brief\n\n{expected}## Item")));
            assert!(body.get("sections").is_none() && body.get("include").is_none());
            assert!(prompt.contains(&format!("## Item {} of 3\n", index + 1)));
        }
        assert!(sent[0]["prompt"].as_str().unwrap().ends_with("Check A"));
        assert_eq!((&sent[0]["provider"], &sent[1]["provider"]), (&json!("codex"), &json!("claude")));
        assert_eq!(sent[1]["model"], "m-1");
        assert!(sent[0].get("model").is_none());
        assert_eq!(sent[2]["client_request_id"], "req-c");
        assert!(sent[0].get("client_request_id").is_none());

        let payload = &out.payload;
        assert!(out.is_error);
        assert_eq!(payload["available"], true);
        assert_eq!(payload["reason"], "items_rejected");
        assert_eq!((&payload["accepted"], &payload["rejected"]), (&json!(2), &json!(1)));
        assert_eq!(payload["batch_size"], 3);
        let items = payload["items"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0], json!({
            "index": 0, "id": "a", "status": "accepted", "task_id": "del_a", "state": "working",
            "summary": "started, state working", "reason": null, "http_status": 201, "error": null,
        }));
        assert_eq!(items[1]["status"], "rejected");
        assert_eq!(items[1]["id"], "b");
        assert_eq!(items[1]["task_id"], Value::Null);
        assert_eq!(items[1]["http_status"], 409);
        assert_eq!(items[1]["reason"], "daemon_http_error");
        assert_eq!(items[1]["error"]["error"], "quota_hold");
        assert_eq!(items[2]["id"], Value::Null);
        assert_eq!(items[2]["task_id"], "del_c");
        assert!(!payload.to_string().contains(TEST_TOKEN));
    }

    #[test]
    fn an_all_accepted_batch_is_not_an_error_and_generates_a_group_id() {
        let (dir, server) = mock_daemon("clean", vec![
            ("HTTP/1.1 201 Created", json!({"delegate": {"id": "del_1", "state": "working"}})),
            ("HTTP/1.1 201 Created", json!({"delegate": {"id": "del_2", "state": "working"}})),
        ]);
        let out = handle_call_in(
            &args(json!({"prompt": "Brief", "items": [{"prompt": "One"}, {"prompt": "Two"}]})),
            &dir.0,
        )
        .unwrap();
        let sent = server.join().unwrap();
        assert!(!out.is_error);
        assert_eq!(out.payload["reason"], Value::Null);
        let group = out.payload["batch_group_id"].as_str().unwrap();
        assert!(group.starts_with("batch-") && safe_id(group));
        assert_eq!(sent[0]["batch_group_id"], group);
        assert_eq!(sent[1]["batch_group_id"], group);
    }

    #[test]
    fn an_unreachable_daemon_rejects_every_item_without_a_request() {
        let dir = TempDir::new("no-daemon");
        let out = handle_call_in(
            &args(json!({"prompt": "Brief", "items": [{"prompt": "One"}, {"prompt": "Two"}]})),
            &dir.0,
        )
        .unwrap();
        assert!(out.is_error);
        assert_eq!(out.payload["available"], false);
        assert_eq!((&out.payload["accepted"], &out.payload["rejected"]), (&json!(0), &json!(2)));
        for item in out.payload["items"].as_array().unwrap() {
            assert_eq!(item["status"], "rejected");
            assert_eq!(item["reason"], out.payload["reason"]);
        }
    }

    #[test]
    fn invalid_batches_are_refused_before_any_request() {
        let dir = TempDir::new("invalid");
        let too_many: Vec<Value> = (0..=MAX_DELEGATE_BATCH_SIZE).map(|_| json!({"prompt": "x"})).collect();
        let cases = [
            (json!({"prompt":"b","items":[{"prompt":"a"},{"prompt":"b","include":["missing"]}]}), "items[1]: unknown section"),
            (json!({"prompt":"b","sections":{"a":1},"items":[{"prompt":"a"},{"prompt":"b"}]}), "sections must map"),
            (json!({"prompt":"b","items":[{"prompt":"a","include":"a"},{"prompt":"b"}]}), "items[0]: include must"),
            (json!({"prompt":"b","sections":{"a":"x".repeat(MAX_PROMPT_BYTES)},"items":[{"prompt":"a"},{"prompt":"b","include":["a"]}]}), "items[1]: included sections"),
            (json!({"prompt": "b", "items": [{"prompt": "only one"}]}), "items must be an array"),
            (json!({"prompt": "b", "items": too_many}), "items must be an array"),
            (json!({"prompt": "b", "items": "x"}), "items must be an array"),
            (json!({"items": [{"prompt": "a"}, {"prompt": "b"}]}), "prompt is required as the shared brief"),
            (json!({"prompt": "b", "items": [{"prompt": "a"}, "b"]}), "items[1]: must be an object"),
            (json!({"prompt": "b", "items": [{"prompt": "a"}, {"prompt": " "}]}), "items[1]: prompt is required"),
            (json!({"prompt": "b", "items": [{"prompt": "a"}, {"prompt": "b", "permission_mode": "full_access"}]}), "items[1]: unknown argument"),
            (json!({"prompt": "b", "items": [{"id": "x", "prompt": "a"}, {"id": "x", "prompt": "b"}]}), "items[1]: id repeats"),
            (json!({"prompt": "b", "items": [{"id": "../x", "prompt": "a"}, {"prompt": "b"}]}), "items[0]: id must be"),
            (json!({"prompt": "b", "items": [{"prompt": "a"}, {"prompt": "b", "provider": "bad provider"}]}), "items[1]: provider must be"),
            (json!({"prompt": "b", "batch_size": 2, "batch_group_id": "g", "items": [{"prompt": "a"}, {"prompt": "b"}]}), "batch_size cannot be combined"),
            (json!({"prompt": "b", "client_request_id": "r", "items": [{"prompt": "a"}, {"prompt": "b"}]}), "client_request_id cannot be combined"),
            (json!({"prompt": "b", "batch_group_id": "../g", "items": [{"prompt": "a"}, {"prompt": "b"}]}), "invalid batch_group_id"),
            (json!({"prompt": "b", "items": [{"prompt": "a"}, {"prompt": "x".repeat(MAX_PROMPT_BYTES)}]}), "items[1]: prompt is required and must be a non-empty string within"),
        ];
        for (raw, expected) in cases {
            let err = handle_call_in(&args(raw.clone()), &dir.0).unwrap_err();
            assert!(err.0.starts_with(expected), "{raw}: {}", err.0);
        }
    }

    #[test]
    fn the_descriptor_advertises_items_and_the_single_form_still_parses() {
        let descriptor = &crate::tools::delegate_tools::descriptors()[0];
        assert_eq!(descriptor["name"], DELEGATE_TASK);
        let items = &descriptor["inputSchema"]["properties"][ITEMS];
        assert_eq!(descriptor["inputSchema"]["properties"]["sections"]["additionalProperties"]["type"], "string");
        assert_eq!(items["items"]["properties"]["include"]["items"]["type"], "string");
        let missing_items = args(json!({"prompt":"single","sections":{"a":"x"}}));
        assert!(is_batch(&missing_items));
        assert!(validate(&missing_items).is_err());
        assert_eq!(items["minItems"], MIN_DELEGATE_BATCH_SIZE);
        assert_eq!(items["maxItems"], MAX_DELEGATE_BATCH_SIZE);
        assert_eq!(items["items"]["required"], json!(["prompt"]));
        assert!(parse_request(DELEGATE_TASK, &args(json!({"prompt": "single"}))).is_ok());
    }
}
