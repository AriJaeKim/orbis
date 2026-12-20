//! ATX headings. Direct spans partition the source. Symbol spans include descendants.
use super::{Symbol, clean};
use std::ops::Range;

const MAX_LEVEL: usize = 6;
const MAX_INDENT: usize = 3;
const MIN_FENCE: usize = 3;

pub(super) struct Section<'a> {
    pub level: usize,
    pub title: &'a str,
    pub bytes: Range<usize>,
    pub start: usize,
    pub end: usize,
    subtree_end: usize,
}

impl Section<'_> {
    pub fn symbol(&self, text: &str) -> Option<Symbol> {
        if self.level == 0 || self.title.is_empty() {
            return None;
        }
        Some(Symbol {
            name: clean(self.title),
            signature: clean(text[self.bytes.clone()].lines().next()?),
            kind: "heading",
            start: self.start,
            end: self.subtree_end,
        })
    }
}

#[derive(Default)]
struct Fence(Option<(char, usize)>);

impl Fence {
    fn heading<'a>(&mut self, raw: &'a str) -> Option<(usize, &'a str)> {
        let line = raw.trim_start_matches(' ');
        if raw.len() - line.len() > MAX_INDENT {
            return None;
        }
        let line = line.trim_end_matches(['\r', '\n']);
        let marker = line.chars().next()?;
        if matches!(marker, '~' | '`') {
            let tail = line.trim_start_matches(marker);
            let width = line.len() - tail.len();
            if let Some((open, min)) = self.0 {
                if marker == open && width >= min && tail.trim().is_empty() {
                    self.0 = None;
                }
            } else if width >= MIN_FENCE && (marker != '`' || !tail.contains('`')) {
                self.0 = Some((marker, width));
            }
            return None;
        }
        if self.0.is_some() || marker != '#' {
            return None;
        }
        let tail = line.trim_start_matches('#');
        let level = line.len() - tail.len();
        if level > MAX_LEVEL || !(tail.is_empty() || tail.starts_with([' ', '\t'])) {
            return None;
        }
        let title = tail.trim_end();
        let stripped = title.trim_end_matches('#');
        let title = if stripped.ends_with([' ', '\t']) {
            stripped
        } else {
            title
        };
        Some((level, title.trim()))
    }
}

pub(super) fn sections(text: &str, limit: usize) -> rusqlite::Result<Vec<Section<'_>>> {
    let mut out: Vec<Section<'_>> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    let mut fence = Fence::default();
    let mut offset = 0;
    let mut lines = 0;
    for line in text.split_inclusive('\n') {
        let heading = fence.heading(line);
        if heading.is_some() || out.is_empty() {
            let (level, title) = heading.unwrap_or_default();
            if out.len() >= limit {
                return Err(rusqlite::Error::InvalidQuery);
            }
            if let Some(prev) = out.last_mut() {
                prev.bytes.end = offset;
                prev.end = lines;
            }
            while let Some(&id) = stack.last() {
                if out[id].level < level {
                    break;
                }
                out[id].subtree_end = lines;
                stack.pop();
            }
            stack.push(out.len());
            out.push(Section {
                level,
                title,
                bytes: offset..text.len(),
                start: lines + 1,
                end: lines,
                subtree_end: lines,
            });
        }
        offset += line.len();
        lines += 1;
    }
    if let Some(last) = out.last_mut() {
        last.end = lines;
    }
    for id in stack {
        out[id].subtree_end = lines;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_spans_skip_fences_and_preserve_parent_symbol_ranges() {
        let text = concat!(
            "préface\r\n# Title ##\r\n## First step\n### Part\n",
            "~~~~md\n# example\n~~~\n# still code\n~~~~ trailing\n~~~~\n",
            "#### deeper\n##### C#\n###### 六\n    # indented\n####### no\n",
            "````\n```\n# hidden\n````\n## First step",
        );
        let parsed = sections(text, text.len()).unwrap();
        assert_eq!(
            parsed
                .iter()
                .map(|s| &text[s.bytes.clone()])
                .collect::<String>(),
            text
        );
        let symbols: Vec<_> = parsed.iter().filter_map(|s| s.symbol(text)).collect();
        assert_eq!(
            symbols.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            [
                "Title",
                "First step",
                "Part",
                "deeper",
                "C#",
                "六",
                "First step"
            ]
        );
        assert_eq!(symbols[0].end, text.lines().count());
        assert_eq!(symbols[1].end, text.lines().count() - 1);
        assert!(sections(text, symbols.len()).is_err());
        assert!(sections("", MAX_LEVEL).unwrap().is_empty());
    }
}
