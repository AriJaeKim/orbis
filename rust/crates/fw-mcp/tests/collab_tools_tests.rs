//! Read-only collab tools (`--collab-file`): opt-in listing, the Python collab contract for
//! collab_status / collab_headers / collab_fetch, fail-closed reads, and wire size.

use fw_mcp::collab::MAX_CHANNEL_BYTES;
use fw_mcp::protocol::{McpServer, ServerConfig, ERR_INVALID_PARAMS, USAGE_INSTRUCTIONS};
use fw_mcp::strict_json::encode_compact_string;
use fw_mcp::tools::collab_tools::{HEADERS_HINT, TOOL_NAMES};
use fw_mcp::tools::list_tools;
use serde_json::{json, Value};
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "fw_mcp_collab_{}_{}_{}",
            std::process::id(),
            label,
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self { path: dir }
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.path.join(rel);
        fs::write(&p, content).expect("write fixture");
        p
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

const CHANNEL: &str = "# Channel\n\n## Roster\n\n### not an entry heading\n\n## Log\n\n\
### [AB] 2026-12-01 10:00 -0800 · NOTE — first note\n\
hello   world\n\
<!-- collab-delivery: to=CD -->\n\
second line\n\n\
### [CD] 2026-12-01 10:05 -0800 · FINDING F1 · P2 — bug found\n\
@AB please look; needle here\n\n\
### [AB] 2026-12-01 10:10 -0800 · STATUS — working\n\
progress\n\n\
### [EF] 2026-12-01 10:15 -0800 · QUESTION AB-Q1 — ask\n\
to AB: can you check?\n\n\
### [CD] 2026-12-01 10:20 -0800 · ANSWER AB-Q1 — answer\n\
done\n";

struct Fixture {
    tmp: TempDir,
    channel: PathBuf,
}

impl Fixture {
    fn new(label: &str) -> Self {
        Self::with(label, CHANNEL)
    }

    fn with(label: &str, channel: &str) -> Self {
        let tmp = TempDir::new(label);
        let channel = tmp.write("collab.md", channel);
        Self { tmp, channel }
    }

    fn config(&self, cfg: &Value) {
        self.tmp.write("config.json", &cfg.to_string());
    }

    fn server(&self, collab: bool) -> McpServer {
        let mut cfg = ServerConfig::eager(self.tmp.path.clone());
        cfg.fixed_now = Some(1_800_000_000.0);
        if collab {
            cfg.collab_file = Some(self.channel.clone());
        }
        McpServer::new(cfg)
    }
}

fn rpc(server: &mut McpServer, method: &str, params: Value) -> Value {
    server
        .handle_value(json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
        .expect("a response")
}

/// The full `tools/call` result (content, structuredContent, isError).
fn call(server: &mut McpServer, name: &str, args: Value) -> Value {
    let resp = rpc(
        server,
        "tools/call",
        json!({"name": name, "arguments": args}),
    );
    assert!(resp.get("error").is_none(), "{name} {resp}");
    resp["result"].clone()
}

/// structuredContent of a successful call.
fn doc(server: &mut McpServer, name: &str, args: Value) -> Value {
    let result = call(server, name, args);
    let text = result["content"][0]["text"].as_str().unwrap();
    // Compare encodings, not reparsed values: a float `mtime` need not round-trip bit-exactly.
    assert_eq!(
        text,
        encode_compact_string(&result["structuredContent"]).unwrap(),
        "text mirrors structuredContent"
    );
    result["structuredContent"].clone()
}

/// The JSON-RPC error message of a bad-arguments call.
fn bad_args(server: &mut McpServer, name: &str, args: Value) -> String {
    let resp = rpc(
        server,
        "tools/call",
        json!({"name": name, "arguments": args}),
    );
    assert_eq!(resp["error"]["code"], ERR_INVALID_PARAMS, "{resp}");
    resp["error"]["message"].as_str().unwrap().to_owned()
}

fn indexes(rows: &Value) -> Vec<u64> {
    rows.as_array()
        .unwrap()
        .iter()
        .map(|r| r["index"].as_u64().unwrap())
        .collect()
}

fn tool_names(server: &mut McpServer) -> Vec<String> {
    rpc(server, "tools/list", json!({}))["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect()
}

// ── opt-in ───────────────────────────────────────────────────────────────────

#[test]
fn without_collab_file_listing_and_behavior_are_unchanged() {
    let fx = Fixture::new("off");
    let mut server = fx.server(false);
    let listed = rpc(&mut server, "tools/list", json!({}))["result"]["tools"].clone();
    assert_eq!(listed, json!(list_tools(&fx.tmp.path)));
    let names = tool_names(&mut server);
    assert!(TOOL_NAMES.iter().all(|t| !names.iter().any(|n| n == t)));
    let init = rpc(
        &mut server,
        "initialize",
        json!({"protocolVersion": "2025-06-18"}),
    );
    assert_eq!(init["result"]["instructions"], USAGE_INSTRUCTIONS);
    for tool in TOOL_NAMES {
        assert_eq!(bad_args(&mut server, tool, json!({})), "unknown tool");
    }
}

#[test]
fn collab_file_adds_collab_tools_after_the_usage_tools() {
    let fx = Fixture::new("on");
    let mut server = fx.server(true);
    let tools = rpc(&mut server, "tools/list", json!({}))["result"]["tools"].clone();
    let tools = tools.as_array().unwrap();
    let base = list_tools(&fx.tmp.path);
    assert_eq!(&tools[..base.len()], &base[..]);
    let added: Vec<&str> = tools[base.len()..]
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(added, TOOL_NAMES);
    for t in &tools[base.len()..] {
        let name = t["name"].as_str().unwrap();
        if name == "collab_post" {
            assert_eq!(t["annotations"]["readOnlyHint"], false);
            assert_eq!(t["annotations"]["destructiveHint"], false);
            assert_eq!(t["annotations"]["idempotentHint"], false);
        } else {
            assert_eq!(t["annotations"]["readOnlyHint"], true);
        }
        assert_eq!(t["inputSchema"]["additionalProperties"], false);
    }
    let headers = tools
        .iter()
        .find(|t| t["name"] == "collab_headers")
        .unwrap()["inputSchema"]["properties"]
        .clone();
    assert_eq!(headers["limit"]["maximum"], 500);
    assert_eq!(headers["limit"]["default"], 50);
    let init = rpc(
        &mut server,
        "initialize",
        json!({"protocolVersion": "2025-06-18"}),
    );
    let text = init["result"]["instructions"].as_str().unwrap();
    assert!(text.starts_with(USAGE_INSTRUCTIONS) && text.ends_with(HEADERS_HINT));
}

// ── collab_status ────────────────────────────────────────────────────────────

#[test]
fn status_summarizes_the_channel() {
    let fx = Fixture::new("status");
    let mut server = fx.server(true);
    let d = doc(&mut server, "collab_status", json!({}));
    let keys: Vec<&str> = d.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        [
            "ok",
            "channel",
            "size_bytes",
            "mtime",
            "total_entries",
            "next_since",
            "unparsed_headings",
            "last",
            "agents",
            "agents_truncated",
            "me",
            "identity",
            "my_last_index",
            "addressed_to_me",
            "ack_suppression"
        ]
    );
    assert_eq!(d["total_entries"], 5);
    assert_eq!(d["next_since"], 5);
    assert_eq!(
        d["unparsed_headings"], 0,
        "headings above ## Log are the block, not sections"
    );
    assert_eq!(d["size_bytes"], CHANNEL.len());
    assert_eq!(indexes(&d["last"]), [0, 1, 2, 3, 4]);
    assert_eq!(d["last"][1]["id"], "F1");
    assert_eq!(d["last"][1]["qualifier"], "P2");
    assert!(d["last"][1]["heading"].is_string(), "headings default on");
    assert_eq!(
        d["agents"]["CD"],
        json!({"entries": 2, "last_index": 4, "last_time": "2026-12-01 10:20 -0800"})
    );
    let order: Vec<&str> = d["agents"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(order, ["CD", "EF", "AB"], "most recent first");
    assert_eq!(d["identity"], "self-declared");
    assert_eq!(d["me"], Value::Null);
    assert_eq!(
        d["ack_suppression"],
        json!({"enabled": null, "suppressed_total": null})
    );
    let d = doc(&mut server, "collab_status", json!({"last": 2}));
    assert_eq!(indexes(&d["last"]), [3, 4]);
}

#[test]
fn status_finds_entries_addressed_to_me_since_my_last_post() {
    let fx = Fixture::new("addressed");
    let mut server = fx.server(true);
    let d = doc(&mut server, "collab_status", json!({"agent": " ab "}));
    assert_eq!(d["me"], "AB");
    assert_eq!(d["my_last_index"], 2);
    assert_eq!(d["addressed_scanned_from"], 3);
    assert_eq!(d["addressed_more"], false);
    let hits = &d["addressed_to_me"];
    assert_eq!(indexes(hits), [3, 4]);
    assert_eq!(hits[0]["why"], json!(["addressed", "named"]));
    assert_eq!(hits[1]["why"], json!(["answers_yours", "named"]));
    let d = doc(
        &mut server,
        "collab_status",
        json!({"agent": "AB", "addressed": false}),
    );
    assert_eq!(d["addressed_to_me"], Value::Null);
    // Someone who never posted: the last 50 entries are scanned; @CD-free text never tags them.
    let d = doc(&mut server, "collab_status", json!({"agent": "ZZ"}));
    assert_eq!(d["my_last_index"], Value::Null);
    assert_eq!(d["addressed_to_me"], json!([]));
}

#[test]
fn status_compact_uses_tables_and_drops_canonical_headings() {
    let fx = Fixture::new("status_compact");
    let mut server = fx.server(true);
    let d = doc(
        &mut server,
        "collab_status",
        json!({"format": "compact", "agent": "AB"}),
    );
    let cols: Vec<&str> = d["last"]["columns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap())
        .collect();
    assert_eq!(
        cols,
        [
            "index",
            "agent",
            "time",
            "type",
            "id",
            "qualifier",
            "summary",
            "line",
            "truncated"
        ]
    );
    assert_eq!(d["last"]["rows"].as_array().unwrap().len(), 5);
    assert_eq!(
        d["agents"]["columns"],
        json!(["agent", "entries", "last_index", "last_time"])
    );
    assert_eq!(d["agents"]["rows"][0][0], "CD");
    assert_eq!(
        d["addressed_to_me"]["columns"]
            .as_array()
            .unwrap()
            .last()
            .unwrap(),
        "why"
    );
}

#[test]
fn status_rejects_bad_arguments_without_echoing_them() {
    let fx = Fixture::new("status_bad");
    let mut server = fx.server(true);
    for (args, want) in [
        (
            json!({"nope": 1}),
            "collab_status: unknown argument (see the tool schema)",
        ),
        (json!({"last": 0}), "collab_status: last must be 1-50"),
        (
            json!({"last": true}),
            "collab_status: last must be an integer",
        ),
        (
            json!({"last": null}),
            "collab_status: last must not be null (leave it out instead)",
        ),
        (
            json!({"format": "wide"}),
            "collab_status: format must be compact",
        ),
        (
            json!({"addressed": 1}),
            "collab_status: addressed must be a boolean",
        ),
    ] {
        assert_eq!(bad_args(&mut server, "collab_status", args), want);
    }
    for agent in ["OWNER", "Q7", "secret-name-xyz", "a\nb", "1AB"] {
        let msg = bad_args(&mut server, "collab_status", json!({"agent": agent}));
        assert!(msg.starts_with("agent "), "{msg}");
        assert!(!msg.contains(agent), "value echoed: {msg}");
    }
}

// ── collab_headers ───────────────────────────────────────────────────────────

#[test]
fn headers_default_newest_page_with_receipt_free_previews() {
    let fx = Fixture::new("headers");
    let mut server = fx.server(true);
    let d = doc(&mut server, "collab_headers", json!({}));
    let keys: Vec<&str> = d.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        [
            "ok",
            "state",
            "reason",
            "total_entries",
            "returned",
            "more",
            "next_since",
            "prev_until",
            "cursor",
            "since_beyond_end",
            "entries",
            "channel"
        ]
    );
    assert_eq!(
        (d["returned"].as_u64(), d["more"].as_bool()),
        (Some(5), Some(false))
    );
    assert_eq!(d["prev_until"], Value::Null);
    assert_eq!(d["next_since"], 5);
    let first = &d["entries"][0];
    let row_keys: Vec<&str> = first
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        row_keys,
        [
            "index",
            "anchor",
            "agent",
            "time",
            "type",
            "id",
            "qualifier",
            "summary",
            "part",
            "archive",
            "line",
            "body_chars",
            "heading",
            "preview",
            "truncated"
        ]
    );
    assert_eq!(first["anchor"].as_str().unwrap().len(), 12);
    assert_eq!(first["preview"], "hello world second line");
    assert_eq!(first["truncated"], false);
    assert_eq!(
        first["body_chars"],
        "hello   world\nsecond line".chars().count()
    );
    assert_eq!(first["id"], Value::Null);
    assert_eq!(first["part"], 0);
    let cursor = &d["cursor"];
    assert_eq!(cursor["index"], 5);
    let full = cursor["anchor"].as_str().unwrap();
    assert_eq!(full.len(), 64);
    assert!(full.starts_with(d["entries"][4]["anchor"].as_str().unwrap()));
    let d = doc(
        &mut server,
        "collab_headers",
        json!({"preview": 0, "headings": false}),
    );
    assert!(d["entries"][0].get("preview").is_none() && d["entries"][0].get("heading").is_none());
    let d = doc(&mut server, "collab_headers", json!({"preview": 5}));
    assert_eq!(
        (
            d["entries"][0]["preview"].as_str(),
            d["entries"][0]["truncated"].as_bool()
        ),
        (Some("hello"), Some(true))
    );
}

#[test]
fn headers_page_backward_and_forward_with_cursors() {
    let fx = Fixture::new("paging");
    let mut server = fx.server(true);
    let d = doc(&mut server, "collab_headers", json!({"limit": 2}));
    assert_eq!(indexes(&d["entries"]), [3, 4]);
    assert_eq!(
        (d["more"].as_bool(), d["prev_until"].as_u64()),
        (Some(true), Some(3))
    );
    let d = doc(
        &mut server,
        "collab_headers",
        json!({"limit": 2, "until": 3}),
    );
    assert_eq!(indexes(&d["entries"]), [1, 2]);
    assert_eq!(d["next_since"], 3);

    let mut d = doc(
        &mut server,
        "collab_headers",
        json!({"since": 0, "limit": 2}),
    );
    let mut seen = indexes(&d["entries"]);
    assert_eq!(
        (d["more"].as_bool(), d["next_since"].as_u64()),
        (Some(true), Some(2))
    );
    while d["more"] == true {
        let cursor = d["cursor"].clone();
        d = doc(
            &mut server,
            "collab_headers",
            json!({"cursor": cursor, "limit": 2}),
        );
        assert_eq!(d["state"], "ok");
        seen.extend(indexes(&d["entries"]));
    }
    assert_eq!(seen, [0, 1, 2, 3, 4]);
    assert_eq!(d["cursor"]["index"], 5);

    let d = doc(&mut server, "collab_headers", json!({"since": 9}));
    assert_eq!(
        (d["returned"].as_u64(), d["since_beyond_end"].as_bool()),
        (Some(0), Some(true))
    );
    let d = doc(
        &mut server,
        "collab_headers",
        json!({"since": 1, "until": 3}),
    );
    assert_eq!(indexes(&d["entries"]), [1, 2]);
}

#[test]
fn headers_cursor_mismatch_restarts_at_the_end() {
    let fx = Fixture::new("mismatch");
    let mut server = fx.server(true);
    let stale = json!({"index": 2, "anchor": "a".repeat(64)});
    let d = doc(&mut server, "collab_headers", json!({"cursor": stale}));
    assert_eq!(d["state"], "cursor_mismatch");
    assert_eq!(d["reason"], "the entry before the cursor is not there");
    assert_eq!(d["next_since"], 5);
    assert_eq!(d["cursor"]["index"], 5);
    assert_eq!(d["entries"], json!([]));
    let beyond = json!({"index": 9, "anchor": "b".repeat(64)});
    assert_eq!(
        doc(&mut server, "collab_headers", json!({"cursor": beyond}))["state"],
        "cursor_mismatch"
    );
    let zero = doc(
        &mut server,
        "collab_headers",
        json!({"cursor": {"index": 0, "anchor": null}}),
    );
    assert_eq!(indexes(&zero["entries"]), [0, 1, 2, 3, 4]);
}

#[test]
fn headers_filter_by_agent_type_and_query() {
    let fx = Fixture::new("filters");
    let mut server = fx.server(true);
    assert_eq!(
        indexes(&doc(&mut server, "collab_headers", json!({"agent": "cd"}))["entries"]),
        [1, 4]
    );
    assert_eq!(
        indexes(&doc(&mut server, "collab_headers", json!({"type": " finding "}))["entries"]),
        [1]
    );
    let d = doc(&mut server, "collab_headers", json!({"query": "NEEDLE"}));
    assert_eq!(d["returned"], 0);
    let d = doc(
        &mut server,
        "collab_headers",
        json!({"query": "NEEDLE", "search_body": true}),
    );
    assert_eq!(indexes(&d["entries"]), [1]);
    assert_eq!(d["entries"][0]["hit"], json!(["body"]));
    let d = doc(
        &mut server,
        "collab_headers",
        json!({"query": "bug", "search_body": true}),
    );
    assert_eq!(d["entries"][0]["hit"], json!(["heading"]));
    let d = doc(
        &mut server,
        "collab_headers",
        json!({"agent": "ab", "limit": 1}),
    );
    assert_eq!(indexes(&d["entries"]), [2]);
    assert_eq!(d["more"], true);
    assert!(doc(&mut server, "collab_headers", json!({}))["entries"][0]
        .get("hit")
        .is_none());
}

#[test]
fn headers_compact_is_columns_and_rows_with_canonical_headings_null() {
    let fx = Fixture::new("headers_compact");
    let mut server = fx.server(true);
    let d = doc(&mut server, "collab_headers", json!({"format": "compact"}));
    let cols = d["entries"]["columns"].as_array().unwrap();
    let heading = cols.iter().position(|c| c == "heading").unwrap();
    let rows = d["entries"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 5);
    assert!(rows.iter().all(|r| r[heading].is_null()));
    let empty = doc(
        &mut server,
        "collab_headers",
        json!({"format": "compact", "agent": "zz"}),
    );
    assert_eq!(empty["entries"], json!({"columns": [], "rows": []}));
}

#[test]
fn headers_rejects_bad_arguments() {
    let fx = Fixture::new("headers_bad");
    let mut server = fx.server(true);
    let cursor = json!({"index": 0, "anchor": null});
    for (args, want) in [
        (json!({"limit": 501}), "collab_headers: limit must be 1-500"),
        (json!({"since": -1}), "collab_headers: since must be >= 0"),
        (json!({"since": 1, "cursor": cursor}), "collab_headers: pass since or cursor, not both"),
        (json!({"since": 3, "until": 2}), "collab_headers: until must not be below since"),
        (json!({"cursor": {"index": 1, "anchor": null}}),
            "collab_headers: cursor must be {\"index\": N, \"anchor\": 64 hex digits, or null at 0}"),
        (json!({"cursor": {"pos": 1}}),
            "collab_headers: cursor must be a cursor a headers read returned, or a saved bridge cursor"),
        (json!({"cursor": []}), "collab_headers: cursor must be an object"),
        (json!({"agent": "   "}), "collab_headers: agent must be text of 1 to 200 characters"),
        (json!({"format": "rows"}), "collab_headers: format must be compact"),
        (json!({"since": 9_223_372_036_854_775_807_u64 + 1}),
            "collab_headers: since must be <= 9223372036854775807"),
    ] {
        assert_eq!(bad_args(&mut server, "collab_headers", args), want);
    }
    let msg = bad_args(&mut server, "collab_headers", json!({"type": "WHATEVER"}));
    assert!(
        msg.starts_with("collab_headers: type must be one of STATUS, READY"),
        "{msg}"
    );
}

// ── collab_fetch ─────────────────────────────────────────────────────────────

#[test]
fn fetch_by_index_range_anchor_and_id() {
    let fx = Fixture::new("fetch");
    let mut server = fx.server(true);
    let d = doc(&mut server, "collab_fetch", json!({"indexes": [0, 99, 99]}));
    let keys: Vec<&str> = d.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        [
            "ok",
            "state",
            "reason",
            "total_entries",
            "returned",
            "more",
            "missing",
            "ambiguous",
            "entries",
            "channel"
        ]
    );
    assert_eq!(
        d["missing"],
        json!({"indexes": [99], "anchors": [], "ids": []})
    );
    let row = &d["entries"][0];
    assert_eq!(
        row["body"], "hello   world\nsecond line",
        "receipt line stripped"
    );
    assert_eq!(row["body_truncated"], false);
    assert_eq!(row["anchor_sha256"].as_str().unwrap().len(), 64);
    assert!(row["heading"].is_string() && row.get("preview").is_none());

    let d = doc(&mut server, "collab_fetch", json!({"start": 3, "end": 40}));
    assert_eq!(indexes(&d["entries"]), [3, 4]);

    let anchor = doc(&mut server, "collab_headers", json!({}))["entries"][2]["anchor"].clone();
    let d = doc(
        &mut server,
        "collab_fetch",
        json!({"anchors": [anchor, "0123456789ab"]}),
    );
    assert_eq!(indexes(&d["entries"]), [2]);
    assert_eq!(d["missing"]["anchors"], json!(["0123456789ab"]));

    let d = doc(
        &mut server,
        "collab_fetch",
        json!({"ids": ["ab-q1", " nope "], "indexes": [0]}),
    );
    assert_eq!(
        indexes(&d["entries"]),
        [0, 3, 4],
        "all id matches, sorted with indexes"
    );
    assert_eq!(d["missing"]["ids"], json!(["nope"]));
}

#[test]
fn fetch_shares_max_chars_across_bodies() {
    let fx = Fixture::new("budget");
    let mut server = fx.server(true);
    let d = doc(
        &mut server,
        "collab_fetch",
        json!({"indexes": [0, 1], "max_chars": 3}),
    );
    assert_eq!(
        (
            d["entries"][0]["body"].as_str(),
            d["entries"][0]["body_truncated"].as_bool()
        ),
        (Some("hel"), Some(true))
    );
    assert_eq!(
        (
            d["entries"][1]["body"].as_str(),
            d["entries"][1]["body_truncated"].as_bool()
        ),
        (Some(""), Some(true))
    );
}

#[test]
fn fetch_caps_entries_at_fetch_max() {
    let mut channel = String::from("## Log\n\n");
    for i in 0..25 {
        channel.push_str(&format!("### [AB] t{i} · NOTE — n{i}\nbody {i}\n\n"));
    }
    let fx = Fixture::with("fetch_max", &channel);
    let mut server = fx.server(true);
    let d = doc(&mut server, "collab_fetch", json!({"start": 0, "end": 24}));
    assert_eq!(
        (d["returned"].as_u64(), d["more"].as_bool()),
        (Some(20), Some(true))
    );
    let too_many: Vec<u64> = (0..21).collect();
    assert_eq!(
        bad_args(&mut server, "collab_fetch", json!({"indexes": too_many})),
        "collab_fetch: indexes must be a list of 1-20 items"
    );
}

#[test]
fn fetch_rejects_bad_arguments() {
    let fx = Fixture::new("fetch_bad");
    let mut server = fx.server(true);
    for (args, want) in [
        (
            json!({}),
            "collab_fetch: name an index, a range, an anchor or an id",
        ),
        (
            json!({"start": 1}),
            "collab_fetch: a range needs both start and end",
        ),
        (
            json!({"start": 3, "end": 1}),
            "collab_fetch: the range end must not be below its start",
        ),
        (
            json!({"indexes": [-1]}),
            "collab_fetch: index must be a whole number from 0 to 9223372036854775807",
        ),
        (
            json!({"anchors": ["ABCDEF012345"]}),
            "collab_fetch: an anchor must be 12 to 64 lowercase hex digits",
        ),
        (
            json!({"anchors": ["abc"]}),
            "collab_fetch: an anchor must be 12 to 64 lowercase hex digits",
        ),
        (
            json!({"ids": [""]}),
            "collab_fetch: id must be text of 1 to 200 characters",
        ),
        (
            json!({"max_chars": 0}),
            "collab_fetch: max_chars must be 1-100000",
        ),
        (
            json!({"indexes": []}),
            "collab_fetch: indexes must be a list of 1-20 items",
        ),
    ] {
        assert_eq!(bad_args(&mut server, "collab_fetch", args), want);
    }
}

// ── settings ─────────────────────────────────────────────────────────────────

#[test]
fn store_off_refuses_every_tool_without_reading() {
    let fx = Fixture::new("store_off");
    fx.config(&json!({"collab": {"store": {"mode": "off", "rotation": true}}}));
    fs::remove_file(&fx.channel).unwrap();
    let mut server = fx.server(true);
    for tool in TOOL_NAMES {
        let result = call(&mut server, tool, json!({"indexes": [0]}));
        assert_eq!(result["isError"], false);
        let d = &result["structuredContent"];
        assert_eq!(
            (d["ok"].as_bool(), d["reason"].as_str()),
            (Some(false), Some("collab_off"))
        );
        assert!(d["error"]
            .as_str()
            .unwrap()
            .contains(&format!("{tool} skipped, nothing read or written")));
        assert_eq!(d["store"]["rotation"], true);
        assert_eq!(d["store"]["index_dir"], Value::Null);
    }
    // An invalid store setting falls back to plain Markdown: the tools stay on.
    fx.config(&json!({"collab": {"store": "sideways"}}));
    let d = doc(&mut server, "collab_status", json!({}));
    assert_eq!(d["ok"], false);
    assert!(d["error"].as_str().unwrap().starts_with("no channel at "));
}

#[test]
fn headers_switches_hide_tools_and_refuse_calls() {
    let fx = Fixture::new("switches");
    fx.config(&json!({"collab": {"headers": {"enabled": false}}}));
    let mut server = fx.server(true);
    let names = tool_names(&mut server);
    assert!(
        names.contains(&"collab_fetch".to_owned()) && !names.contains(&"collab_headers".to_owned())
    );
    let init = rpc(
        &mut server,
        "initialize",
        json!({"protocolVersion": "2025-06-18"}),
    );
    assert!(!init["result"]["instructions"]
        .as_str()
        .unwrap()
        .contains("collab_headers"));
    let result = call(&mut server, "collab_headers", json!({}));
    assert_eq!(result["isError"], false);
    let d = &result["structuredContent"];
    assert_eq!(d["reason"], "headers_off");
    assert_eq!(
        d["error"],
        "collab.headers.enabled is false: `collab.py headers --set-enabled on` turns it on"
    );
    assert_eq!(d["headers"]["source"], "config");

    fx.config(
        &json!({"collab": {"headers": {"page_size": 0, "bogus": 1, "fetch_enabled": "yes"}}}),
    );
    let names = tool_names(&mut server);
    assert!(!names
        .iter()
        .any(|n| n == "collab_headers" || n == "collab_fetch"));
    assert!(names.contains(&"collab_status".to_owned()));
    let d = doc(&mut server, "collab_fetch", json!({"indexes": [0]}));
    assert_eq!(d["reason"], "fetch_off");
    assert_eq!(d["headers"]["error"], "invalid_config");
    assert_eq!(
        d["headers"]["problems"],
        json!([
            "collab.headers.bogus is not a known key (known: enabled, fetch_enabled, page_size, page_size_max, preview_chars, preview_max, anchor_chars, field_chars, query_chars, fetch_max, fetch_chars)",
            "collab.headers.fetch_enabled must be true or false",
            "collab.headers.page_size must be a whole number from 1"
        ])
    );
    assert!(d["error"]
        .as_str()
        .unwrap()
        .starts_with("collab.headers is off until config.json is fixed: "));

    fx.config(&json!({"collab": {"headers": {"page_size": 9, "page_size_max": 5}}}));
    let d = doc(&mut server, "collab_headers", json!({}));
    assert_eq!(
        d["headers"]["problems"],
        json!(["collab.headers.page_size must not exceed page_size_max"])
    );
}

#[test]
fn configured_limits_shape_defaults_and_schemas() {
    let fx = Fixture::new("limits");
    fx.config(
        &json!({"collab": {"headers": {"page_size": 2, "anchor_chars": 16, "fetch_max": 3}}}),
    );
    let mut server = fx.server(true);
    let d = doc(&mut server, "collab_headers", json!({}));
    assert_eq!(indexes(&d["entries"]), [3, 4]);
    assert_eq!(d["entries"][0]["anchor"].as_str().unwrap().len(), 16);
    let tools = rpc(&mut server, "tools/list", json!({}))["result"]["tools"].clone();
    let fetch = tools
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "collab_fetch")
        .unwrap();
    assert_eq!(fetch["inputSchema"]["properties"]["indexes"]["maxItems"], 3);
    assert!(fetch["description"].as_str().unwrap().contains(">=16 hex"));
    assert_eq!(
        bad_args(
            &mut server,
            "collab_fetch",
            json!({"anchors": ["0123456789abcd"]})
        ),
        "collab_fetch: an anchor must be 16 to 64 lowercase hex digits"
    );
}

#[test]
fn unreadable_config_switches_headers_off() {
    let fx = Fixture::new("cfg_bad");
    fx.tmp.write("config.json", "{not json");
    let mut server = fx.server(true);
    let d = doc(&mut server, "collab_headers", json!({}));
    assert_eq!(d["headers"]["error"], "config_unreadable");
    assert_eq!(
        d["headers"]["problems"],
        json!(["config.json can not be read (config_unreadable)"])
    );
    assert_eq!(doc(&mut server, "collab_status", json!({}))["ok"], true);
}

// ── fail-closed reads ────────────────────────────────────────────────────────

#[test]
fn rotated_channels_are_held() {
    let fx = Fixture::with(
        "rotated",
        &format!("<!-- agent-collab rotation: part 1 -->\n{CHANNEL}"),
    );
    let mut server = fx.server(true);
    for tool in ["collab_headers", "collab_fetch"] {
        let result = call(&mut server, tool, minimal_args(tool));
        assert_eq!(result["isError"], true);
        assert_eq!(result["structuredContent"]["state"], "rotation_hold");
        assert_eq!(result["structuredContent"]["ok"], false);
    }
    let result = call(&mut server, "collab_status", json!({}));
    assert_eq!(result["isError"], true);
    assert!(result["structuredContent"]["error"]
        .as_str()
        .unwrap()
        .contains("rotated"));

    let fx = Fixture::new("journal");
    fx.tmp.write("collab.md.rotation.json", "{}");
    let mut server = fx.server(true);
    assert_eq!(
        call(&mut server, "collab_headers", json!({}))["structuredContent"]["state"],
        "rotation_hold"
    );
}

#[test]
fn missing_nul_oversized_and_linked_channels_are_refused() {
    let fx = Fixture::new("missing");
    fs::remove_file(&fx.channel).unwrap();
    let mut server = fx.server(true);
    for tool in TOOL_NAMES {
        if tool == "roster_status" {
            // roster_status reads config and stays off/ok when mai_roster is disabled.
            continue;
        }
        let result = call(&mut server, tool, minimal_args(tool));
        assert_eq!(result["isError"], true, "{tool}");
        assert!(result["structuredContent"]["error"]
            .as_str()
            .unwrap()
            .starts_with("no channel at "));
    }

    let fx = Fixture::with("nul", "## Log\n\n### [AB] t · NOTE\nx\0y\n");
    let mut server = fx.server(true);
    let result = call(&mut server, "collab_status", json!({}));
    assert_eq!(result["isError"], true);
    assert!(result["structuredContent"]["error"]
        .as_str()
        .unwrap()
        .contains("NUL"));

    let fx = Fixture::new("big");
    fs::OpenOptions::new()
        .write(true)
        .open(&fx.channel)
        .unwrap()
        .set_len(MAX_CHANNEL_BYTES as u64 + 1)
        .unwrap();
    let mut server = fx.server(true);
    let result = call(&mut server, "collab_headers", json!({}));
    assert_eq!(result["isError"], true);
    assert!(result["structuredContent"]["error"]
        .as_str()
        .unwrap()
        .contains("archive it"));

    let fx = Fixture::new("link");
    let link = fx.tmp.path.join("link.md");
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(&fx.channel, &link);
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(&fx.channel, &link);
    match made {
        Ok(()) => {
            let mut cfg = ServerConfig::eager(fx.tmp.path.clone());
            cfg.collab_file = Some(link);
            let mut server = McpServer::new(cfg);
            let result = call(&mut server, "collab_status", json!({}));
            assert_eq!(result["isError"], true);
            assert!(result["structuredContent"]["error"]
                .as_str()
                .unwrap()
                .contains("not a plain file"));
        }
        Err(e) => eprintln!("symlink case skipped: {e}"),
    }
}

// ── stdio + wire size ────────────────────────────────────────────────────────

#[test]
fn stdio_round_trip_with_collab_file_flag() {
    let fx = Fixture::new("stdio");
    let mut child = Command::new(env!("CARGO_BIN_EXE_fw-mcp"))
        .arg("--eager-tools")
        .arg("--skill-dir")
        .arg(&fx.tmp.path)
        .arg("--collab-file")
        .arg(&fx.channel)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn fw-mcp");
    {
        let stdin = child.stdin.as_mut().unwrap();
        for line in [
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"collab_headers","arguments":{"limit":1}}}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"collab_post","arguments":{}}}"#,
        ] {
            writeln!(stdin, "{line}").unwrap();
        }
    }
    let out = child.wait_with_output().expect("fw-mcp exits");
    assert!(out.status.success());
    let lines: Vec<Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 4);
    let names: Vec<&str> = lines[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(TOOL_NAMES.iter().all(|t| names.contains(t)));
    assert_eq!(
        lines[2]["result"]["structuredContent"]["entries"][0]["index"],
        4
    );
    assert_eq!(
        lines[3]["error"]["code"], ERR_INVALID_PARAMS,
        "collab_post requires type and body"
    );
}

/// serde_json formatter with Python's default `json.dumps` separators (`", "` and `": "`).
struct PythonDefault;

impl serde_json::ser::Formatter for PythonDefault {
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

fn python_default_bytes(value: &Value) -> usize {
    let mut out = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(&mut out, PythonDefault);
    serde::Serialize::serialize(value, &mut ser).unwrap();
    out.len()
}

#[test]
fn compact_wire_text_is_smaller_than_python_default_separators() {
    let mut channel = String::from("# Channel\n\n## Log\n\n");
    for i in 0..60 {
        let agent = ["AB", "CD", "EF"][i % 3];
        channel.push_str(&format!(
            "### [{agent}] 2026-12-01 10:{:02} -0800 · NOTE N{i} · P2 — summary number {i}\n\
             Body text for entry {i}, mentioning @AB and some detail.\n\n",
            i % 60
        ));
    }
    let fx = Fixture::with("wire", &channel);
    let mut server = fx.server(true);
    let cases = [
        ("collab_status", json!({"agent": "AB"})),
        ("collab_status", json!({"agent": "AB", "format": "compact"})),
        ("collab_headers", json!({})),
        ("collab_headers", json!({"format": "compact"})),
        ("collab_fetch", json!({"start": 40, "end": 59})),
    ];
    let (mut total_compact, mut total_python) = (0, 0);
    for (tool, args) in cases {
        let result = call(&mut server, tool, args.clone());
        let text = result["content"][0]["text"].as_str().unwrap();
        let payload = &result["structuredContent"];
        assert_eq!(text, encode_compact_string(payload).unwrap());
        let python = python_default_bytes(payload);
        let compact = text.len();
        assert!(compact < python, "{tool} {args}: {compact} vs {python}");
        println!(
            "wire bytes {tool} {args}: compact {compact} vs python-default {python} (saves {} = {:.1}%)",
            python - compact,
            100.0 * (python - compact) as f64 / python as f64
        );
        total_compact += compact;
        total_python += python;
    }
    println!(
        "wire bytes total: compact {total_compact} vs python-default {total_python} (saves {} = {:.1}%)",
        total_python - total_compact,
        100.0 * (total_python - total_compact) as f64 / total_python as f64
    );
}

/// The smallest valid arguments for `tool`.
fn minimal_args(tool: &str) -> Value {
    match tool {
        "collab_fetch" => json!({"indexes": [0]}),
        "collab_post" => json!({
            "agent": "AB",
            "type": "NOTE",
            "body": "hello",
            "allow_stale": true
        }),
        _ => json!({}),
    }
}

#[test]
fn status_counts_unparsed_headings_inside_the_log() {
    let fx = Fixture::with(
        "unparsed",
        "## Log\n\n### loose heading\nnote\n\n### [AB] t · NOTE\nx\n",
    );
    let mut server = fx.server(true);
    let d = doc(&mut server, "collab_status", json!({}));
    assert_eq!(
        (d["total_entries"].as_u64(), d["unparsed_headings"].as_u64()),
        (Some(1), Some(1))
    );
    assert_eq!(d["last"][0]["line"], 6);
}

#[test]
fn headers_large_500x500_page_is_not_truncated_by_default_compact_cap() {
    let mut body = String::from("## Log\n\n");
    let preview_fill = "x".repeat(520);
    for i in 0..550 {
        body.push_str(&format!(
            "### [AB] 2026-12-05T12:{:02}:{:02}Z · NOTE #{i}\n{preview_fill}\n\n",
            (i / 60) % 60,
            i % 60
        ));
    }
    let fx = Fixture::with("large_headers_500x500", &body);
    let mut server = fx.server(true);
    let result = call(
        &mut server,
        "collab_headers",
        json!({"limit": 500, "preview": 500}),
    );
    assert_eq!(result["isError"], false);
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(
        text.len() > 256 * 1024,
        "expected >256 KiB payload to exercise default compact cap, got {} bytes",
        text.len()
    );
    assert!(
        !text.ends_with("[truncated]"),
        "collab_headers must not be truncated by bound_tool_answer"
    );
    let parsed: Value = serde_json::from_str(text).expect("must remain valid JSON");
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["returned"], 500);
    assert_eq!(result["structuredContent"]["ok"], true);
    assert_eq!(result["structuredContent"]["returned"], 500);
}

// ── collab_read ──────────────────────────────────────────────────────────────

#[test]
fn read_tail_since_filters_and_body_options() {
    let fx = Fixture::new("read_core");
    let mut server = fx.server(true);

    // Default tail read (all 5 entries, bodies included, delivery receipt stripped).
    let d = doc(&mut server, "collab_read", json!({}));
    assert_eq!(d["ok"], true);
    assert!(d.get("channel").is_none(), "channel only included in verbose mode");
    assert_eq!(d["total_entries"], 5);
    assert_eq!(d["next_since"], 5);
    assert_eq!(d["returned"], 5);
    assert_eq!(d["more"], false);
    assert_eq!(d["since_beyond_end"], false);
    assert_eq!(indexes(&d["entries"]), [0, 1, 2, 3, 4]);
    assert_eq!(d["entries"][0]["body"], "hello   world\nsecond line");
    assert!(d["entries"][0].get("heading").is_none(), "canonical heading omitted by default");

    // Tail limit.
    let d = doc(&mut server, "collab_read", json!({"last": 2}));
    assert_eq!(indexes(&d["entries"]), [3, 4]);
    assert_eq!(d["more"], true);
    assert_eq!(d["next_since"], 5);

    // Incremental forward paging via since + last.
    let p1 = doc(&mut server, "collab_read", json!({"since": 0, "last": 2}));
    assert_eq!(indexes(&p1["entries"]), [0, 1]);
    assert_eq!(p1["more"], true);
    assert_eq!(p1["next_since"], 2);

    let p2 = doc(&mut server, "collab_read", json!({"since": 2, "last": 2}));
    assert_eq!(indexes(&p2["entries"]), [2, 3]);
    assert_eq!(p2["more"], true);
    assert_eq!(p2["next_since"], 4);

    let p3 = doc(&mut server, "collab_read", json!({"since": 4, "last": 2}));
    assert_eq!(indexes(&p3["entries"]), [4]);
    assert_eq!(p3["more"], false);
    assert_eq!(p3["next_since"], 5);

    // since beyond end.
    let beyond = doc(&mut server, "collab_read", json!({"since": 99}));
    assert_eq!(beyond["returned"], 0);
    assert_eq!(beyond["since_beyond_end"], true);
    assert_eq!(beyond["next_since"], 5);

    // Filter by agent and type.
    let by_agent = doc(&mut server, "collab_read", json!({"agent": "cd", "last": 1}));
    assert_eq!(indexes(&by_agent["entries"]), [4]);
    assert_eq!(by_agent["more"], true);

    let by_type = doc(&mut server, "collab_read", json!({"type": "finding"}));
    assert_eq!(indexes(&by_type["entries"]), [1]);

    // include_body=false and max_body_chars truncation.
    let no_body = doc(&mut server, "collab_read", json!({"include_body": false, "last": 1}));
    assert!(no_body["entries"][0].get("body").is_none());

    let short = doc(&mut server, "collab_read", json!({"since": 0, "last": 1, "max_body_chars": 5}));
    assert_eq!(short["entries"][0]["body"], "hello");
    assert_eq!(short["entries"][0]["truncated"], true);

    // verbose includes channel and heading.
    let verb = doc(&mut server, "collab_read", json!({"since": 0, "last": 1, "verbose": true}));
    assert!(verb["channel"].is_string());
    assert!(verb["entries"][0]["heading"].is_string());
}

#[test]
fn read_rejects_bad_arguments() {
    let fx = Fixture::new("read_bad");
    let mut server = fx.server(true);
    for (args, want) in [
        (json!({"last": 0}), "collab_read: last must be 1-200"),
        (json!({"last": 201}), "collab_read: last must be 1-200"),
        (json!({"since": -1}), "collab_read: since must be >= 0"),
        (json!({"max_body_chars": 20001}), "collab_read: max_body_chars must be 0-20000"),
        (json!({"nope": 1}), "collab_read: unknown argument (see the tool schema)"),
    ] {
        assert_eq!(bad_args(&mut server, "collab_read", args), want);
    }
    let msg = bad_args(&mut server, "collab_read", json!({"type": "BOGUS"}));
    assert!(msg.starts_with("collab_read: type must be one of STATUS"), "{msg}");
}

// ── collab_post ──────────────────────────────────────────────────────────────

#[test]
fn post_appends_entry_and_respects_expect_total() {
    let fx = Fixture::new("post_ok");
    let mut server = fx.server(true);
    let before_bytes = fs::read_to_string(&fx.channel).unwrap();

    // Stale expect_total is refused with code 6 and leaves file untouched.
    let stale = call(
        &mut server,
        "collab_post",
        json!({
            "agent": "ab",
            "type": "NOTE",
            "summary": "should fail",
            "body": "stale attempt",
            "expect_total": 4
        }),
    );
    assert_eq!(stale["isError"], true);
    assert_eq!(stale["structuredContent"]["ok"], false);
    assert_eq!(stale["structuredContent"]["code"], 6);
    assert_eq!(fs::read_to_string(&fx.channel).unwrap(), before_bytes);

    // Exact expect_total appends cleanly.
    let d = doc(
        &mut server,
        "collab_post",
        json!({
            "agent": "ab",
            "type": "NOTE",
            "summary": "appended entry",
            "body": "line one\nline two",
            "expect_total": 5
        }),
    );
    assert_eq!(d["ok"], true);
    assert_eq!(d["agent"], "AB");
    assert_eq!(d["index"], 5);
    assert_eq!(d["total_entries"], 6);
    assert_eq!(d["next_since"], 6);
    let heading = d["heading"].as_str().unwrap();
    assert!(heading.starts_with("### [AB] "));
    assert!(heading.ends_with(" · NOTE — appended entry"));

    // Verify append-only: existing prefix is byte-identical.
    let after_bytes = fs::read_to_string(&fx.channel).unwrap();
    assert!(after_bytes.starts_with(&before_bytes));
    assert!(after_bytes.contains("line one\nline two\n"));

    // Verify lock file was cleaned up.
    assert!(!fx.tmp.path.join("collab.md.lock").exists());

    // Round-trip via collab_read.
    let read = doc(&mut server, "collab_read", json!({"since": 5}));
    assert_eq!(read["returned"], 1);
    assert_eq!(read["entries"][0]["agent"], "AB");
    assert_eq!(read["entries"][0]["summary"], "appended entry");
    assert_eq!(read["entries"][0]["body"], "line one\nline two");

    // Typed entry: FINDING with valid id and severity using allow_stale=true.
    let finding = doc(
        &mut server,
        "collab_post",
        json!({
            "agent": "CD",
            "type": "FINDING",
            "id": "CD1",
            "qualifier": "P1",
            "summary": "real issue",
            "body": "details here",
            "allow_stale": true
        }),
    );
    assert_eq!(finding["ok"], true);
    assert_eq!(finding["index"], 6);
    assert_eq!(finding["total_entries"], 7);
}

#[test]
fn post_validates_arguments_and_protocol_invariants() {
    let fx = Fixture::new("post_val");
    let mut server = fx.server(true);

    // BadArguments (-32602) checks.
    for (args, want) in [
        (json!({"body": "hi", "allow_stale": true}), "collab_post: type is required"),
        (json!({"type": "NOTE", "allow_stale": true}), "collab_post: body is required"),
        (
            json!({"agent": "AB", "type": "NOTE", "body": "hi"}),
            "collab_post: use expect_total=total_entries or allow_stale=true",
        ),
        (
            json!({"agent": "AB", "type": "NOTE", "summary": "x".repeat(61), "body": "hi", "allow_stale": true}),
            "collab_post: summary must be at most 60 characters",
        ),
        (
            json!({"agent": "AB", "type": "NOTE", "qualifier": "x".repeat(41), "body": "hi", "allow_stale": true}),
            "collab_post: qualifier must be at most 40 characters",
        ),
    ] {
        assert_eq!(bad_args(&mut server, "collab_post", args), want);
    }

    // Missing agent on shared server.
    let missing_agent = bad_args(
        &mut server,
        "collab_post",
        json!({"type": "NOTE", "body": "hi", "allow_stale": true}),
    );
    assert!(missing_agent.starts_with("agent is required"), "{missing_agent}");

    // Protocol-level refusals (isError: true, code: 2).
    for args in [
        // FINDING missing id
        json!({"agent": "AB", "type": "FINDING", "qualifier": "P1", "body": "x", "allow_stale": true}),
        // FINDING wrong severity
        json!({"agent": "AB", "type": "FINDING", "id": "AB1", "qualifier": "HIGH", "body": "x", "allow_stale": true}),
        // RESPONSE wrong outcome
        json!({"agent": "AB", "type": "RESPONSE", "id": "F1", "qualifier": "maybe", "body": "x", "allow_stale": true}),
        // QUESTION wrong prefix
        json!({"agent": "AB", "type": "QUESTION", "id": "CD-Q1", "body": "x", "allow_stale": true}),
        // Body with ### heading
        json!({"agent": "AB", "type": "NOTE", "body": "ok\n### forged header", "allow_stale": true}),
        // Body with delivery receipt prefix
        json!({"agent": "AB", "type": "NOTE", "body": "<!-- collab-delivery: fake -->", "allow_stale": true}),
        // Whitespace-only body
        json!({"agent": "AB", "type": "NOTE", "body": "   \n\t  ", "allow_stale": true}),
    ] {
        let res = call(&mut server, "collab_post", args.clone());
        assert_eq!(res["isError"], true, "{args}");
        assert_eq!(res["structuredContent"]["ok"], false, "{args}");
        assert_eq!(res["structuredContent"]["code"], 2, "{args}");
    }
}

#[test]
fn post_refuses_secrets_without_writing_or_echoing() {
    let fx = Fixture::new("post_secret");
    let mut server = fx.server(true);
    let before = fs::read_to_string(&fx.channel).unwrap();

    let secrets = [
        concat!("AKIA", "IOSFODNN7EXAMPLE"),
        concat!("ghp_", "1234567890abcdefghijklmnopqrstuvwxyzABCD"),
        concat!("sk-ant-", "api03-1234567890abcdefghijklmno"),
        concat!("Bearer ", "eyJ", "hbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.", "eyJzdWIiOiIxMjM0NTY3ODkwIn0.abc1234567890"),
        concat!("https://user:", "s3cr3tP4ssword99@db.example.com/app"),
        concat!("API_KEY", "=super_secret_token_value_99"),
    ];

    for secret in secrets {
        let res = call(
            &mut server,
            "collab_post",
            json!({
                "agent": "AB",
                "type": "NOTE",
                "body": format!("leaked value: {secret}"),
                "allow_stale": true
            }),
        );
        assert_eq!(res["isError"], true, "secret should be refused: {secret}");
        assert_eq!(res["structuredContent"]["ok"], false);
        assert_eq!(res["structuredContent"]["code"], 3);
        let err = res["structuredContent"]["error"].as_str().unwrap();
        assert!(!err.contains(secret), "secret echoed in error: {err}");
    }

    assert_eq!(
        fs::read_to_string(&fx.channel).unwrap(),
        before,
        "no secret may ever be written to channel"
    );
}

#[test]
fn post_enforces_size_caps_and_symlink_safety() {
    let fx = Fixture::new("post_cap");
    let mut server = fx.server(true);
    let before = fs::read_to_string(&fx.channel).unwrap();

    // Exceeding POST_BODY_MAX (20,000 chars) fails argument validation.
    let too_many_chars = "a".repeat(20_001);
    assert_eq!(
        bad_args(
            &mut server,
            "collab_post",
            json!({"agent": "AB", "type": "NOTE", "body": too_many_chars, "allow_stale": true}),
        ),
        "collab_post: body must be 1-20000 characters"
    );

    // Multi-byte UTF-8 within 20,000 chars but over POST_MAX_ENTRY_BYTES (64 KiB) is refused.
    let multibyte_over_cap = "\u{1F600}".repeat(17_000); // 17,000 chars, 68,000 bytes > 65,536
    let res = call(
        &mut server,
        "collab_post",
        json!({"agent": "AB", "type": "NOTE", "body": multibyte_over_cap, "allow_stale": true}),
    );
    assert_eq!(res["isError"], true);
    assert_eq!(res["structuredContent"]["code"], 2);
    assert!(res["structuredContent"]["error"]
        .as_str()
        .unwrap()
        .contains("maximum size"));
    assert_eq!(fs::read_to_string(&fx.channel).unwrap(), before);

    // Symlinked channel is refused for posting.
    let link = fx.tmp.path.join("post_link.md");
    #[cfg(unix)]
    let made = std::os::unix::fs::symlink(&fx.channel, &link);
    #[cfg(windows)]
    let made = std::os::windows::fs::symlink_file(&fx.channel, &link);
    match made {
        Ok(()) => {
            let mut cfg = ServerConfig::eager(fx.tmp.path.clone());
            cfg.collab_file = Some(link);
            let mut link_server = McpServer::new(cfg);
            let res = call(
                &mut link_server,
                "collab_post",
                json!({"agent": "AB", "type": "NOTE", "body": "hi", "allow_stale": true}),
            );
            assert_eq!(res["isError"], true);
            assert!(res["structuredContent"]["error"]
                .as_str()
                .unwrap()
                .contains("not a plain file"));
            assert_eq!(fs::read_to_string(&fx.channel).unwrap(), before);
        }
        Err(e) => eprintln!("symlink post case skipped: {e}"),
    }
}

// ── roster_status ────────────────────────────────────────────────────────────

#[test]
fn roster_status_reports_defaults_and_evaluates_mai_reports() {
    let fx = Fixture::new("roster_default");
    let mut server = fx.server(true);

    // Default config: mai_roster is disabled.
    let d = doc(&mut server, "roster_status", json!({}));
    let keys: Vec<&str> = d.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        [
            "ok",
            "enabled",
            "target",
            "reserve",
            "active",
            "open",
            "effective_target",
            "reported_at",
            "pool",
            "decision",
            "idle_since",
            "last_nudge",
            "unanswered",
            "wake_result"
        ]
    );
    assert_eq!(d["ok"], true);
    assert_eq!(d["enabled"], false);
    assert_eq!(d["target"], 5);
    assert_eq!(d["reserve"], 1);
    assert_eq!(d["decision"], "off");
    assert_eq!(d["pool"], "unknown");

    // Rejects unexpected arguments.
    assert_eq!(
        bad_args(&mut server, "roster_status", json!({"extra": 1})),
        "roster_status: unknown argument (see the tool schema)"
    );

    // Enabled with an explicit FW-ROSTER record and an open codex-teams pool.
    let channel_with_mai = "<!-- agent-collab channel owner: A -->\n## Log\n\n\
         ### [MAI] 2026-12-01 10:00 +0000 · STATUS — roster check\n\
         FW-ROSTER {\"active\": 2, \"open\": 4}\n";
    let fx2 = Fixture::with("roster_enabled", channel_with_mai);
    fx2.config(&json!({
        "mai_roster": {
            "enabled": true,
            "channel": fx2.channel.display().to_string(),
            "target": 5,
            "reserve": 1,
            "grace_s": 0
        },
        "dispatch_gate": {
            "enabled": true,
            "pools": {
                "codex-teams": {
                    "agents": ["Mai"],
                    "enabled": true,
                    "meters": []
                }
            }
        }
    }));
    let mut cfg = ServerConfig::eager(fx2.tmp.path.clone());
    // 2026-12-01 10:05 +0000 = 1796119500 (5 min after report at 1796119200)
    cfg.fixed_now = Some(1_796_119_500.0);
    cfg.collab_file = Some(fx2.channel.clone());
    let mut server2 = McpServer::new(cfg);

    let d = doc(&mut server2, "roster_status", json!({}));
    assert_eq!(d["ok"], true);
    assert_eq!(d["enabled"], true);
    assert_eq!(d["active"], 2);
    assert_eq!(d["open"], 4);
    assert_eq!(d["effective_target"], 5);
    assert_eq!(d["pool"], "open");
    assert_eq!(d["decision"], "nudge");

    // Legacy prose report at target.
    let channel_legacy = "<!-- agent-collab channel owner: A -->\n## Log\n\n\
        ### [MAI] 2026-12-01 10:00 +0000 · NOTE — check\n\
        Verified roster: 5 active, 2 open.\n";
    let fx3 = Fixture::with("roster_legacy", channel_legacy);
    fx3.config(&json!({
        "mai_roster": {
            "enabled": true,
            "channel": fx3.channel.display().to_string(),
            "target": 5,
            "reserve": 1
        },
        "dispatch_gate": {
            "enabled": true,
            "pools": {
                "codex-teams": {
                    "agents": ["Mai"],
                    "enabled": true,
                    "meters": []
                }
            }
        }
    }));
    let mut cfg3 = ServerConfig::eager(fx3.tmp.path.clone());
    cfg3.fixed_now = Some(1_796_119_500.0);
    cfg3.collab_file = Some(fx3.channel.clone());
    let mut server3 = McpServer::new(cfg3);

    let d = doc(&mut server3, "roster_status", json!({}));
    assert_eq!(d["active"], 5);
    assert_eq!(d["open"], 2);
    assert_eq!(d["decision"], "at_target");

    // Channel binding mismatch is refused.
    let other_path = fx3.tmp.path.join("other.md");
    fx3.config(&json!({
        "mai_roster": {
            "enabled": true,
            "channel": other_path.display().to_string()
        }
    }));
    let mismatch = call(&mut server3, "roster_status", json!({}));
    assert_eq!(mismatch["isError"], true);
    assert_eq!(
        mismatch["structuredContent"]["error"],
        "roster belongs to a different channel"
    );
}
