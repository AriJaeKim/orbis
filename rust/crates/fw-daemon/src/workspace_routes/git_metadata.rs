//! Parse complete NUL-delimited Git records before redacting or counting them.
use super::*;

pub(super) fn visible_path(roots: &WorkspaceRoots, path: &str) -> bool {
    let path = path.trim_end_matches('/');
    !path.is_empty()
        && !path.chars().any(char::is_control)
        && path.split(['/', '\\']).all(|part| {
            !part.is_empty()
                && !part.ends_with(['.', ' '])
                && !roots.is_blocked_segment(part)
                && !is_windows_device_name(part)
        })
        && !is_blocked_file(path.rsplit(['/', '\\']).next().unwrap_or_default())
}

/// Porcelain v1 -z gives the destination first, followed by a separate
/// source record for copies and renames. Never expose just one side.
pub(super) fn status(roots: &WorkspaceRoots, body: &str) -> (u32, Vec<String>) {
    let mut records = body.split_inclusive('\0');
    let mut dirty = 0;
    let mut lines = Vec::new();
    while let Some(record) = records.next() {
        let Some(record) = record.strip_suffix('\0') else {
            break;
        };
        let Some((xy, rest)) = record.split_at_checked(2) else {
            break;
        };
        let Some(path) = rest.strip_prefix(' ') else {
            break;
        };
        let source = if xy.contains(['R', 'C']) {
            let Some(from) = records.next().and_then(|s| s.strip_suffix('\0')) else {
                break;
            };
            Some(from)
        } else {
            None
        };
        if !visible_path(roots, path) || source.is_some_and(|s| !visible_path(roots, s)) {
            continue;
        }
        dirty += 1;
        if lines.len() < MAX_GIT_STATUS_ENTRIES {
            let line = match source {
                Some(from) => format!("{xy} {from} -> {path}"),
                None => record.to_owned(),
            };
            lines.push(redact_text(&line));
        }
    }
    (dirty, lines)
}

fn visible_subject(roots: &WorkspaceRoots, subject: &str) -> bool {
    // A commit may mention a protected path even if its diff only touches public files.
    let lower = subject.to_ascii_lowercase().replace('\\', "/");
    !roots.protected_dirs.iter().any(|name| lower.contains(name))
        && !BLOCKED_DIRS
            .iter()
            .any(|name| lower.contains(&format!("{name}/")))
        && !lower
            .split(|c: char| c.is_whitespace() || "/'\"\x60()[]{}:,;".contains(c))
            .any(is_blocked_file)
}

/// --format=%x00%h %s starts each commit with an extra NUL. --name-only
/// lists raw paths, including both sides of moves with --no-renames.
pub(super) fn log(roots: &WorkspaceRoots, out: &str) -> Vec<String> {
    log_with_truncation(roots, out, out.len() >= MAX_GIT_OUTPUT_BYTES)
}

pub(super) fn log_with_truncation(
    roots: &WorkspaceRoots,
    out: &str,
    truncated: bool,
) -> Vec<String> {
    let Some(records) = out.strip_prefix('\0') else {
        return Vec::new();
    };
    let mut commits = records.split("\0\0").peekable();
    let mut lines = Vec::new();
    while let Some(commit) = commits.next() {
        // The bounded reader may have stopped in the middle of a path list.
        if commits.peek().is_none() && truncated {
            break;
        }
        let mut fields = commit.trim_end_matches('\0').split('\0');
        let Some(subject) = fields.next() else {
            continue;
        };
        if visible_subject(roots, subject)
            && fields.all(|path| visible_path(roots, path.strip_prefix('\n').unwrap_or(path)))
        {
            lines.push(redact_text(subject));
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_filters_both_sides_of_moves_and_ignores_incomplete_records() {
        let mut roots = WorkspaceRoots::new();
        roots.add_protected_dir("Vault");
        let out = concat!(
            "R  public.txt\0src/vAult/hidden.txt\0",
            "C  VAULT/new.txt\0original.txt\0",
            " M nested/node_modules/pkg/a.js\0?? .env.local\0?? cert.key\0",
            "?? vault/\0?? fake\n M hidden.txt\0",
            "R  new name.rs\0old name.rs\0?? Vaulted/readme.txt\0",
            "R  partial.txt\0Vault/cut"
        );
        let (count, lines) = status(&roots, out);
        assert_eq!(count, 2);
        assert_eq!(
            lines,
            ["R  old name.rs -> new name.rs", "?? Vaulted/readme.txt"]
        );
    }

    #[test]
    fn log_hides_protected_diffs_and_path_mentions_and_drops_truncated_tail() {
        let mut roots = WorkspaceRoots::new();
        roots.add_protected_dir("Private Vault");
        let mut out = concat!(
            "\0abc public\0\nsrc/lib.rs\0",
            "\0def details\0\nok.rs\0nested/private vault/data.txt\0",
            "\0aaa Mention PRIVATE VAULT\\data.txt\0\npublic.txt\0",
            "\0bbb Edit dist/code.js\0\npublic.txt\0",
            "\0ccc Edit .env.local\0\npublic.txt\0",
            "\0ddd incomplete\0\n"
        )
        .to_owned();
        out.push_str(&"a".repeat(MAX_GIT_OUTPUT_BYTES));
        assert_eq!(log(&roots, &out), ["abc public"]);
    }
}
