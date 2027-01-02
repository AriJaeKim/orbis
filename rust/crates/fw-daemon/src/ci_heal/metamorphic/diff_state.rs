//! Hunk-aware unified diff path/line scanning and post-repair repository state hashing.
#![forbid(unsafe_code)]

use super::{TrackedRepoTree, repair};
use aws_lc_rs::digest::{Context as DigestContext, SHA1_FOR_LEGACY_USE_ONLY};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

#[derive(Clone, Copy)]
enum HeaderSide {
    Old,
    New,
    Raw,
}

pub(super) fn git_blob_oid_sha1(bytes: &[u8]) -> String {
    let mut ctx = DigestContext::new(&SHA1_FOR_LEGACY_USE_ONLY);
    ctx.update(format!("blob {}\0", bytes.len()).as_bytes());
    ctx.update(bytes);
    hex::encode(ctx.finish().as_ref())
}

fn normalize_diff_header_path(raw: &str, side: HeaderSide) -> Option<String> {
    let without_ts = raw.split('\t').next().unwrap_or(raw).trim_start();
    let unquoted = repair::unquote_git_path(without_ts);
    let mut s = unquoted.as_str();
    if s.is_empty() || s == "/dev/null" {
        return None;
    }
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    s = match side {
        HeaderSide::Old => s.strip_prefix("a/").unwrap_or(s),
        HeaderSide::New => s.strip_prefix("b/").unwrap_or(s),
        HeaderSide::Raw => s,
    };
    while let Some(rest) = s.strip_prefix("./") {
        s = rest;
    }
    (!s.is_empty() && s != "/dev/null").then(|| s.to_owned())
}

pub(super) fn count_diff_body_lines(unified_diff: &str) -> usize {
    let mut count = 0usize;
    let mut in_hunk = false;
    let mut hunk_rem: Option<(usize, usize)> = None;
    for line in unified_diff.lines() {
        if repair::parse_diff_git_paths(line).is_some() {
            in_hunk = false;
            hunk_rem = None;
            continue;
        }
        if line.starts_with("@@ ") {
            hunk_rem = repair::parse_hunk_counts(line);
            in_hunk = hunk_rem != Some((0, 0));
            continue;
        }
        if in_hunk {
            if line.starts_with('+') {
                count += 1;
                if let Some((_, n)) = hunk_rem.as_mut() {
                    *n = n.saturating_sub(1);
                }
            } else if line.starts_with('-') {
                count += 1;
                if let Some((o, _)) = hunk_rem.as_mut() {
                    *o = o.saturating_sub(1);
                }
            } else if (line.is_empty() || line.starts_with(' '))
                && let Some((o, n)) = hunk_rem.as_mut()
            {
                *o = o.saturating_sub(1);
                *n = n.saturating_sub(1);
            }
            if hunk_rem == Some((0, 0)) {
                in_hunk = false;
                hunk_rem = None;
            }
        } else if (line.starts_with('+') && !line.starts_with("+++ "))
            || (line.starts_with('-') && !line.starts_with("--- "))
        {
            count += 1;
        }
    }
    count
}

pub(super) fn extract_declared_diff_paths(unified_diff: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut push = |raw: &str, side: HeaderSide| {
        if let Some(p) = normalize_diff_header_path(raw, side)
            && seen.insert(p.clone())
        {
            out.push(p);
        }
    };
    let mut in_hunk = false;
    let mut hunk_rem: Option<(usize, usize)> = None;
    let mut section_has_header = false;
    for line in unified_diff.lines() {
        if let Some((a_raw, b_raw)) = repair::parse_diff_git_paths(line) {
            push(&a_raw, HeaderSide::Old);
            push(&b_raw, HeaderSide::New);
            in_hunk = false;
            hunk_rem = None;
            section_has_header = true;
            continue;
        }
        if !in_hunk {
            if let Some(old_raw) = line.strip_prefix("--- ") {
                push(old_raw, HeaderSide::Old);
                section_has_header = true;
                continue;
            }
            if let Some(new_raw) = line.strip_prefix("+++ ") {
                push(new_raw, HeaderSide::New);
                section_has_header = true;
                continue;
            }
            if let Some(raw) = line
                .strip_prefix("rename from ")
                .or_else(|| line.strip_prefix("rename to "))
                .or_else(|| line.strip_prefix("copy from "))
                .or_else(|| line.strip_prefix("copy to "))
            {
                push(raw, HeaderSide::Raw);
                section_has_header = true;
                continue;
            }
            if !section_has_header
                && let Some(bin) = line
                    .strip_prefix("Binary files ")
                    .and_then(|s| s.strip_suffix(" differ"))
                && let Some((left, right)) = bin.split_once(" and ")
            {
                push(left, HeaderSide::Old);
                push(right, HeaderSide::New);
                continue;
            }
        }
        if line.starts_with("@@ ") {
            hunk_rem = repair::parse_hunk_counts(line);
            in_hunk = hunk_rem != Some((0, 0));
            section_has_header = false;
            continue;
        }
        if in_hunk {
            if line.starts_with('+') {
                if let Some((_, n)) = hunk_rem.as_mut() {
                    *n = n.saturating_sub(1);
                }
            } else if line.starts_with('-') {
                if let Some((o, _)) = hunk_rem.as_mut() {
                    *o = o.saturating_sub(1);
                }
            } else if (line.is_empty() || line.starts_with(' '))
                && let Some((o, n)) = hunk_rem.as_mut()
            {
                *o = o.saturating_sub(1);
                *n = n.saturating_sub(1);
            }
            if hunk_rem == Some((0, 0)) {
                in_hunk = false;
                hunk_rem = None;
            }
        }
    }
    out
}

/// Compute the deterministic post-repair state digest for `unified_diff`.
///
/// Projects the resulting repository tree `(path, mode, blob_oid)` when `tracked_tree`
/// carries repository blob digests and base file contents; otherwise falls back to a
/// canonical sorted `(path, status, post-hunk content)` digest without `index`/line-offset noise.
pub fn post_repair_state_hash(
    unified_diff: &str,
    tracked_tree: Option<&TrackedRepoTree>,
) -> String {
    let parsed = parse_unified_diff(unified_diff);
    if let Some(tree) = tracked_tree
        && let Some(tree_digest) = try_tree_post_state_hash(&parsed, tree)
    {
        return tree_digest;
    }
    canonical_diff_post_state_hash(&parsed, unified_diff)
}

/// Deterministic SHA-256 hex digest of normalized post-repair diff state.
pub fn state_hash_from_diff(unified_diff: &str) -> String {
    post_repair_state_hash(unified_diff, None)
}

#[derive(Clone, Debug)]
enum HunkOp {
    Context(String, bool),
    Remove(String, bool),
    Add(String, bool),
}

#[derive(Clone, Debug, Default)]
struct ParsedHunk {
    old_start: usize,
    old_count: usize,
    has_header: bool,
    ops: Vec<HunkOp>,
    no_newline_after_post: bool,
}

#[derive(Clone, Debug, Default)]
struct ParsedFileDiff {
    old_path: Option<String>,
    new_path: Option<String>,
    added: bool,
    deleted: bool,
    is_copy: bool,
    is_binary: bool,
    new_mode: Option<String>,
    index_new_oid: Option<String>,
    hunks: Vec<ParsedHunk>,
}

fn ensure_file(files: &mut Vec<ParsedFileDiff>) -> &mut ParsedFileDiff {
    if files.is_empty() {
        files.push(ParsedFileDiff::default());
    }
    files.last_mut().expect("file diff present")
}

fn split_diff_lines_preserving_cr(unified_diff: &str) -> impl Iterator<Item = (&str, bool)> {
    let text = unified_diff.strip_suffix('\n').unwrap_or(unified_diff);
    let empty = unified_diff.is_empty();
    let mut iter = text.split('\n');
    std::iter::from_fn(move || {
        if empty {
            return None;
        }
        let raw = iter.next()?;
        if let Some(stripped) = raw.strip_suffix('\r') {
            Some((stripped, true))
        } else {
            Some((raw, false))
        }
    })
}

fn parse_unified_diff(unified_diff: &str) -> Vec<ParsedFileDiff> {
    let mut files: Vec<ParsedFileDiff> = Vec::new();
    let mut in_hunk = false;
    let mut hunk_rem: Option<(usize, usize)> = None;
    let mut last_op_was_post = false;
    let mut awaiting_eof_marker = false;

    for (line, had_cr) in split_diff_lines_preserving_cr(unified_diff) {
        if awaiting_eof_marker {
            if line.starts_with("\\ No newline at end of file") {
                if let Some(hunk) = files.last_mut().and_then(|f| f.hunks.last_mut()) {
                    if last_op_was_post {
                        hunk.no_newline_after_post = true;
                    } else if let Some(HunkOp::Remove(_, prev_cr)) = hunk.ops.last_mut() {
                        *prev_cr = false;
                    }
                }
                awaiting_eof_marker = false;
                continue;
            }
            awaiting_eof_marker = false;
        }
        if let Some((a_raw, b_raw)) = repair::parse_diff_git_paths(line) {
            files.push(ParsedFileDiff {
                old_path: normalize_diff_header_path(&a_raw, HeaderSide::Old),
                new_path: normalize_diff_header_path(&b_raw, HeaderSide::New),
                ..ParsedFileDiff::default()
            });
            in_hunk = false;
            hunk_rem = None;
            continue;
        }
        if !in_hunk && parse_header_line(line, &mut files) {
            continue;
        }
        if line.starts_with("@@ ") {
            let ranges = repair::parse_hunk_ranges(line);
            hunk_rem = ranges.map(|(_, o, _, n)| (o, n));
            in_hunk = hunk_rem != Some((0, 0));
            let (old_start, old_count) = ranges.map_or((0, 0), |(os, oc, _, _)| (os, oc));
            ensure_file(&mut files).hunks.push(ParsedHunk {
                old_start,
                old_count,
                has_header: ranges.is_some(),
                ..ParsedHunk::default()
            });
            last_op_was_post = false;
            continue;
        }
        if in_hunk {
            let hunk = ensure_file(&mut files)
                .hunks
                .last_mut()
                .expect("hunk present");
            if let Some(added) = line.strip_prefix('+') {
                hunk.ops.push(HunkOp::Add(added.to_owned(), had_cr));
                last_op_was_post = true;
                if let Some((_, n)) = hunk_rem.as_mut() {
                    *n = n.saturating_sub(1);
                }
            } else if let Some(removed) = line.strip_prefix('-') {
                hunk.ops.push(HunkOp::Remove(removed.to_owned(), had_cr));
                last_op_was_post = false;
                if let Some((o, _)) = hunk_rem.as_mut() {
                    *o = o.saturating_sub(1);
                }
            } else if line.starts_with("\\ No newline at end of file") {
                if last_op_was_post {
                    hunk.no_newline_after_post = true;
                } else if let Some(HunkOp::Remove(_, prev_cr)) = hunk.ops.last_mut() {
                    *prev_cr = false;
                }
            } else if line.is_empty() || line.starts_with(' ') {
                let ctx = line.strip_prefix(' ').unwrap_or("");
                hunk.ops.push(HunkOp::Context(ctx.to_owned(), had_cr));
                last_op_was_post = true;
                if let Some((o, n)) = hunk_rem.as_mut() {
                    *o = o.saturating_sub(1);
                    *n = n.saturating_sub(1);
                }
            }
            if hunk_rem == Some((0, 0)) {
                in_hunk = false;
                hunk_rem = None;
                awaiting_eof_marker = true;
            }
        } else if (line.starts_with('+') && !line.starts_with("+++ "))
            || (line.starts_with('-') && !line.starts_with("--- "))
        {
            let cur = ensure_file(&mut files);
            if cur.hunks.is_empty() {
                cur.hunks.push(ParsedHunk::default());
            }
            let hunk = cur.hunks.last_mut().expect("implicit hunk");
            if let Some(added) = line.strip_prefix('+') {
                hunk.ops.push(HunkOp::Add(added.to_owned(), had_cr));
            } else if let Some(removed) = line.strip_prefix('-') {
                hunk.ops.push(HunkOp::Remove(removed.to_owned(), had_cr));
            }
        }
    }
    files
}

fn parse_header_line(line: &str, files: &mut Vec<ParsedFileDiff>) -> bool {
    if let Some(old_raw) = line.strip_prefix("--- ") {
        let old_p = normalize_diff_header_path(old_raw, HeaderSide::Old);
        if files.last().is_none_or(|f| !f.hunks.is_empty()) {
            files.push(ParsedFileDiff::default());
        }
        let cur = ensure_file(files);
        if old_p.is_none() {
            cur.added = true;
        } else {
            cur.old_path = old_p;
        }
        return true;
    }
    if let Some(new_raw) = line.strip_prefix("+++ ") {
        let cur = ensure_file(files);
        let new_p = normalize_diff_header_path(new_raw, HeaderSide::New);
        if new_p.is_none() {
            cur.deleted = true;
            cur.new_path = None;
        } else {
            cur.new_path = new_p;
        }
        return true;
    }
    if let Some(mode) = line.strip_prefix("new file mode ") {
        let cur = ensure_file(files);
        cur.added = true;
        cur.new_mode = Some(mode.trim().to_owned());
        return true;
    }
    if let Some(mode) = line.strip_prefix("new mode ") {
        ensure_file(files).new_mode = Some(mode.trim().to_owned());
        return true;
    }
    if line.starts_with("deleted file mode ") {
        ensure_file(files).deleted = true;
        return true;
    }
    if let Some(from) = line.strip_prefix("rename from ") {
        ensure_file(files).old_path = normalize_diff_header_path(from, HeaderSide::Raw);
        return true;
    }
    if let Some(to) = line.strip_prefix("rename to ") {
        ensure_file(files).new_path = normalize_diff_header_path(to, HeaderSide::Raw);
        return true;
    }
    if let Some(from) = line.strip_prefix("copy from ") {
        let cur = ensure_file(files);
        cur.is_copy = true;
        cur.old_path = normalize_diff_header_path(from, HeaderSide::Raw);
        return true;
    }
    if let Some(to) = line.strip_prefix("copy to ") {
        let cur = ensure_file(files);
        cur.is_copy = true;
        cur.new_path = normalize_diff_header_path(to, HeaderSide::Raw);
        return true;
    }
    if let Some(rest) = line.strip_prefix("index ") {
        let pair = rest.split_whitespace().next().unwrap_or("");
        if let Some((_, new_oid)) = pair.split_once("..") {
            let cur = ensure_file(files);
            let full_hex = (new_oid.len() == 40 || new_oid.len() == 64)
                && new_oid.bytes().all(|b| b.is_ascii_hexdigit())
                && !new_oid.bytes().all(|b| b == b'0');
            if full_hex {
                cur.index_new_oid = Some(new_oid.to_ascii_lowercase());
            }
            if let Some(mode) = rest.split_whitespace().nth(1)
                && cur.new_mode.is_none()
            {
                cur.new_mode = Some(mode.to_owned());
            }
        }
        return true;
    }
    if line == "GIT binary patch"
        || (line.starts_with("Binary files ") && line.ends_with(" differ"))
    {
        ensure_file(files).is_binary = true;
        return true;
    }
    false
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineEnding {
    None,
    Lf,
    Crlf,
}

fn split_base_lines_exact(base_bytes: &[u8]) -> Option<Vec<(&str, LineEnding)>> {
    let text = std::str::from_utf8(base_bytes).ok()?;
    if text.is_empty() {
        return Some(Vec::new());
    }
    let mut lines = Vec::new();
    let mut rest = text;
    while let Some(nl) = rest.find('\n') {
        let before_nl = &rest[..nl];
        if let Some(stripped) = before_nl.strip_suffix('\r') {
            lines.push((stripped, LineEnding::Crlf));
        } else {
            lines.push((before_nl, LineEnding::Lf));
        }
        rest = &rest[nl + 1..];
    }
    if !rest.is_empty() {
        lines.push((rest, LineEnding::None));
    }
    Some(lines)
}

fn apply_hunks_to_base(base_bytes: &[u8], hunks: &[ParsedHunk]) -> Option<Vec<u8>> {
    if hunks.iter().any(|h| !h.has_header) {
        return None;
    }
    let base_lines = split_base_lines_exact(base_bytes)?;
    let default_nl = if base_lines.iter().any(|(_, e)| *e == LineEnding::Crlf)
        && !base_lines.iter().any(|(_, e)| *e == LineEnding::Lf)
    {
        LineEnding::Crlf
    } else {
        LineEnding::Lf
    };
    let mut out_lines: Vec<(String, LineEnding)> = Vec::with_capacity(base_lines.len());
    let mut cursor = 0usize;
    for hunk in hunks {
        let start = if hunk.old_count == 0 && hunk.old_start == 0 {
            0
        } else if hunk.old_count == 0 {
            hunk.old_start.min(base_lines.len())
        } else {
            hunk.old_start.checked_sub(1)?
        };
        if start < cursor || start > base_lines.len() {
            return None;
        }
        for &(text, ending) in &base_lines[cursor..start] {
            out_lines.push((text.to_owned(), ending));
        }
        cursor = start;
        for op in &hunk.ops {
            match op {
                HunkOp::Context(expected, had_cr) => {
                    let &(base_text, base_ending) = base_lines.get(cursor)?;
                    if base_text != expected.as_str()
                        && !(base_ending == LineEnding::None
                            && *had_cr
                            && base_text.strip_suffix('\r') == Some(expected.as_str()))
                    {
                        return None;
                    }
                    out_lines.push((base_text.to_owned(), base_ending));
                    cursor += 1;
                }
                HunkOp::Remove(expected, had_cr) => {
                    let &(base_text, base_ending) = base_lines.get(cursor)?;
                    if base_text != expected.as_str()
                        && !(base_ending == LineEnding::None
                            && *had_cr
                            && base_text.strip_suffix('\r') == Some(expected.as_str()))
                    {
                        return None;
                    }
                    cursor += 1;
                }
                HunkOp::Add(added, had_cr) => {
                    let ending = if *had_cr { LineEnding::Crlf } else { default_nl };
                    out_lines.push((added.clone(), ending));
                }
            }
        }
        if cursor == base_lines.len()
            && let Some((_, last_ending)) = out_lines.last_mut()
        {
            if hunk.no_newline_after_post {
                *last_ending = LineEnding::None;
            } else if *last_ending == LineEnding::None {
                *last_ending = default_nl;
            }
        }
    }
    for &(text, ending) in &base_lines[cursor..] {
        out_lines.push((text.to_owned(), ending));
    }
    let mut out = Vec::new();
    for (text, ending) in out_lines {
        out.extend_from_slice(text.as_bytes());
        match ending {
            LineEnding::Lf => out.push(b'\n'),
            LineEnding::Crlf => out.extend_from_slice(b"\r\n"),
            LineEnding::None => {}
        }
    }
    Some(out)
}

fn try_tree_post_state_hash(
    files: &[ParsedFileDiff],
    tree: &TrackedRepoTree,
) -> Option<String> {
    if files.is_empty() || tree.blob_oids.is_empty() {
        return None;
    }
    let mut state = tree.blob_oids.clone();
    for fd in files {
        if fd.deleted {
            let old = fd.old_path.as_deref().or(fd.new_path.as_deref())?;
            state.remove(old);
            continue;
        }
        let new_path = fd.new_path.as_deref().or(fd.old_path.as_deref())?;
        let (mode, new_oid) = if fd.added {
            let mode = fd.new_mode.clone().unwrap_or_else(|| "100644".to_owned());
            let oid = if fd.is_binary {
                fd.index_new_oid.clone()?
            } else {
                git_blob_oid_sha1(&apply_hunks_to_base(&[], &fd.hunks)?)
            };
            (mode, oid)
        } else {
            let old_path = fd.old_path.as_deref().unwrap_or(new_path);
            let (prev_mode, prev_oid) = state.get(old_path)?.clone();
            let mode = fd.new_mode.clone().unwrap_or(prev_mode);
            let oid = if fd.is_binary {
                fd.index_new_oid.clone()?
            } else if fd.hunks.is_empty() {
                prev_oid
            } else {
                let base_bytes = tree.read_base_blob(old_path, &prev_oid)?;
                git_blob_oid_sha1(&apply_hunks_to_base(&base_bytes, &fd.hunks)?)
            };
            if !fd.is_copy && old_path != new_path {
                state.remove(old_path);
            }
            (mode, oid)
        };
        state.insert(new_path.to_owned(), (mode, new_oid));
    }
    let mut hasher = Sha256::new();
    hasher.update(b"tree_state_v1\0");
    for (path, (mode, oid)) in &state {
        hasher.update(path.as_bytes());
        hasher.update(b"\0");
        hasher.update(mode.as_bytes());
        hasher.update(b"\0");
        hasher.update(oid.as_bytes());
        hasher.update(b"\n");
    }
    Some(hex::encode(hasher.finalize()))
}

fn canonical_diff_post_state_hash(files: &[ParsedFileDiff], raw_diff: &str) -> String {
    let mut hasher = Sha256::new();
    if files.is_empty() {
        hasher.update(b"raw_diff_v1\0");
        hasher.update(raw_diff.replace("\r\n", "\n").as_bytes());
        return hex::encode(hasher.finalize());
    }
    let mut ordered: Vec<&ParsedFileDiff> = files.iter().collect();
    ordered.sort_by(|a, b| {
        let ka = (
            a.new_path.as_deref().or(a.old_path.as_deref()),
            a.old_path.as_deref(),
        );
        let kb = (
            b.new_path.as_deref().or(b.old_path.as_deref()),
            b.old_path.as_deref(),
        );
        ka.cmp(&kb)
    });
    hasher.update(b"diff_post_state_v1\0");
    for fd in ordered {
        let primary = fd
            .new_path
            .as_deref()
            .or(fd.old_path.as_deref())
            .unwrap_or("<anon>");
        hasher.update(primary.as_bytes());
        hasher.update([
            0,
            u8::from(fd.added),
            u8::from(fd.deleted),
            u8::from(fd.is_binary),
        ]);
        if let (Some(old), Some(new)) = (&fd.old_path, &fd.new_path)
            && old != new
        {
            hasher.update(b"from\0");
            hasher.update(old.as_bytes());
            hasher.update([0]);
        }
        if let Some(mode) = &fd.new_mode {
            hasher.update(b"mode\0");
            hasher.update(mode.as_bytes());
            hasher.update([0]);
        }
        if fd.is_binary
            && let Some(oid) = &fd.index_new_oid
        {
            hasher.update(b"bin_oid\0");
            hasher.update(oid.as_bytes());
            hasher.update([0]);
        }
        for hunk in &fd.hunks {
            let has_post = hunk
                .ops
                .iter()
                .any(|op| matches!(op, HunkOp::Context(..) | HunkOp::Add(..)));
            if has_post {
                hasher.update(b"hunk_post\0");
                for op in &hunk.ops {
                    if let HunkOp::Context(line, had_cr) | HunkOp::Add(line, had_cr) = op {
                        hasher.update(line.as_bytes());
                        if *had_cr {
                            hasher.update(b"\r");
                        }
                        hasher.update(b"\n");
                    }
                }
                if hunk.no_newline_after_post {
                    hasher.update(b"no_eof_nl\0");
                }
            } else {
                hasher.update(b"hunk_del\0");
                for op in &hunk.ops {
                    if let HunkOp::Remove(line, had_cr) = op {
                        hasher.update(line.as_bytes());
                        if *had_cr {
                            hasher.update(b"\r");
                        }
                        hasher.update(b"\n");
                    }
                }
            }
        }
        hasher.update(b"\x1e");
    }
    hex::encode(hasher.finalize())
}
