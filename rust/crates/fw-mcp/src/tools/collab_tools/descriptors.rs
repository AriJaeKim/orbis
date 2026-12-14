use super::settings::{HeaderSettings, load_settings};
use super::{
    ANCHOR_HEX, BODY_CHARS, BODY_CHARS_MAX, COMPACT, FETCH_TOOL, FILTER_MAX, HEADERS_TOOL, ID_MAX,
    POST_BODY_MAX, POST_TOOL, QUALIFIER_MAX, READ_BODY_BUDGET, READ_LAST, READ_LAST_MAX, READ_TOOL,
    ROSTER_STATUS_TOOL, STATUS_LAST, STATUS_LAST_MAX, STATUS_TOOL, SUMMARY_MAX,
};
use crate::collab::TYPES;
use crate::tools::{append_only_annotations, read_only_annotations};
use serde_json::{Value, json};
use std::path::Path;

const AGENT_DESCRIPTION: &str = "Roster prefix (self-declared on shared servers). Required unless --agent PREFIX pins and enforces it.";

// ── descriptors + dispatch ───────────────────────────────────────────────────

fn read_descriptor() -> Value {
    json!({
        "name": READ_TOOL,
        "annotations": read_only_annotations(),
        "description": concat!(
            "Read entries. No since: newest `last`. since (next_since of your last read/post):",
            " oldest first from that index, at most `last`, skipping none.",
            " Rows: index, agent, time, type, id, qualifier, summary, body, truncated, heading.",
            " total_entries = collab_post expect_total.",
        ),
        "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
            "since": {"type": "integer", "minimum": 0, "description": "first index (0-based)"},
            "last": {"type": "integer", "minimum": 1, "maximum": READ_LAST_MAX, "default": READ_LAST},
            "agent": {"type": "string", "minLength": 1, "maxLength": FILTER_MAX,
                      "description": "author prefix filter (case-insensitive)"},
            "type": {"type": "string", "enum": TYPES},
            "include_body": {"type": "boolean", "default": true},
            "verbose": {"type": "boolean"},
            "headings": {"type": "boolean",
                         "description": "false: omit heading when canonical"},
            "max_body_chars": {"type": "integer", "minimum": 0, "maximum": BODY_CHARS_MAX,
                               "default": BODY_CHARS,
                               "description": format!("per entry; {READ_BODY_BUDGET} in all")}
        }}
    })
}

fn post_descriptor() -> Value {
    json!({
        "name": POST_TOOL,
        "annotations": append_only_annotations(),
        "description": concat!(
            "Append one entry; expect_total = total_entries of your latest read (re-read if moved).",
            " FINDING: id + P0-P3. RESPONSE: finding id + fixed/declined/needs-user/duplicate.",
            " QUESTION: <prefix>-Q<n>. ANSWER: question id.",
        ),
        "inputSchema": {"type": "object", "additionalProperties": false, "required": ["type", "body"],
            "properties": {
                "agent": {"type": "string", "minLength": 1, "maxLength": FILTER_MAX,
                          "description": AGENT_DESCRIPTION},
                "type": {"type": "string", "enum": TYPES},
                "summary": {"type": "string", "maxLength": SUMMARY_MAX, "description": "one line"},
                "body": {"type": "string", "minLength": 1, "maxLength": POST_BODY_MAX,
                         "description": "markdown; no line may start with ###"},
                "id": {"type": "string", "maxLength": ID_MAX, "description": "e.g. S3, S-Q2, S1-S3"},
                "qualifier": {"type": "string", "maxLength": QUALIFIER_MAX,
                              "description": "FINDING P0-P3, RESPONSE outcome, Board STATUS \"claim 2 lead\""},
                "expect_total": {"type": "integer", "minimum": 0,
                                 "description": "refused if the channel moved past it"},
                "allow_stale": {"type": "boolean", "default": false,
                                "description": "post without expect_total"}
            }
        }
    })
}

fn roster_status_descriptor() -> Value {
    json!({
        "name": ROSTER_STATUS_TOOL,
        "annotations": read_only_annotations(),
        "description": "Fleet Watch internal roster status for this channel: target, active, idle_since, last_nudge, latest wake result.",
        "inputSchema": {"type": "object", "additionalProperties": false, "properties": {}}
    })
}

fn status_descriptor() -> Value {
    json!({
        "name": STATUS_TOOL,
        "annotations": read_only_annotations(),
        "description": "Channel size, counts, recent headings, agent activity, and entries addressed to you since your last post (heuristic). Read-only.",
        "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
            "agent": {"type": "string", "minLength": 1, "maxLength": FILTER_MAX,
                      "description": "Optional; omitted: no addressed part. Roster prefix (self-declared)."},
            "last": {"type": "integer", "minimum": 1, "maximum": STATUS_LAST_MAX, "default": STATUS_LAST},
            "addressed": {"type": "boolean", "default": true},
            "headings": {"type": "boolean", "description": "as collab_read (default: not compact)"},
            "format": {"type": "string", "enum": [COMPACT],
                       "description": "tables for last, agents and addressed_to_me"}
        }}
    })
}

fn headers_descriptor(hs: &HeaderSettings) -> Value {
    let count = json!({"type": "integer", "minimum": 0});
    let with = |base: &Value, description: &str| {
        let mut v = base.clone();
        v["description"] = json!(description);
        v
    };
    json!({
        "name": HEADERS_TOOL,
        "annotations": read_only_annotations(),
        "description": concat!(
            "Entry headers. Default newest (older: until=prev_until).",
            " since/cursor: oldest first (next: cursor or since=next_since).",
            " query: headings, case-insensitive; search_body adds bodies.",
            " Bodies: collab_fetch by index or anchor.",
        ),
        "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
            "since": with(&count, "first absolute index"),
            "until": with(&count, "below this index"),
            "cursor": {"type": "object", "description": "from a previous collab_headers"},
            "limit": {"type": "integer", "minimum": 1, "maximum": hs.limit("page_size_max"),
                      "default": hs.limit("page_size")},
            "agent": {"type": "string", "minLength": 1, "maxLength": hs.limit("field_chars")},
            "type": {"type": "string", "enum": TYPES},
            "query": {"type": "string", "minLength": 1, "maxLength": hs.limit("query_chars")},
            "search_body": {"type": "boolean", "default": false},
            "preview": {"type": "integer", "minimum": 0, "maximum": hs.limit("preview_max"),
                        "default": hs.limit("preview_chars"),
                        "description": format!("body preview chars per row (0–{})", hs.limit("preview_max"))},
            "headings": {"type": "boolean", "default": true},
            "format": {"type": "string", "enum": [COMPACT],
                       "description": "columns + rows; canonical heading null"}
        }}
    })
}

fn fetch_descriptor(hs: &HeaderSettings) -> Value {
    let count = json!({"type": "integer", "minimum": 0});
    let most = hs.limit("fetch_max");
    json!({
        "name": FETCH_TOOL,
        "annotations": read_only_annotations(),
        "description": format!(
            "Bodies by indexes, inclusive start..end, anchor prefixes (>={} hex, from collab_headers) or ids (all matches). At most {most} entries, max_chars in all; missing / ambiguous list misses.",
            hs.limit("anchor_chars")
        ),
        "inputSchema": {"type": "object", "additionalProperties": false, "properties": {
            "indexes": {"type": "array", "items": count, "minItems": 1, "maxItems": most},
            "start": count,
            "end": count,
            "anchors": {"type": "array", "minItems": 1, "maxItems": most,
                        "items": {"type": "string", "minLength": hs.limit("anchor_chars"), "maxLength": ANCHOR_HEX}},
            "ids": {"type": "array", "minItems": 1, "maxItems": most,
                    "items": {"type": "string", "minLength": 1, "maxLength": hs.limit("field_chars")}},
            "max_chars": {"type": "integer", "minimum": 1, "maximum": hs.limit("fetch_chars"),
                          "default": hs.limit("fetch_chars")}
        }}
    })
}

/// The collab descriptors for `tools/list`: `collab_read`, `collab_post`, `collab_status`,
/// `roster_status` always, and the headers-first pair while their switches are on.
pub fn descriptors(skill_dir: &Path) -> Vec<Value> {
    let (hs, _) = load_settings(skill_dir);
    let mut out = vec![
        read_descriptor(),
        post_descriptor(),
        status_descriptor(),
        roster_status_descriptor(),
    ];
    if hs.enabled {
        out.push(headers_descriptor(&hs));
    }
    if hs.fetch_enabled {
        out.push(fetch_descriptor(&hs));
    }
    out
}
