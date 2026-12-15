//! Bounded, local Markdown sections. The caller supplies the trusted project root.
#![forbid(unsafe_code)]

use crate::storage;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs, path::Path, time::SystemTime};

pub const MAX_TREE_BYTES: usize = 256 * 1024;
pub const MAX_TREE_NODES: usize = 4_096;
pub const MAX_TREE_DEPTH: usize = 12;
pub const MAX_TITLE_BYTES: usize = 256;
pub const MAX_OUTLINE_RESPONSE_BYTES: usize = 6_144;
pub const MAX_TREE_HITS: usize = 8;
const MAX_ATX_LEVEL: usize = 6;
const MIN_FENCE: usize = 3;
const CODE_INDENT: usize = 4;

#[derive(Debug, PartialEq, Eq)]
pub enum TreeError {
    InvalidPath,
    Unreadable,
    Stale,
    TooLarge,
    TooManyNodes,
    TooDeep,
    TitleTooLong,
}

/// IDs are zero-based vector offsets. Ranges are inclusive and include descendants.
#[derive(Debug)]
pub struct Node {
    pub id: usize,
    pub parent_id: Option<usize>,
    pub title: String,
    pub level: usize,
    pub start_line: usize,
    pub end_line: usize,
}

#[derive(Debug)]
pub struct TreeIndex {
    path: String,
    digest: [u8; 32],
    modified: SystemTime,
    nodes: Vec<Node>,
}

fn snapshot(path: &Path) -> Result<(String, SystemTime), TreeError> {
    let metadata = || fs::metadata(path).map_err(|_| TreeError::Unreadable);
    storage::verify_file_no_reparse(path).map_err(|_| TreeError::Unreadable)?;
    let before = metadata()?;
    if before.len() > MAX_TREE_BYTES as u64 {
        return Err(TreeError::TooLarge);
    }
    let modified = before.modified().map_err(|_| TreeError::Unreadable)?;
    let bytes = storage::read(path, MAX_TREE_BYTES).map_err(|_| TreeError::Unreadable)?;
    if metadata()?.modified().map_err(|_| TreeError::Unreadable)? != modified {
        return Err(TreeError::Stale);
    }
    Ok((
        String::from_utf8(bytes).map_err(|_| TreeError::Unreadable)?,
        modified,
    ))
}

impl TreeIndex {
    pub fn build(root: &Path, relative: &str) -> Result<Self, TreeError> {
        // Only accept portable logical components, including on non-Windows hosts.
        if relative.contains([':', '\\'])
            || relative.chars().any(char::is_control)
            || relative
                .split('/')
                .any(|part| matches!(part, "" | "." | "..") || part.ends_with(['.', ' ']))
        {
            return Err(TreeError::InvalidPath);
        }
        let (text, modified) = snapshot(&root.join(relative))?;
        Ok(Self {
            path: relative.to_owned(),
            digest: Sha256::digest(text.as_bytes()).into(),
            modified,
            nodes: parse(&text)?,
        })
    }

    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    /// Rank exact titles first, then distinct matching title words in document order.
    /// A partial section always ends at a complete line and cites only those lines.
    pub fn query(&self, root: &Path, query: &str) -> Result<String, TreeError> {
        let (text, modified) = snapshot(&root.join(&self.path))?;
        if modified != self.modified
            || <[u8; 32]>::from(Sha256::digest(text.as_bytes())) != self.digest
        {
            return Err(TreeError::Stale);
        }
        Ok(Self::rank_sections(&self.path, &text, &self.nodes, query))
    }

    /// Query an immutable indexed snapshot. No request-derived file is opened.
    pub(crate) fn query_indexed(path: &str, text: &str, query: &str) -> Result<String, TreeError> {
        if text.len() > MAX_TREE_BYTES {
            return Err(TreeError::TooLarge);
        }
        Ok(Self::rank_sections(path, text, &parse(text)?, query))
    }

    fn rank_sections(path: &str, text: &str, nodes: &[Node], query: &str) -> String {
        let query = query.trim().to_lowercase();
        if query.is_empty() {
            return String::new();
        }
        let words = |c: char| !c.is_alphanumeric();
        let terms: BTreeSet<_> = query.split(words).filter(|word| !word.is_empty()).collect();
        let mut ranked = Vec::new();
        for node in nodes {
            let title = node.title.to_lowercase();
            let matches: BTreeSet<_> = title
                .split(words)
                .filter(|word| terms.contains(word))
                .collect();
            if !matches.is_empty() || query == title {
                ranked.push((title == query, matches.len(), node));
            }
        }
        ranked.sort_by_key(|&(exact, count, node)| (!exact, std::cmp::Reverse(count), node.id));
        let lines: Vec<_> = text.split_inclusive('\n').collect();
        let mut output = String::new();
        for (_, _, node) in ranked.into_iter().take(MAX_TREE_HITS) {
            let start = node.start_line;
            let mut end = start - 1;
            let mut bytes = 0;
            let separator = if output.is_empty() { "" } else { "\n" };
            let prefix = format!("{separator}{path}:{start}-");
            for line in &lines[start - 1..node.end_line] {
                if output.len()
                    + prefix.len()
                    + (end + 1).ilog10() as usize
                    + 2
                    + bytes
                    + line.len()
                    > MAX_OUTLINE_RESPONSE_BYTES
                {
                    break;
                }
                bytes += line.len();
                end += 1;
            }
            if end >= start {
                output.push_str(&format!("{prefix}{end}\n"));
                output.extend(lines[start - 1..end].iter().copied());
            }
        }
        output
    }
}

fn atx(line: &str) -> Option<(usize, &str)> {
    let level = line.bytes().take_while(|&b| b == b'#').count();
    let rest = &line[level..];
    if !(1..=MAX_ATX_LEVEL).contains(&level) || !(rest.is_empty() || rest.starts_with([' ', '\t']))
    {
        return None;
    }
    let stripped = rest.trim_end_matches('#');
    Some((
        level,
        if stripped.ends_with([' ', '\t']) {
            stripped.trim()
        } else {
            rest.trim()
        },
    ))
}

fn push_heading(
    nodes: &mut Vec<Node>,
    stack: &mut Vec<usize>,
    level: usize,
    title: &str,
    start: usize,
) -> Result<(), TreeError> {
    if nodes.len() >= MAX_TREE_NODES {
        return Err(TreeError::TooManyNodes);
    }
    if title.len() > MAX_TITLE_BYTES {
        return Err(TreeError::TitleTooLong);
    }
    while let Some(&id) = stack.last() {
        if nodes[id].level < level {
            break;
        }
        nodes[id].end_line = start - 1;
        stack.pop();
    }
    if stack.len() >= MAX_TREE_DEPTH {
        return Err(TreeError::TooDeep);
    }
    let id = nodes.len();
    nodes.push(Node {
        id,
        parent_id: stack.last().copied(),
        title: title.to_owned(),
        level,
        start_line: start,
        end_line: start,
    });
    stack.push(id);
    Ok(())
}

fn parse(text: &str) -> Result<Vec<Node>, TreeError> {
    let mut nodes = Vec::new();
    let mut stack = Vec::new();
    let mut previous = None;
    let mut fence = None;
    let mut yaml = false;
    let mut last = 0;
    for (i, raw) in text
        .strip_prefix('\u{feff}')
        .unwrap_or(text)
        .lines()
        .enumerate()
    {
        last = i + 1;
        let line = raw.trim_end();
        if i == 0 && line == "---" {
            yaml = true;
            continue;
        }
        if yaml {
            if matches!(line, "---" | "...") {
                yaml = false;
            }
            continue;
        }
        if line.len() - line.trim_start_matches(' ').len() >= CODE_INDENT
            || line.trim_start_matches(' ').starts_with('\t')
        {
            previous = None;
            continue;
        }
        let line = line.trim_start_matches(' ');
        if let Some((marker, width)) = fence {
            if line.len() >= width && line.bytes().all(|b| b == marker) {
                fence = None;
            }
            continue;
        }
        if let Some(&marker @ (b'`' | b'~')) = line.as_bytes().first() {
            let width = line.bytes().take_while(|&b| b == marker).count();
            if width >= MIN_FENCE && (marker != b'`' || !line[width..].contains('`')) {
                fence = Some((marker, width));
                previous = None;
                continue;
            }
        }
        if let Some((level, title)) = atx(line) {
            push_heading(&mut nodes, &mut stack, level, title, last)?;
            previous = None;
        } else if !line.is_empty()
            && (line.bytes().all(|b| b == b'=') || line.bytes().all(|b| b == b'-'))
        {
            if let Some(title) = previous.take() {
                let level = if line.starts_with('=') { 1 } else { 2 };
                push_heading(&mut nodes, &mut stack, level, title, i)?;
            }
        } else {
            previous = (!line.is_empty()).then_some(line);
        }
    }
    for id in stack {
        nodes[id].end_line = last;
    }
    Ok(nodes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::temp_root;

    #[test]
    fn headings_ranges_and_exact_crlf_citations() {
        let root = temp_root("outline");
        let text = "Guide\r\n=====\r\n## Café ###\r\nbody\r\nDetails\r\n---\r\n### C#\r\n# End";
        fs::write(root.join("guide.md"), text).unwrap();
        let tree = TreeIndex::build(&root, "guide.md").unwrap();
        let rows: Vec<_> = tree
            .nodes()
            .iter()
            .map(|n| {
                (
                    n.id,
                    n.parent_id,
                    n.title.as_str(),
                    n.level,
                    n.start_line,
                    n.end_line,
                )
            })
            .collect();
        assert_eq!(
            rows,
            vec![
                (0, None, "Guide", 1, 1, 7),
                (1, Some(0), "Café", 2, 3, 4),
                (2, Some(0), "Details", 2, 5, 7),
                (3, Some(2), "C#", 3, 7, 7),
                (4, None, "End", 1, 8, 8)
            ]
        );
        assert_eq!(
            tree.query(&root, "CAFÉ").unwrap(),
            "guide.md:3-4\n## Café ###\r\nbody\r\n"
        );
        assert_eq!(tree.query(&root, "body").unwrap(), "");
    }

    #[test]
    fn ignores_front_matter_fences_and_false_headings() {
        let text = "\u{feff}---\n# hidden\n---\n  ````rust\n# code\n```\n# still code\n````\n~~~\nTitle\n===\n# hidden\n~~~\n####### no\n#no\n    # code\n###### Real";
        let nodes = parse(text).unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].title, "Real");
        assert_eq!(nodes[0].level, MAX_ATX_LEVEL);
    }

    #[test]
    fn rejects_overflow_instead_of_returning_incomplete_ranges() {
        let full = "# a\n".repeat(MAX_TREE_NODES);
        assert_eq!(parse(&full).unwrap().len(), MAX_TREE_NODES);
        assert_eq!(parse(&(full + "# b")).unwrap_err(), TreeError::TooManyNodes);
        let title = "é".repeat(MAX_TITLE_BYTES / 2);
        assert!(parse(&format!("# {title}")).is_ok());
        assert_eq!(
            parse(&format!("{title}x\n===")).unwrap_err(),
            TreeError::TitleTooLong
        );
        // Markdown levels stop at six. Exercise the deeper defensive bound directly.
        let (mut nodes, mut stack) = (vec![], vec![]);
        for level in 1..=MAX_TREE_DEPTH {
            push_heading(&mut nodes, &mut stack, level, "a", level).unwrap();
        }
        assert_eq!(
            push_heading(
                &mut nodes,
                &mut stack,
                MAX_TREE_DEPTH + 1,
                "b",
                MAX_TREE_DEPTH + 1
            ),
            Err(TreeError::TooDeep)
        );
    }

    #[test]
    fn validates_paths_and_file_size() {
        let root = temp_root("outline-limit");
        for path in ["/file", "C:/file", "a/../file", "a\\file", "a\nfile"] {
            assert_eq!(
                TreeIndex::build(&root, path).unwrap_err(),
                TreeError::InvalidPath
            );
        }
        fs::write(root.join("a"), vec![b'a'; MAX_TREE_BYTES + 1]).unwrap();
        assert_eq!(
            TreeIndex::build(&root, "a").unwrap_err(),
            TreeError::TooLarge
        );
    }

    #[test]
    fn verifies_digest_and_mtime_before_citing() {
        let root = temp_root("outline-stale");
        let path = root.join("a");
        fs::write(&path, "# old").unwrap();
        let tree = TreeIndex::build(&root, "a").unwrap();
        fs::write(&path, "# new").unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(tree.modified)
            .unwrap();
        assert_eq!(tree.query(&root, "old"), Err(TreeError::Stale));
        fs::write(&path, "# old").unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(SystemTime::UNIX_EPOCH)
            .unwrap();
        assert_eq!(tree.query(&root, "old"), Err(TreeError::Stale));
        assert_eq!(
            tree.query(&temp_root("outline-missing"), "old"),
            Err(TreeError::Unreadable)
        );
    }

    #[test]
    fn exact_match_precedes_ties_and_limits_hits() {
        let root = temp_root("outline-rank");
        let text = "# Guide notes\n".repeat(MAX_TREE_HITS) + "# Guide";
        fs::write(root.join("a"), text).unwrap();
        let result = TreeIndex::build(&root, "a")
            .unwrap()
            .query(&root, "guide")
            .unwrap();
        assert!(result.starts_with("a:9-9\n# Guide\na:1-1\n"));
        assert_eq!(result.matches("a:").count(), MAX_TREE_HITS);
    }

    #[test]
    fn response_cap_includes_citation_and_preserves_whole_utf8_lines() {
        let root = temp_root("outline-cap");
        let text = String::from("# Guide\n") + &"é\n".repeat(MAX_OUTLINE_RESPONSE_BYTES);
        fs::write(root.join("a"), &text).unwrap();
        let output = TreeIndex::build(&root, "a")
            .unwrap()
            .query(&root, "guide")
            .unwrap();
        assert!(output.len() <= MAX_OUTLINE_RESPONSE_BYTES);
        assert!(output.len() + "é\n".len() > MAX_OUTLINE_RESPONSE_BYTES);
        let (header, body) = output.split_once('\n').unwrap();
        assert_eq!(header, format!("a:1-{}", body.lines().count()));
        assert!(text.starts_with(body) && body.ends_with('\n'));
    }
}
