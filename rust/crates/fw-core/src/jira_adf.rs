#![forbid(unsafe_code)]
//! Jira Cloud rich text (Atlassian Document Format, ADF) to and from Markdown.
//!
//! Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//!
//! Reading keeps what Markdown can say and names the rest; writing produces only nodes
//! Jira's schema accepts, since Jira refuses a whole document over one bad node. Both
//! directions bound their recursion at [`MAX_NESTING_DEPTH`], so hostile input cannot
//! overflow the stack.

use serde_json::Value;

/// Deepest nesting either converter follows; anything deeper is dropped (ADF) or kept as text (Markdown).
pub const MAX_NESTING_DEPTH: usize = 32;

pub(super) const MAX_HEADING_LEVEL: usize = 6;
pub(super) const MIN_FENCE_LEN: usize = 3;
pub(super) const MAX_BLOCK_INDENT: usize = 3;
pub(super) const MIN_RULE_MARKS: usize = 3;
pub(super) const MAX_ORDERED_DIGITS: usize = 9;
pub(super) const MAX_LIST_GAP_SPACES: usize = 4;
pub(super) const HARD_BREAK_SPACES: usize = 2;
pub(super) const STRONG_LEN: usize = 2;
pub(super) const STRIKE_LEN: usize = 2;
pub(super) const EM_LEN: usize = 1;
pub(super) const MILLIS_PER_SECOND: i64 = 1000;
pub(super) const ADF_VERSION: u64 = 1;
pub(super) const ATTACHMENT: &str = "_(attachment, open in Jira to view)_";
pub(super) const DEFAULT_MENTION: &str = "@someone";

mod inline;
mod nodes;
mod parser;
mod renderer;

pub use parser::markdown_to_adf;
pub use renderer::adf_to_markdown;

use nodes::{
    attr, children, code_span, escape, escape_line_starts, fence, linked, mark_types, node_type,
    number_attr,
};
use renderer::{blocks, indent_all, list, table};

fn iso_date(node: &Value) -> String {
    let Some(millis) = number_attr(node, "timestamp").filter(|m| m.is_finite()) else {
        return String::new();
    };
    #[allow(
        clippy::cast_possible_truncation,
        reason = "a date does not need the fraction of a millisecond"
    )]
    let millis = millis as i64;
    chrono::DateTime::from_timestamp(millis.div_euclid(MILLIS_PER_SECOND), 0)
        .map(|date| date.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

fn inline(node: &Value, depth: usize) -> String {
    if depth > MAX_NESTING_DEPTH {
        return String::new();
    }
    match node_type(node).unwrap_or_default() {
        "text" => {
            let raw = node.get("text").and_then(Value::as_str).unwrap_or_default();
            let marks = mark_types(node);
            if marks.contains(&"code") {
                return linked(code_span(raw), node);
            }
            // A delimiter beside whitespace does not close, so edge spaces stay outside the marks.
            let core = raw.trim();
            if core.is_empty() {
                return raw.to_string();
            }
            let start = raw.len() - raw.trim_start().len();
            let (before, after) = (&raw[..start], &raw[start + core.len()..]);
            let mut text = escape(core);
            for mark in marks {
                text = match mark {
                    "strong" => format!("**{text}**"),
                    "em" => format!("*{text}*"),
                    "strike" => format!("~~{text}~~"),
                    _ => text,
                };
            }
            format!("{before}{}{after}", linked(text, node))
        }
        "hardBreak" => "\\\n".to_string(),
        "mention" => attr(node, "text").unwrap_or(DEFAULT_MENTION).to_string(),
        "emoji" => attr(node, "text")
            .or_else(|| attr(node, "shortName"))
            .unwrap_or_default()
            .to_string(),
        "inlineCard" => attr(node, "url").unwrap_or_default().to_string(),
        "status" => attr(node, "text").unwrap_or_default().to_string(),
        "date" => iso_date(node),
        "mediaInline" => ATTACHMENT.to_string(),
        _ => inlines(node, depth + 1),
    }
}

fn inlines(node: &Value, depth: usize) -> String {
    children(node)
        .into_iter()
        .map(|c| inline(c, depth))
        .collect()
}

pub(super) fn heading_level(node: &Value) -> usize {
    let level = number_attr(node, "level").unwrap_or(1.0);
    if level >= 1.0 {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the value is at least 1 and capped at the highest heading level first"
        )]
        let level = level.min(MAX_HEADING_LEVEL as f64) as usize;
        level
    } else {
        1
    }
}

pub(super) fn block(node: &Value, depth: usize) -> String {
    if depth > MAX_NESTING_DEPTH {
        return String::new();
    }
    match node_type(node).unwrap_or_default() {
        "paragraph" => escape_line_starts(&inlines(node, depth + 1)),
        "heading" => {
            let text = inlines(node, depth + 1);
            // A trailing `#` would read as the heading's closing sequence.
            let text = if text.ends_with('#') {
                let trimmed = text.trim_end_matches('#');
                format!("{trimmed}\\{}", &text[trimmed.len()..])
            } else {
                text
            };
            format!("{} {text}", "#".repeat(heading_level(node)))
        }
        "bulletList" => list(node, &|_| "- ".to_string(), depth),
        "orderedList" => {
            let start = number_attr(node, "order")
                .filter(|n| *n != 0.0)
                .unwrap_or(1.0);
            #[allow(
                clippy::cast_possible_truncation,
                reason = "list starts are whole numbers, and the cast saturates outside i64"
            )]
            let start = start as i64;
            #[allow(
                clippy::cast_possible_wrap,
                reason = "a list index never exceeds isize::MAX, which fits in i64"
            )]
            list(
                node,
                &|index| format!("{}. ", start.saturating_add(index as i64)),
                depth,
            )
        }
        "taskList" => children(node)
            .into_iter()
            .map(|item| {
                let done = item
                    .get("attrs")
                    .and_then(|a| a.get("state"))
                    .and_then(Value::as_str)
                    == Some("DONE");
                format!(
                    "- [{}] {}",
                    if done { "x" } else { " " },
                    inlines(item, depth + 1)
                )
            })
            .collect::<Vec<_>>()
            .join("\n"),
        "codeBlock" => {
            let code: String = children(node)
                .into_iter()
                .map(|c| c.get("text").and_then(Value::as_str).unwrap_or_default())
                .collect();
            let ticks = fence(&code, MIN_FENCE_LEN);
            format!(
                "{ticks}{}\n{code}\n{ticks}",
                attr(node, "language").unwrap_or_default()
            )
        }
        "blockquote" | "panel" => indent_all(&blocks(&children(node), "\n\n", depth + 1), "> "),
        "rule" => "---".to_string(),
        "expand" | "nestedExpand" => {
            let mut parts = Vec::new();
            if let Some(title) = attr(node, "title") {
                parts.push(format!("**{title}**"));
            }
            parts.push(blocks(&children(node), "\n\n", depth + 1));
            parts.join("\n\n")
        }
        "table" => table(node, depth),
        "mediaSingle" | "mediaGroup" => ATTACHMENT.to_string(),
        "blockCard" | "embedCard" => attr(node, "url").unwrap_or_default().to_string(),
        _ => {
            if node.get("content").is_none() {
                inline(node, depth + 1)
            } else {
                blocks(&children(node), "\n\n", depth + 1)
            }
        }
    }
}

#[cfg(test)]
mod tests;
