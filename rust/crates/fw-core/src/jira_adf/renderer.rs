//! Atlassian Document Format (ADF) to Markdown renderer.

use super::nodes::{children, is_node, node_type, number_attr};
use super::block;
use serde_json::Value;

/// Indents every line after the first (the caller supplies the first line's lead).
pub(super) fn indent_rest(text: &str, prefix: &str) -> String {
    text.split('\n')
        .enumerate()
        .map(|(i, line)| match (i, line.is_empty()) {
            (0, _) => line.to_string(),
            (_, true) => prefix.trim_end().to_string(),
            _ => format!("{prefix}{line}"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn indent_all(text: &str, prefix: &str) -> String {
    text.split('\n')
        .map(|line| {
            if line.is_empty() {
                prefix.trim_end().to_string()
            } else {
                format!("{prefix}{line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn list(node: &Value, marker: &dyn Fn(usize) -> String, depth: usize) -> String {
    children(node)
        .into_iter()
        .enumerate()
        .map(|(index, item)| {
            let lead = marker(index);
            // Paragraphs keep a blank line between them, or they read back as one; so does a
            // nested ordered list not starting at 1.
            let kids = children(item);
            let mut body = String::new();
            for (at, child) in kids.iter().enumerate() {
                body.push_str(&block(child, depth + 1));
                if let Some(next) = kids.get(at + 1) {
                    let loose = node_type(next) == Some("paragraph")
                        || (node_type(next) == Some("orderedList")
                            && number_attr(next, "order")
                                .filter(|n| *n != 0.0)
                                .unwrap_or(1.0)
                                != 1.0);
                    body.push_str(if loose { "\n\n" } else { "\n" });
                }
            }
            format!("{lead}{}", indent_rest(&body, &" ".repeat(lead.len())))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn table(node: &Value, depth: usize) -> String {
    let rows: Vec<Vec<String>> = children(node)
        .into_iter()
        .map(|row| {
            children(row)
                .into_iter()
                .map(|cell| {
                    blocks(&children(cell), " ", depth + 1)
                        .replace("\\\n", " ")
                        .replace('\n', " ")
                        .replace('|', "\\|")
                })
                .collect()
        })
        .collect();
    // Merged cells leave rows of different lengths; the widest row sets the column count.
    let width = rows.iter().map(Vec::len).max().unwrap_or(0);
    let Some((head, rest)) = rows.split_first() else {
        return String::new();
    };
    if width == 0 {
        return String::new();
    }
    let line = |cells: &[String]| {
        let mut padded = cells.to_vec();
        padded.resize(width, String::new());
        format!("| {} |", padded.join(" | "))
    };
    let mut lines = vec![line(head), line(&vec!["---".to_string(); width])];
    lines.extend(rest.iter().map(|row| line(row)));
    lines.join("\n")
}

pub(super) fn blocks(nodes: &[&Value], separator: &str, depth: usize) -> String {
    nodes
        .iter()
        .map(|n| block(n, depth))
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(separator)
}

/// Markdown for a Jira description or comment body; empty for none (Jira sends `null`).
/// A plain string passes through unchanged.
#[must_use]
pub fn adf_to_markdown(document: &Value) -> String {
    if let Some(text) = document.as_str() {
        return text.to_string();
    }
    if is_node(document) {
        blocks(&children(document), "\n\n", 0)
    } else {
        String::new()
    }
}
