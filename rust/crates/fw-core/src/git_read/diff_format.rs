//! Pure formatting helpers for `git status --porcelain=v1 -z`, `git diff --stat`, and patches.

use super::diff::TrackedStatusMap;
use gix::{
    bstr::BString,
    diff::blob::{
        InternedInput, UnifiedDiff,
        unified_diff::{ConsumeHunk, ContextSize, DiffLineKind, HunkHeader},
    },
};
use std::{collections::BTreeSet, fmt::Write as _};

/// Git's default non-TTY `--stat` line width.
const DEFAULT_STAT_WIDTH: usize = 80;
/// Maximum byte length of default `@@ ... @@ <func>` context text.
const MAX_FUNCNAME_BYTES: usize = 80;
/// Default unified diff context lines.
const DEFAULT_CONTEXT_LINES: u32 = 3;

pub(super) enum StatRow {
    Text { path: String, ins: u32, del: u32 },
    Binary { path: String, old_len: u64, new_len: u64 },
}

pub(super) fn serialize_status_z(
    tracked: &TrackedStatusMap,
    untracked: &BTreeSet<BString>,
    max_status: usize,
) -> (Vec<u8>, bool) {
    let mut out = Vec::new();
    let mut record = Vec::new();

    // `git status --porcelain=v1 -z` emits all tracked entries first, then untracked `??`.
    for (path, &(x, y, ref orig)) in tracked {
        record.clear();
        record.extend_from_slice(&[x, y, b' ']);
        record.extend_from_slice(path);
        record.push(0);
        if let Some(src) = orig {
            record.extend_from_slice(src);
            record.push(0);
        }
        if out.len().saturating_add(record.len()) > max_status {
            return (out, true);
        }
        out.extend_from_slice(&record);
    }

    for path in untracked {
        record.clear();
        record.extend_from_slice(b"?? ");
        record.extend_from_slice(path);
        record.push(0);
        if out.len().saturating_add(record.len()) > max_status {
            return (out, true);
        }
        out.extend_from_slice(&record);
    }

    (out, false)
}

pub(super) fn write_binary_patch(
    out: &mut Vec<u8>,
    path: &str,
    mode_str: &str,
    old_short: &str,
    new_short: &str,
    deleted: bool,
) {
    let mut header = String::new();
    let _ = writeln!(header, "diff --git a/{path} b/{path}");
    if deleted {
        let _ = writeln!(header, "deleted file mode {mode_str}");
        let _ = writeln!(header, "index {old_short}..{new_short}");
        let _ = writeln!(header, "Binary files a/{path} and /dev/null differ");
    } else {
        let _ = writeln!(header, "index {old_short}..{new_short} {mode_str}");
        let _ = writeln!(header, "Binary files a/{path} and b/{path} differ");
    }
    out.extend_from_slice(header.as_bytes());
}

#[allow(
    clippy::too_many_arguments,
    reason = "keeps per-file patch formatting flat without an extra single-use struct"
)]
pub(super) fn write_text_patch(
    out: &mut Vec<u8>,
    path: &str,
    mode_str: &str,
    old_short: &str,
    new_short: &str,
    deleted: bool,
    old_bytes: &[u8],
    diff: &gix::diff::blob::Diff,
    input: &InternedInput<&[u8]>,
    has_changes: bool,
    max_patch: usize,
) {
    let tab = if path.contains(' ') { "\t" } else { "" };
    let mut header = String::new();
    let _ = writeln!(header, "diff --git a/{path} b/{path}");
    if deleted {
        let _ = writeln!(header, "deleted file mode {mode_str}");
        let _ = writeln!(header, "index {old_short}..{new_short}");
        if !old_bytes.is_empty() {
            let _ = writeln!(header, "--- a/{path}{tab}");
            let _ = writeln!(header, "+++ /dev/null");
        }
    } else {
        let _ = writeln!(header, "index {old_short}..{new_short} {mode_str}");
        if has_changes {
            let _ = writeln!(header, "--- a/{path}{tab}");
            let _ = writeln!(header, "+++ b/{path}{tab}");
        }
    }
    out.extend_from_slice(header.as_bytes());
    if !has_changes || (deleted && old_bytes.is_empty()) || out.len() > max_patch {
        return;
    }

    let before_lines: Vec<&[u8]> = old_bytes.split_inclusive(|&b| b == b'\n').collect();
    let consumer = GitUnifiedHunkConsumer {
        out,
        before_lines: &before_lines,
        max_patch,
    };
    let _ = UnifiedDiff::new(
        diff,
        input,
        consumer,
        ContextSize::symmetrical(DEFAULT_CONTEXT_LINES),
    )
    .consume();
}

struct GitUnifiedHunkConsumer<'a> {
    out: &'a mut Vec<u8>,
    before_lines: &'a [&'a [u8]],
    max_patch: usize,
}

impl ConsumeHunk for GitUnifiedHunkConsumer<'_> {
    type Out = ();

    fn consume_hunk(
        &mut self,
        header: HunkHeader,
        lines: &[(DiffLineKind, &[u8])],
    ) -> std::io::Result<()> {
        if self.out.len() > self.max_patch {
            return Ok(());
        }
        let mut hdr = String::new();
        hdr.push_str("@@ -");
        push_hunk_range(&mut hdr, header.before_hunk_start, header.before_hunk_len);
        hdr.push_str(" +");
        push_hunk_range(&mut hdr, header.after_hunk_start, header.after_hunk_len);
        hdr.push_str(" @@");
        self.out.extend_from_slice(hdr.as_bytes());
        if let Some(ctx) = find_func_context(self.before_lines, header.before_hunk_start) {
            self.out.push(b' ');
            self.out.extend_from_slice(ctx);
        }
        self.out.push(b'\n');

        for &(kind, content) in lines {
            self.out.push(kind.to_prefix() as u8);
            self.out.extend_from_slice(content);
            if !content.ends_with(b"\n") {
                self.out
                    .extend_from_slice(b"\n\\ No newline at end of file\n");
            }
            if self.out.len() > self.max_patch {
                break;
            }
        }
        Ok(())
    }

    fn finish(self) {}
}

fn push_hunk_range(out: &mut String, start: u32, len: u32) {
    if len == 0 {
        let _ = write!(out, "{},0", start.saturating_sub(1));
    } else if len == 1 {
        let _ = write!(out, "{start}");
    } else {
        let _ = write!(out, "{start},{len}");
    }
}

fn find_func_context<'a>(
    before_lines: &'a [&'a [u8]],
    before_start_1based: u32,
) -> Option<&'a [u8]> {
    let mut idx = before_start_1based.checked_sub(2)? as usize;
    loop {
        if let Some(&line) = before_lines.get(idx)
            && let Some(&first) = line.first()
            && (first.is_ascii_alphabetic() || first == b'_' || first == b'$')
        {
            let end = line.len().min(MAX_FUNCNAME_BYTES);
            return Some(line[..end].trim_ascii_end());
        }
        if idx == 0 {
            return None;
        }
        idx -= 1;
    }
}

pub(super) fn format_git_diffstat(rows: &[StatRow], max_stat: usize) -> (Vec<u8>, bool) {
    if rows.is_empty() {
        return (Vec::new(), false);
    }
    let mut max_name_len = 0usize;
    let mut max_change = 0u64;
    let mut max_bin_detail = 0usize;
    let mut any_binary = false;
    let mut total_ins = 0u64;
    let mut total_del = 0u64;

    for row in rows {
        match row {
            StatRow::Text { path, ins, del } => {
                max_name_len = max_name_len.max(git_display_width(path.as_bytes()));
                let change = u64::from(*ins) + u64::from(*del);
                max_change = max_change.max(change);
                total_ins += u64::from(*ins);
                total_del += u64::from(*del);
            }
            StatRow::Binary {
                path,
                old_len,
                new_len,
            } => {
                max_name_len = max_name_len.max(git_display_width(path.as_bytes()));
                // Width of "<old_len> -> <new_len> bytes" after "<number_width> ".
                let detail_len = decimal_len(*old_len) + 4 + decimal_len(*new_len) + 6;
                max_bin_detail = max_bin_detail.max(detail_len);
                any_binary = true;
            }
        }
    }

    let number_width = decimal_len(max_change).max(if any_binary { 3 } else { 1 });
    // Git's show_stats reserves " " (1) + " | " (3) + number_width + " " (1) plus 1 trailing col.
    let available = DEFAULT_STAT_WIDTH
        .saturating_sub(1)
        .saturating_sub(5 + number_width);
    let desired_graph = max_change.min(usize::MAX as u64) as usize;
    let needed_graph = desired_graph.max(max_bin_detail);
    let max_default_name_width = (DEFAULT_STAT_WIDTH * 5) / 8;
    let name_width = if max_name_len.saturating_add(needed_graph) > available
        && max_name_len > max_default_name_width
    {
        available
            .saturating_sub(needed_graph)
            .max(max_default_name_width)
    } else {
        max_name_len
    };
    let graph_width = available.saturating_sub(name_width).max(1);

    let mut out = String::new();
    for row in rows {
        match row {
            StatRow::Binary {
                path,
                old_len,
                new_len,
            } => {
                let display = abbrev_stat_path(path, name_width);
                let pad = name_width.saturating_sub(git_display_width(display.as_bytes()));
                let _ = writeln!(
                    out,
                    " {display}{} | {:>number_width$} {old_len} -> {new_len} bytes",
                    " ".repeat(pad),
                    "Bin",
                );
            }
            StatRow::Text { path, ins, del } => {
                let display = abbrev_stat_path(path, name_width);
                let pad = name_width.saturating_sub(git_display_width(display.as_bytes()));
                let change = u64::from(*ins) + u64::from(*del);
                let (adds, dels) = scale_bars(
                    u64::from(*ins),
                    u64::from(*del),
                    max_change,
                    graph_width as u64,
                );
                let sep = if adds > 0 || dels > 0 { " " } else { "" };
                let _ = writeln!(
                    out,
                    " {display}{} | {change:>number_width$}{sep}{}{}",
                    " ".repeat(pad),
                    "+".repeat(adds),
                    "-".repeat(dels),
                );
            }
        }
    }

    let files = rows.len();
    let _ = write!(out, " {files} file{} changed", plural(files as u64));
    if total_ins > 0 || total_del == 0 {
        let _ = write!(out, ", {total_ins} insertion{}(+)", plural(total_ins));
    }
    if total_del > 0 || total_ins == 0 {
        let _ = write!(out, ", {total_del} deletion{}(-)", plural(total_del));
    }
    out.push('\n');

    let mut bytes = out.into_bytes();
    let truncated = bytes.len() > max_stat;
    if truncated {
        truncate_at_limit(&mut bytes, max_stat);
    }
    (bytes, truncated)
}

fn scale_bars(ins: u64, del: u64, max_change: u64, graph_width: u64) -> (usize, usize) {
    let change = ins + del;
    if change == 0 || graph_width == 0 {
        return (0, 0);
    }
    if max_change <= graph_width {
        return (ins as usize, del as usize);
    }
    let total = scale_linear(change, graph_width, max_change);
    if ins == 0 {
        (0, total as usize)
    } else if del == 0 {
        (total as usize, 0)
    } else if ins < del {
        let adds = scale_linear(ins, graph_width, max_change);
        let dels = total.saturating_sub(adds).max(1);
        (adds as usize, dels as usize)
    } else {
        let dels = scale_linear(del, graph_width, max_change);
        let adds = total.saturating_sub(dels).max(1);
        (adds as usize, dels as usize)
    }
}

fn scale_linear(value: u64, width: u64, max_change: u64) -> u64 {
    if value == 0 || width == 0 {
        0
    } else if max_change <= 1 || width == 1 {
        1
    } else {
        1 + (value * (width - 1)) / max_change
    }
}

fn abbrev_stat_path(path: &str, name_width: usize) -> String {
    let width = git_display_width(path.as_bytes());
    if width <= name_width {
        return path.to_owned();
    }
    let mut rest = path;
    while let Some(pos) = rest.find('/') {
        let tail = &rest[pos..];
        if 3 + git_display_width(tail.as_bytes()) <= name_width {
            return format!("...{tail}");
        }
        rest = &rest[pos + 1..];
    }
    if name_width <= 3 {
        return ".".repeat(name_width);
    }
    let target = name_width - 3;
    let mut drop_idx = 0;
    let mut remaining = width;
    for (idx, ch) in path.char_indices() {
        if remaining <= target {
            drop_idx = idx;
            break;
        }
        remaining = remaining.saturating_sub(char_display_width(ch));
        drop_idx = idx + ch.len_utf8();
    }
    format!("...{}", &path[drop_idx..])
}

fn decimal_len(mut value: u64) -> usize {
    let mut len = 1;
    while value >= 10 {
        value /= 10;
        len += 1;
    }
    len
}

fn plural(n: u64) -> &'static str {
    if n == 1 { "" } else { "s" }
}

fn char_display_width(ch: char) -> usize {
    let cp = ch as u32;
    if matches!(
        cp,
        0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F
    ) {
        0
    } else if matches!(
        cp,
        0x1100..=0x115F
            | 0x2329..=0x232A
            | 0x2E80..=0x303E
            | 0x3040..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1F64F
            | 0x1F900..=0x1F9FF
            | 0x20000..=0x3FFFD
    ) {
        2
    } else {
        1
    }
}

fn git_display_width(bytes: &[u8]) -> usize {
    let Ok(s) = std::str::from_utf8(bytes) else {
        return bytes.len();
    };
    s.chars().map(char_display_width).sum()
}

pub(super) fn truncate_at_limit(buf: &mut Vec<u8>, limit: usize) {
    if buf.len() > limit {
        buf.truncate(limit);
    }
}
