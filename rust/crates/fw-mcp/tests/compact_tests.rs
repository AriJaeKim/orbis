//! Token-efficiency tests for `fw-mcp`: compact wire JSON, delivery-receipt stripping, UTF-8-safe
//! byte caps, compact-default parity with `FW_COMPACT_MCP=1`, empty-metadata omission, and a measured
//! before/after byte comparison against the Python servers' default wire format.

use crate::tool_payload;
use fw_mcp::compact::{
    apply_compact_defaults, bound_tool_answer, env_flag_on, omit_empty_metadata,
    strip_delivery_receipts, strip_delivery_receipts_in_value, truncate_utf8, CompactOptions,
    DELIVERY_BINDING_PREFIX, DELIVERY_RECEIPT_PREFIX, MIN_MAX_TOOL_TEXT_BYTES, TRUNCATED_REASON,
    TRUNCATION_MARKER,
};
use fw_mcp::protocol::{McpServer, ServerConfig};
use fw_mcp::strict_json::{encode_frame, MAX_OUTPUT_FRAME_BYTES};
use serde_json::ser::Formatter;
use serde_json::{json, Map, Value};
use std::borrow::Cow;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

const FIXED_NOW: f64 = 1_795_155_900.0; // 2026-11-20T06:25:00Z
const KEY: &str = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";
const QUEUE_ITEMS: usize = 24;
const HISTORY_ROWS: usize = 48;

static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "fw_mcp_compact_{}_{}_{}",
            std::process::id(),
            label,
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("daemon")).expect("create temp skill dir");
        Self { path: dir }
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.path.join(rel);
        fs::write(&p, content).expect("write fixture file");
        p
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Serializes like Python `json.dumps(obj, ensure_ascii=False)` with default separators
/// (`", "` and `": "`), which is how `usage_mcp.py` encodes every outgoing frame.
struct PythonDefaultSeparators;

impl Formatter for PythonDefaultSeparators {
    fn begin_array_value<W: ?Sized + io::Write>(
        &mut self,
        w: &mut W,
        first: bool,
    ) -> io::Result<()> {
        if first {
            Ok(())
        } else {
            w.write_all(b", ")
        }
    }
    fn begin_object_key<W: ?Sized + io::Write>(
        &mut self,
        w: &mut W,
        first: bool,
    ) -> io::Result<()> {
        if first {
            Ok(())
        } else {
            w.write_all(b", ")
        }
    }
    fn begin_object_value<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b": ")
    }
}

fn python_frame(value: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(&mut out, PythonDefaultSeparators);
    serde::Serialize::serialize(value, &mut ser).unwrap();
    out.push(b'\n');
    out
}

fn call_frame(tool: &str, args: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {"name": tool, "arguments": args}})
}

fn rust_frame(server: &mut McpServer, request: Value) -> (Value, Vec<u8>) {
    let response = server.handle_value(request).expect("request answers");
    let frame = encode_frame(&response, MAX_OUTPUT_FRAME_BYTES).expect("frame encodes");
    (response, frame)
}

fn server(tmp: &TempDir, queue: Option<PathBuf>, compact: CompactOptions) -> McpServer {
    let mut cfg = ServerConfig::eager(tmp.path.clone());
    cfg.fixed_now = Some(FIXED_NOW);
    cfg.queue_file = queue;
    cfg.compact = compact;
    McpServer::new(cfg)
}

/// A realistic multi-section work queue (synthetic names only).
fn write_queue(tmp: &TempDir) -> PathBuf {
    let areas = ["FW", "GUI", "Docs", "Infra"];
    let states = ["coding", "review", "blocked", "testing"];
    let mut md = String::from("# In Progress\n");
    for (i, area) in areas.iter().enumerate() {
        md.push_str(&format!("## {area}\n"));
        for n in 0..QUEUE_ITEMS / areas.len() {
            let idx = i * 10 + n;
            md.push_str(&format!(
                "- **Item {idx}: tidy the {area} pipeline — résumé of step {n}** · owner: Worker {n} · reviewer: Reviewer {i} · state: {} · updated: 2026-11-20 0{}:{:02} UTC\n",
                states[n % states.len()],
                n % 6,
                (idx * 7) % 60
            ));
            md.push_str("  detail: keep the change small and reviewable\n");
        }
    }
    md.push_str("# Done\n## FW\n- **Old item** · owner: Worker A · state: merged · updated: 2026-11-19 01:00 UTC\n");
    tmp.write("work-queue.md", &md)
}

fn write_history(tmp: &TempDir) {
    tmp.write("config.json", r#"{"timezone":"UTC"}"#);
    let mut csv = String::from("# local readings\n");
    for i in 0..HISTORY_ROWS {
        csv.push_str(&format!(
            "2026-11-{:02} {:02}:00:00, {:.1}, {:.1}\n",
            12 + i / 8,
            (i % 8) * 3,
            10.0 + i as f64,
            5.0 + (i % 10) as f64
        ));
    }
    tmp.write("readings.csv", &csv);
}

/// Bytes outside JSON strings that are insignificant whitespace (the trailing frame `\n` excluded).
fn whitespace_outside_strings(frame: &[u8]) -> usize {
    let body = frame.strip_suffix(b"\n").unwrap_or(frame);
    let (mut in_str, mut escaped, mut count) = (false, false, 0);
    for &b in body {
        if in_str {
            match (escaped, b) {
                (true, _) => escaped = false,
                (false, b'\\') => escaped = true,
                (false, b'"') => in_str = false,
                _ => {}
            }
        } else if b == b'"' {
            in_str = true;
        } else if b.is_ascii_whitespace() {
            count += 1;
        }
    }
    count
}

// ---------------------------------------------------------------------------------------------
// Compact wire JSON
// ---------------------------------------------------------------------------------------------

#[test]
fn compact_wire_has_zero_insignificant_whitespace_and_one_text_payload() {
    let tmp = TempDir::new("wire");
    let queue = write_queue(&tmp);
    write_history(&tmp);
    let mut srv = server(&tmp, Some(queue), CompactOptions::default());
    let calls = [
        call_frame("queue_status", json!({})),
        call_frame("queue_status", json!({"format": "compact"})),
        call_frame(
            "usage_history",
            json!({"start": "2026-11-12T00:00:00Z", "end": "2026-11-19T00:00:00Z", "limit": 50}),
        ),
        call_frame("usage_status", json!({})),
        call_frame("pace_status", json!({})),
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "initialize", "params": {}}),
    ];
    for request in calls {
        let (response, frame) = rust_frame(&mut srv, request);
        assert_eq!(
            whitespace_outside_strings(&frame),
            0,
            "whitespace in {response}"
        );
        // Byte-identical to serde's canonical compact encoding: no pretty-printing anywhere.
        let mut canonical = serde_json::to_vec(&response).unwrap();
        canonical.push(b'\n');
        assert_eq!(frame, canonical);
        assert_eq!(response["jsonrpc"], "2.0");
        if let Some(result) = response["result"]
            .as_object()
            .filter(|r| r.contains_key("content"))
        {
            let keys: Vec<&str> = result.keys().map(String::as_str).collect();
            assert_eq!(keys, ["content", "isError"]);
            assert_eq!(result["content"][0]["type"], "text");
            let text = result["content"][0]["text"].as_str().unwrap();
            assert_eq!(whitespace_outside_strings(text.as_bytes()), 0);
            let payload = tool_payload(&response["result"]);
            assert!(result["isError"].is_boolean());
            assert!(payload["available"].is_boolean());
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Delivery-receipt stripping
// ---------------------------------------------------------------------------------------------

fn receipt() -> String {
    format!("{DELIVERY_RECEIPT_PREFIX}{KEY} -->")
}

fn binding() -> String {
    format!("{DELIVERY_BINDING_PREFIX}{KEY} -->")
}

#[test]
fn delivery_footers_are_stripped_and_body_text_is_untouched() {
    let body = "Runner disk low on build host — 92% used.\n\
                \n\
                Steps:\n    1. prune caches\n    2. re-run gate 🚦 (日本語 ok)\n\
                Inline mention stays: see <!-- collab-delivery: is a footer marker -->";
    let text = format!("{body}\n{}\n{}", binding(), receipt());
    let out = strip_delivery_receipts(&text);
    assert!(matches!(out, Cow::Owned(_)));
    assert_eq!(out, body, "only the footer lines go; every body byte stays");

    // Indented footers and CRLF line ends are footers too (Python lstrip / rstrip semantics).
    let crlf = format!(
        "first line\r\n   {}\r\nlast line\r\n{}\r\n",
        receipt(),
        binding()
    );
    assert_eq!(strip_delivery_receipts(&crlf), "first line\nlast line");

    // Python Entry.visible_text parity on a body_text-normalized entry.
    let entry = format!("{}\nA\n\n  indented\n{}", binding(), receipt());
    assert_eq!(strip_delivery_receipts(&entry), "A\n\n  indented");
}

#[test]
fn bodies_without_footers_are_borrowed_byte_for_byte() {
    for text in [
        "",
        "plain body",
        "trailing spaces stay   \n\n",
        "  leading indent stays",
        "mid-line <!-- collab-delivery: x --> is prose, not a footer",
        "<!-- collab-delivery-other: not our prefix -->",
        "multi\nbyte é 中 😀\n",
    ] {
        let out = strip_delivery_receipts(text);
        assert!(matches!(out, Cow::Borrowed(_)), "{text:?} was copied");
        assert_eq!(out, text);
    }
}

#[test]
fn receipt_strip_walks_the_whole_answer_tree() {
    let mut answer = json!({
        "available": true,
        "entries": [
            {"summary": "disk low", "body": format!("runner disk low\n{}", receipt())},
            {"summary": "plain", "body": "plain body"},
            {"nested": {"body": format!("ok\n{}\n{}", binding(), receipt())}}
        ],
        "count": 3
    });
    let before_plain = answer["entries"][1].clone();
    assert_eq!(strip_delivery_receipts_in_value(&mut answer), 2);
    assert_eq!(answer["entries"][0]["body"], "runner disk low");
    assert_eq!(answer["entries"][1], before_plain);
    assert_eq!(answer["entries"][2]["nested"]["body"], "ok");
    assert!(!answer.to_string().contains("collab-delivery"));
    // A second pass is a no-op.
    assert_eq!(strip_delivery_receipts_in_value(&mut answer), 0);
}

#[test]
fn receipt_strip_switch_is_wired_through_tools_call() {
    let tmp = TempDir::new("strip_wire");
    let queue = tmp.write(
        "work-queue.md",
        &format!(
            "# In Progress\n## FW\n- **{}** · owner: Worker A · state: coding\n",
            receipt()
        ),
    );
    let title_of = |opts: CompactOptions| {
        let mut srv = server(&tmp, Some(queue.clone()), opts);
        let (resp, _) = rust_frame(&mut srv, call_frame("queue_status", json!({"format": "full"})));
        tool_payload(&resp["result"])["items"][0]["title"].clone()
    };
    assert_eq!(title_of(CompactOptions::default()), "");
    let off = CompactOptions {
        strip_delivery_receipts: false,
        ..CompactOptions::default()
    };
    assert_eq!(title_of(off), receipt());
}

// ---------------------------------------------------------------------------------------------
// Byte cap
// ---------------------------------------------------------------------------------------------

#[test]
fn truncation_is_utf8_safe_at_every_cut_point_and_deterministic() {
    let text = "aé中😀".repeat(8) + "tail";
    for max in 0..=text.len() + 4 {
        let out = truncate_utf8(&text, max);
        assert_eq!(out, truncate_utf8(&text, max), "deterministic at {max}");
        if text.len() <= max {
            assert!(matches!(out, Cow::Borrowed(_)));
            assert_eq!(out, text);
            continue;
        }
        assert!(out.ends_with(TRUNCATION_MARKER), "marker at {max}");
        assert!(
            out.len() <= max.max(TRUNCATION_MARKER.len()),
            "bounded at {max}"
        );
        let kept = &out[..out.len() - TRUNCATION_MARKER.len()];
        assert!(text.starts_with(kept), "a prefix of the original at {max}");
        assert!(text.is_char_boundary(kept.len()));
        // The cut is the largest char boundary that fits: nothing usable is thrown away.
        let budget = max.saturating_sub(TRUNCATION_MARKER.len());
        let best = (0..=budget)
            .rev()
            .find(|&i| text.is_char_boundary(i))
            .unwrap();
        assert_eq!(kept.len(), best, "best boundary at {max}");
    }
}

#[test]
fn bound_tool_answer_keeps_small_answers_and_summarizes_big_ones() {
    let payload = json!({"available": true, "reason": "current", "items": vec!["中"; 400]});
    let text = serde_json::to_string(&payload).unwrap();
    let (same_text, same) = bound_tool_answer(payload.clone(), text.clone(), text.len());
    assert_eq!((same_text, same), (text.clone(), payload.clone()));

    let cap = MIN_MAX_TOOL_TEXT_BYTES;
    let (cut, summary) = bound_tool_answer(payload, text.clone(), cap);
    assert!(cut.len() <= cap && cut.ends_with(TRUNCATION_MARKER));
    assert_eq!(
        summary,
        json!({"available": true, "reason": TRUNCATED_REASON, "truncated": true, "bytes": text.len(), "max_bytes": cap})
    );
}

#[test]
fn oversized_tool_answer_is_cut_with_marker_instead_of_failing() {
    let tmp = TempDir::new("cap");
    let queue = write_queue(&tmp);
    let opts = CompactOptions {
        dual_output: true,
        max_tool_text_bytes: MIN_MAX_TOOL_TEXT_BYTES,
        ..CompactOptions::default()
    };
    let mut srv = server(&tmp, Some(queue.clone()), opts.clone());
    let (resp, frame) = rust_frame(&mut srv, call_frame("queue_status", json!({})));
    let result = &resp["result"];
    assert!(
        resp.get("error").is_none(),
        "a capped answer is still a result"
    );
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.len() <= MIN_MAX_TOOL_TEXT_BYTES);
    assert!(text.ends_with(TRUNCATION_MARKER));
    assert_eq!(result["isError"], false);
    assert_eq!(result["structuredContent"]["reason"], TRUNCATED_REASON);
    assert_eq!(result["structuredContent"]["available"], true);
    assert!(frame.len() < 1024, "frame stays small: {}", frame.len());

    // Same input, same bytes.
    let mut again = server(&tmp, Some(queue.clone()), opts);
    assert_eq!(
        rust_frame(&mut again, call_frame("queue_status", json!({}))).1,
        frame
    );

    // The default cap leaves a full answer whole.
    let mut full = server(&tmp, Some(queue), CompactOptions::default());
    let (resp, _) = rust_frame(&mut full, call_frame("queue_status", json!({})));
    let text = resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(!text.ends_with(TRUNCATION_MARKER));
    assert_eq!(
        tool_payload(&resp["result"])["matched"],
        QUEUE_ITEMS as u64
    );
}

// ---------------------------------------------------------------------------------------------
// FW_COMPACT_MCP defaults and empty-metadata omission
// ---------------------------------------------------------------------------------------------

#[test]
fn env_flag_matches_python_truthy_set() {
    for on in ["1", "true", "YES", " On ", "on"] {
        assert!(env_flag_on(Some(on)), "{on:?}");
    }
    for off in [
        None,
        Some(""),
        Some("0"),
        Some("false"),
        Some("off"),
        Some("2"),
        Some("y"),
    ] {
        assert!(!env_flag_on(off), "{off:?}");
    }
}

#[test]
fn compact_defaults_fill_only_unset_arguments() {
    let set = |tool: &str, args: Value| {
        let mut m: Map<String, Value> = args.as_object().unwrap().clone();
        apply_compact_defaults(tool, &mut m);
        Value::Object(m)
    };
    assert_eq!(set("usage_status", json!({})), json!({"compact": true}));
    assert_eq!(
        set("usage_status", json!({"compact": false})),
        json!({"compact": false})
    );
    assert_eq!(
        set("usage_status", json!({"brief": true})),
        json!({"brief": true})
    );
    assert_eq!(
        set("team_gate", json!({"pool": "p"})),
        json!({"pool": "p", "compact": true})
    );
    assert_eq!(set("queue_status", json!({})), json!({"format": "compact"}));
    assert_eq!(
        set("usage_history", json!({"format": "full"})),
        json!({"format": "full"})
    );
    assert_eq!(set("pace_status", json!({})), json!({}));
}

#[test]
fn compact_default_switch_and_metadata_omission_through_tools_call() {
    let tmp = TempDir::new("defaults");
    let queue = write_queue(&tmp);
    let call = |opts: CompactOptions, args: Value| {
        let mut srv = server(&tmp, Some(queue.clone()), opts);
        tool_payload(&rust_frame(&mut srv, call_frame("queue_status", args)).0["result"])
    };
    let defaults = CompactOptions::default();
    assert!(defaults.compact_default && defaults.omit_empty_metadata);
    let full = call(defaults.clone(), json!({"format": "full"}));
    assert!(full["items"].is_array());
    for key in ["stale_unknown", "source_mtime", "source_age_s"] {
        assert!(
            full.as_object().unwrap().contains_key(key),
            "full keeps {key}"
        );
    }
    assert!(full["stale_unknown"].is_null());

    let legacy = CompactOptions {
        compact_default: false,
        omit_empty_metadata: false,
        ..defaults.clone()
    };
    assert_eq!(call(legacy.clone(), json!({})), full);
    let parity_compact = call(legacy, json!({"format": "compact"}));
    assert!(parity_compact["items"]["columns"].is_array());
    assert_eq!(parity_compact.get("stale_unknown"), Some(&Value::Null));

    let compact = call(defaults.clone(), json!({}));
    assert!(compact["items"]["columns"].is_array());
    assert!(!compact.as_object().unwrap().contains_key("stale_unknown"));
    for key in [
        "available",
        "reason",
        "counts",
        "matched",
        "limit",
        "limited",
        "source_mtime",
    ] {
        assert!(
            compact.as_object().unwrap().contains_key(key),
            "compact keeps {key}"
        );
    }
    // Explicit fields projection is respected even when omit_empty_metadata is on.
    let projected = call(
        defaults,
        json!({"format": "compact", "fields": "available,stale_unknown"}),
    );
    assert!(
        projected.as_object().unwrap().contains_key("stale_unknown"),
        "explicit fields request must not be stripped"
    );
}

#[test]
fn explicit_full_and_verbose_preserve_usage_and_gate_details() {
    let tmp = TempDir::new("full");
    let mut srv = server(&tmp, None, CompactOptions::default());
    let mut call = |name, args| tool_payload(&rust_frame(&mut srv, call_frame(name, args)).0["result"]);
    let summary = call("usage_status", json!({}));
    assert!(summary["lines"].is_array());
    assert!(summary.get("windows").is_none());
    let full = call("usage_status", json!({"compact": false}));
    assert!(full["windows"].is_array());
    assert_eq!(full, call("usage_status", json!({"verbose": true})));
    assert_eq!(full["windows"], call("usage_status", json!({"fields": "windows"}))["windows"]);

    let gate = call("team_gate", json!({}));
    assert!(gate["counts"]["total"].is_number());
    let full = call("team_gate", json!({"compact": false}));
    assert!(full.get("counts").is_none());
    assert_eq!(full["pools"].as_array().unwrap().len() as u64, gate["counts"]["total"]);
}

#[test]
fn text_only_wire_halves_large_tool_results_without_changing_the_text() {
    let tmp = TempDir::new("single");
    let queue = write_queue(&tmp);
    write_history(&tmp);
    let mut single = server(&tmp, Some(queue.clone()), CompactOptions::default());
    let mut dual = server(&tmp, Some(queue), CompactOptions {
        dual_output: true,
        ..CompactOptions::default()
    });
    for name in ["queue_status", "usage_history"] {
        let request = call_frame(name, json!({}));
        let (response, after) = rust_frame(&mut single, request.clone());
        let (mut legacy, before) = rust_frame(&mut dual, request);
        let payload = legacy["result"].as_object_mut().unwrap().remove("structuredContent").unwrap();
        assert_eq!(response, legacy);
        assert_eq!(response["result"]["content"][0]["text"], payload.to_string());
        let saved = pct(before.len(), after.len());
        println!("{name}: {} -> {} bytes ({saved:+.1}%)", before.len(), after.len());
        assert!(after.len() * 100 <= before.len() * 55, "{name}: {saved}%");
    }
}

#[test]
fn cli_can_restore_dual_output_and_full_rows() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let tmp = TempDir::new("cli");
    let queue = write_queue(&tmp);
    let mut child = Command::new(env!("CARGO_BIN_EXE_fw-mcp"))
        .args(["--eager-tools", "--skill-dir"])
        .arg(&tmp.path)
        .arg("--queue-file")
        .arg(queue)
        .env("FW_COMPACT_MCP", "0")
        .env("FW_MCP_DUAL_OUTPUT", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let request = call_frame("queue_status", json!({}));
    writeln!(child.stdin.take().unwrap(), "{request}").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let frame: Value = serde_json::from_slice(&output.stdout).unwrap();
    let result = &frame["result"];
    let payload = &result["structuredContent"];
    assert!(payload["items"].is_array());
    assert_eq!(payload.get("stale_unknown"), Some(&Value::Null));
    assert_eq!(serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap()).unwrap(), *payload);
}

#[test]
fn lesson_status_keeps_empty_state_and_log_metadata() {
    let tmp = TempDir::new("lesson");
    tmp.write("config.json", r#"{"workflow_rules":{"coach":{"mode":"on","mcp_tools_enabled":true}}}"#);
    let mut srv = server(&tmp, None, CompactOptions::default());
    let (response, _) = rust_frame(&mut srv, call_frame("lesson_status", json!({})));
    let status = tool_payload(&response["result"]);
    assert_eq!(status["ok"], true);
    assert_eq!(status["lessons"], 0);
    assert_eq!(status["log_head"].get("last_id"), Some(&Value::Null));
}

#[test]
fn omission_only_touches_listed_empty_keys() {
    let mut payload = json!({
        "available": true, "reason": "recorded", "partial": false, "count": 0,
        "next_cursor": null, "uncertain": [], "warnings": [{"code": "w"}],
        "source_mtime": 1.5, "source_age_s": null, "observations": []
    });
    assert_eq!(omit_empty_metadata("usage_history", &mut payload), 3);
    assert_eq!(
        payload,
        json!({"available": true, "reason": "recorded", "partial": false, "count": 0,
               "warnings": [{"code": "w"}], "source_mtime": 1.5, "observations": []})
    );
    let mut usage = json!({"snapshot_at": null, "bad_sources": {}, "providers": {}, "lines": []});
    assert_eq!(omit_empty_metadata("usage_status", &mut usage), 2);
    assert_eq!(usage, json!({"providers": {}, "lines": []}));
    let mut gate = json!({"errors": [], "failover": null, "pools": [], "admitted": false});
    assert_eq!(omit_empty_metadata("team_gate", &mut gate), 2);
    assert_eq!(gate, json!({"pools": [], "admitted": false}));
    let mut other = json!({"next_cursor": null});
    assert_eq!(omit_empty_metadata("pace_status", &mut other), 0);
}

// ---------------------------------------------------------------------------------------------
// Measured byte reduction
// ---------------------------------------------------------------------------------------------

#[test]
fn measured_byte_reduction_versus_python_default_wire() {
    let tmp = TempDir::new("measure");
    let queue = write_queue(&tmp);
    write_history(&tmp);
    let history_args =
        json!({"start": "2026-11-12T00:00:00Z", "end": "2026-11-19T00:00:00Z", "limit": 50});
    let parity = CompactOptions {
        compact_default: false,
        dual_output: true,
        omit_empty_metadata: false,
        ..CompactOptions::default()
    };
    let mut totals = [0usize; 4];
    for (tool, args) in [
        ("queue_status", json!({})),
        ("usage_history", history_args.clone()),
        ("usage_status", json!({})),
    ] {
        // (a) Python default: full answer, `", "` / `": "` frame separators.
        let mut py = server(&tmp, Some(queue.clone()), parity.clone());
        let full_args = if tool == "usage_status" {
            json!({"verbose": true})
        } else {
            args.clone()
        };
        let (py_resp, _) = rust_frame(&mut py, call_frame(tool, full_args.clone()));
        let a = python_frame(&py_resp).len();
        // (b) Legacy dual output, using compact JSON separators.
        let mut rs = server(&tmp, Some(queue.clone()), parity.clone());
        let (rs_resp, rs_frame) = rust_frame(&mut rs, call_frame(tool, full_args));
        let b = rs_frame.len();
        assert_eq!(rs_resp, py_resp, "{tool}: full answers are v1-identical");
        // (c) Python FW_COMPACT_MCP=1: compact answer, default frame separators.
        let mut py_c = server(
            &tmp,
            Some(queue.clone()),
            CompactOptions {
                compact_default: true,
                ..parity.clone()
            },
        );
        let c = python_frame(&rust_frame(&mut py_c, call_frame(tool, args.clone())).0).len();
        // (d) Rust compact default: compact answer, empty metadata omitted, compact wire.
        let mut rs_c = server(&tmp, Some(queue.clone()), CompactOptions::default());
        let d = rust_frame(&mut rs_c, call_frame(tool, args)).1.len();

        println!(
            "{tool:<14} python={a:>6} rust={b:>6} ({:+.1}%)  python_compact={c:>6} rust_compact={d:>6} ({:+.1}%)",
            pct(a, b),
            pct(c, d)
        );
        assert!(
            b < a,
            "{tool}: compact wire must beat Python default ({b} >= {a})"
        );
        assert!(
            d < c,
            "{tool}: Rust compact must beat Python compact ({d} >= {c})"
        );
        assert!(d < b, "{tool}: compact default must beat full ({d} >= {b})");
        for (t, v) in totals.iter_mut().zip([a, b, c, d]) {
            *t += v;
        }
    }
    let [a, b, c, d] = totals;
    println!(
        "TOTAL          python={a:>6} rust={b:>6} ({:+.1}%)  python_compact={c:>6} rust_compact={d:>6} ({:+.1}%)  end_to_end={:+.1}%",
        pct(a, b),
        pct(c, d),
        pct(a, d)
    );
}

fn pct(before: usize, after: usize) -> f64 {
    (after as f64 - before as f64) * 100.0 / before as f64
}
