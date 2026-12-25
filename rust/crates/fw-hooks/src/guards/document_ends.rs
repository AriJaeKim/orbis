//! The lines that end a here-document in only some shells. Text only.
//!
//! Bash ends a document in `$(...)` at the line `EOF)`, and dash goes on to the line `EOF`. Git Bash
//! ignores a carriage return that only the last line has, and Linux does not.
#![forbid(unsafe_code)]

use super::heredoc;
use std::collections::HashMap;

/// Makes a line different from every delimiter.
const BREAK: char = '\u{fffd}';

#[derive(Default)]
struct Document {
    /// The start of the first line, whether tabs can stand before the delimiter, and whether the
    /// line of the operator ends with a carriage return.
    start: usize,
    tabs: bool,
    carriage: bool,
    /// The parentheses directly after the delimiter, which end nothing in dash.
    closed: Vec<usize>,
}

/// The text with other ends of its here-documents.
pub(super) fn readings(text: &str) -> Vec<String> {
    let mut documents: HashMap<String, Document> = HashMap::new();
    let mut lines = 0;
    for (at, _) in text.match_indices("<<") {
        let Some(op) = heredoc::parse_heredoc_operator(text, at) else {
            continue;
        };
        if lines <= at {
            lines = text[at..].find('\n').map_or(text.len(), |n| at + n + 1);
        }
        let carriage = text[..lines].ends_with("\r\n");
        let document = documents.entry(op.delimiter).or_insert(Document {
            start: lines,
            carriage,
            ..Document::default()
        });
        document.tabs |= op.strip_tabs;
    }
    let longest = documents.keys().map(String::len).max();
    let Some(longest) = longest else {
        return Vec::new();
    };
    // Where to break a line for dash, and the ends of the lines on which platforms disagree.
    let (mut dash, mut platform) = (Vec::new(), Vec::new());
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let start = at;
        at += line.len();
        let line = line.strip_suffix('\n').unwrap_or(line);
        let (line, carriage) = match line.strip_suffix('\r') {
            Some(line) => (line, true),
            None => (line, false),
        };
        let tabs = line.len() - line.trim_start_matches('\t').len();
        for skipped in [0, tabs].into_iter().take(1 + usize::from(tabs > 0)) {
            let word = &line[skipped..];
            let known =
                |document: &Document| start >= document.start && (skipped == 0 || document.tabs);
            if let Some(document) = documents.get_mut(word).filter(|x| known(x)) {
                dash.append(&mut document.closed);
                if carriage != document.carriage {
                    platform.push((start + skipped + word.len(), carriage));
                }
            }
            for (end, _) in word
                .match_indices(')')
                .take_while(|(end, _)| *end <= longest)
            {
                if let Some(document) = documents.get_mut(&word[..end]).filter(|x| known(x)) {
                    document.closed.push(start + skipped + end);
                }
            }
        }
    }
    let mut found = Vec::new();
    if !dash.is_empty() {
        dash.sort_unstable();
        dash.dedup();
        found.push(insert(text, dash.iter().map(|&at| (at, 0, BREAK))));
    }
    if !platform.is_empty() {
        platform.dedup();
        found.push(insert(text, platform.iter().map(|&(at, _)| (at, 0, BREAK))));
        let ends = platform.iter().map(|&(at, carriage)| {
            // Remove the carriage return, or add the one that the other lines have.
            (
                at,
                usize::from(carriage),
                if carriage { '\0' } else { '\r' },
            )
        });
        found.push(insert(text, ends));
    }
    found
}

/// The text with a character in the place of some bytes at each offset. `\0` stands for none.
fn insert(text: &str, places: impl Iterator<Item = (usize, usize, char)>) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut from = 0;
    for (at, removed, with) in places {
        out.push_str(&text[from..at]);
        out.extend(Some(with).filter(|&c| c != '\0'));
        from = at + removed;
    }
    out.push_str(&text[from..]);
    out
}
