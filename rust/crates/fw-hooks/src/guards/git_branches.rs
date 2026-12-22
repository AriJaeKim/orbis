//! Git subcommand and refspec inspection for `protected_branches`.
#![forbid(unsafe_code)]

use super::{Checked, Failure::Invalid};

pub(super) fn strip_input_redirect(word: &str) -> &str {
    word.split('<').next().unwrap_or(word)
}

/// Remove shell redirection operators (`>`, `2>&1`, `>log`, `<x`, `< x`, `0<x`) and empty
/// words from a command argument slice before Git option/verb parsing.
pub(super) fn strip_redirects(args: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == ">" {
            let _ = it.next();
            continue;
        }
        if let Some((before, after)) = arg.split_once('<') {
            let before_is_fd = before.bytes().all(|b| b.is_ascii_digit());
            if !before.is_empty() && !before_is_fd {
                out.push(before.to_owned());
            }
            if after.trim_start_matches(['<', '>', '&']).is_empty() {
                let _ = it.next();
            }
            continue;
        }
        if !arg.is_empty() {
            out.push(arg.clone());
        }
    }
    out
}

pub(super) fn mentions_git(text: &str) -> bool {
    text.split(|c: char| c.is_whitespace() || ";|&(){}`'\"<".contains(c))
        .any(|word| {
            let base = word.rsplit(['/', '\\']).next().unwrap_or(word);
            base.eq_ignore_ascii_case("git") || base.eq_ignore_ascii_case("git.exe")
        })
}

pub(super) fn needs_branch_inspection(text: &str) -> bool {
    if mentions_git(text)
        || (text.contains(['\'', '"']) && mentions_git(&text.replace(['\'', '"'], "")))
        || text.contains(['\0', '{', '|', '^', '`', '\\', '*', '?'])
        || text.contains("$(")
        || text.contains("<(")
        || text.contains("${")
    {
        return true;
    }
    let low = text.to_ascii_lowercase();
    [
        "pwsh",
        "powershell",
        "cmd",
        "tmux",
        "send-keys",
        "send",
        "eval",
        "xargs",
        "env",
        "push",
        "branch",
        "update-ref",
        "send-pack",
        "subtree",
        "checkout",
        "switch",
        "fetch",
        "commit",
        "printf",
        "base64",
    ]
    .iter()
    .any(|kw| low.contains(kw))
}

fn normalize_ref(raw: &str) -> &str {
    let spec = strip_input_redirect(raw);
    let target = spec
        .trim_start_matches('+')
        .rsplit(':')
        .next()
        .unwrap_or("");
    target
        .strip_prefix("refs/heads/")
        .or_else(|| target.strip_prefix("heads/"))
        .unwrap_or(target)
}

pub(super) fn is_git_write_verb(word: &str) -> bool {
    matches!(
        strip_input_redirect(word).to_ascii_lowercase().as_str(),
        "push"
            | "send-pack"
            | "branch"
            | "update-ref"
            | "fetch"
            | "subtree"
            | "commit"
            | "checkout"
            | "switch"
    )
}

/// Replace outermost `$(...)` (and POSIX backticks when `!ps`) with `$SUBST` so dynamic
/// command words and git verbs remain visible to word-level checks after splitting.
pub(super) fn collapse_subst_placeholders(text: &str, ps: bool) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if !ps && quote != Some(b'\'') && b == b'\\' && i + 1 < bytes.len() {
            let next = text[i + 1..].chars().next().unwrap();
            let end = i + 1 + next.len_utf8();
            out.push_str(&text[i..end]);
            i = end;
            continue;
        }
        if quote == Some(b'\'') {
            out.push(b as char);
            if b == b'\'' {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'\'' && quote.is_none() {
            quote = Some(b'\'');
            out.push('\'');
            i += 1;
            continue;
        }
        if b == b'"' {
            quote = if quote == Some(b'"') {
                None
            } else {
                Some(b'"')
            };
            out.push('"');
            i += 1;
            continue;
        }
        if b == b'$' && bytes.get(i + 1) == Some(&b'(') {
            let mut depth = 1usize;
            let mut j = i + 2;
            while j < bytes.len() && depth > 0 {
                match bytes[j] {
                    b'\\' if !ps && j + 1 < bytes.len() => j += 2,
                    b'(' => {
                        depth += 1;
                        j += 1;
                    }
                    b')' => {
                        depth -= 1;
                        j += 1;
                    }
                    _ => j += 1,
                }
            }
            out.push_str("$SUBST");
            i = j;
            continue;
        }
        if !ps && b == b'`' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j] != b'`' {
                j += if bytes[j] == b'\\' && j + 1 < bytes.len() {
                    2
                } else {
                    1
                };
            }
            out.push_str("$SUBST");
            i = (j + 1).min(bytes.len());
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn check_push(
    args: &[String],
    protected: &dyn Fn(&str) -> bool,
    unqualified: &mut bool,
) -> Checked<Option<&'static str>> {
    let mut refs = Vec::new();
    let mut it = args.iter();
    let mut options = true;
    while let Some(a) = it.next() {
        let clean = strip_input_redirect(a);
        if options && clean == "--" {
            options = false;
        } else if options && clean.starts_with('-') && clean.len() > 1 {
            match clean {
                "--all" | "--mirror" | "--branches" => return Ok(Some("protected-push")),
                "-o"
                | "--push-option"
                | "--repo"
                | "--receive-pack"
                | "--exec"
                | "--recurse-submodules"
                | "--remote" => {
                    it.next().ok_or(Invalid)?;
                }
                _ => {}
            }
        } else if !clean.is_empty() {
            refs.push(clean);
        }
    }
    *unqualified |= refs.len() <= 1;
    for spec in refs.into_iter().skip(1) {
        let target = normalize_ref(spec);
        if target.contains(['$', '{']) {
            return Ok(Some("dynamic-refspec"));
        }
        if protected(target) {
            return Ok(Some("protected-push"));
        }
        *unqualified |= matches!(target, "" | "@" | "HEAD") || target.contains('*');
    }
    Ok(None)
}

fn check_branch(
    args: &[String],
    protected: &dyn Fn(&str) -> bool,
    current: &str,
) -> Option<&'static str> {
    let (mut delete, mut force, mut rename, mut copy) = (false, false, false, false);
    let mut operands = Vec::new();
    let mut options = true;
    let mut it = args.iter().peekable();
    while let Some(a) = it.next() {
        let clean = strip_input_redirect(a);
        if options && clean == "--" {
            options = false;
            continue;
        }
        if options && clean.starts_with('-') && clean.len() > 1 {
            if matches!(clean, "-u" | "--set-upstream-to" | "--format" | "--sort" | "--points-at") {
                it.next();
                continue;
            }
            if matches!(clean, "--contains" | "--no-contains" | "--merged" | "--no-merged") {
                if it.peek().is_some_and(|n| !strip_input_redirect(n).starts_with('-')) {
                    it.next();
                }
                continue;
            }
            match clean {
                "--delete" => delete = true,
                "--force" => force = true,
                "--move" => rename = true,
                "--copy" => copy = true,
                flag if !flag.starts_with("--") => {
                    let chars = &flag[1..];
                    delete |= chars.contains(['d', 'D']);
                    force |= chars.contains('f');
                    rename |= chars.contains(['m', 'M']);
                    copy |= chars.contains(['c', 'C']);
                }
                _ => {}
            }
        } else if !clean.is_empty() {
            operands.push(normalize_ref(clean));
        }
    }
    if !(delete || force || rename || copy) {
        return None;
    }
    let targets: &[&str] = if delete || rename {
        &operands
    } else if copy {
        operands.last().map_or(&[], std::slice::from_ref)
    } else {
        &operands[..operands.len().min(1)]
    };
    for &target in targets {
        if target.contains(['$', '{']) {
            return Some("dynamic-refspec");
        }
        if protected(target) {
            return Some("protected-branch");
        }
    }
    if rename && operands.len() == 1 && !current.is_empty() && protected(current) {
        return Some("protected-branch");
    }
    None
}

fn check_update_ref(args: &[String], protected: &dyn Fn(&str) -> bool) -> Option<&'static str> {
    let mut it = args.iter();
    let mut options = true;
    while let Some(a) = it.next() {
        let clean = strip_input_redirect(a);
        if options && clean == "--" {
            options = false;
            continue;
        }
        if options && clean.starts_with('-') && clean.len() > 1 {
            if clean == "--stdin" {
                return Some("dynamic-refspec");
            }
            if clean == "-m" {
                it.next();
            }
            continue;
        }
        if clean.is_empty() {
            continue;
        }
        let target = normalize_ref(clean);
        if target.contains(['$', '{']) {
            return Some("dynamic-refspec");
        }
        return protected(target).then_some("protected-branch");
    }
    None
}

fn check_fetch(args: &[String], protected: &dyn Fn(&str) -> bool) -> Option<&'static str> {
    let mut positionals = Vec::new();
    let mut options = true;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let clean = strip_input_redirect(a);
        if options && clean == "--" {
            options = false;
            continue;
        }
        if options && clean.starts_with('-') && clean.len() > 1 {
            if matches!(
                clean,
                "-j" | "--jobs"
                    | "-o"
                    | "--server-option"
                    | "--depth"
                    | "--shallow-since"
                    | "--shallow-exclude"
                    | "--deepen"
                    | "--negotiation-tip"
                    | "--refmap"
                    | "--upload-pack"
                    | "--filter"
                    | "--recurse-submodules-default"
            ) {
                it.next();
            }
            continue;
        }
        if !clean.is_empty() {
            positionals.push(clean);
        }
    }
    for spec in positionals.into_iter().skip(1) {
        if !spec.contains(':') {
            continue;
        }
        let target = normalize_ref(spec);
        if target.contains(['$', '{']) {
            return Some("dynamic-refspec");
        }
        if protected(target) {
            return Some("protected-push");
        }
    }
    None
}

fn check_subtree(
    args: &[String],
    protected: &dyn Fn(&str) -> bool,
    unqualified: &mut bool,
) -> Checked<Option<&'static str>> {
    let Some((sub, rest)) = args.split_first() else {
        return Ok(None);
    };
    if !strip_input_redirect(sub).eq_ignore_ascii_case("push") {
        return Ok(None);
    }
    let mut filtered = Vec::new();
    let mut it = rest.iter();
    let mut options = true;
    while let Some(a) = it.next() {
        let clean = strip_input_redirect(a);
        if options && clean == "--" {
            options = false;
            continue;
        }
        if options && clean.starts_with('-') && clean.len() > 1 {
            if matches!(
                clean,
                "-P" | "--prefix" | "--annotate" | "-b" | "--branch" | "-m" | "--message"
            ) {
                it.next();
            }
            continue;
        }
        filtered.push(a.clone());
    }
    check_push(&filtered, protected, unqualified)
}

fn force_create_target<'a>(verb: &str, rest: &'a [String]) -> Option<&'a str> {
    let force_short = if verb == "checkout" { 'B' } else { 'C' };
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        if a == "--" {
            break;
        }
        if verb == "switch" {
            if a == "--force-create" {
                return it.next().map(String::as_str);
            }
            if let Some(val) = a.strip_prefix("--force-create=") {
                return Some(val);
            }
        }
        if let Some(flags) = a.strip_prefix('-').filter(|f| !f.starts_with('-')) {
            if let Some(idx) = flags.find(force_short) {
                let attached = &flags[idx + 1..];
                return if attached.is_empty() {
                    it.next().map(String::as_str)
                } else {
                    Some(attached)
                };
            }
        }
    }
    None
}

pub(super) fn check_git_invocation(
    raw_args: &[String],
    protected: &dyn Fn(&str) -> bool,
    current: &mut String,
    unqualified: &mut bool,
) -> Checked<Option<&'static str>> {
    let cleaned = strip_redirects(raw_args);
    let mut args = cleaned.as_slice();
    while let Some((a, tail)) = args.split_first() {
        let clean = strip_input_redirect(a);
        if !clean.starts_with('-') {
            break;
        }
        let low = clean.to_ascii_lowercase();
        if matches!(low.as_str(), "-c" | "--config-env")
            && tail
                .first()
                .is_some_and(|v| v.to_ascii_lowercase().starts_with("alias."))
        {
            return Ok(Some("dynamic-git-alias"));
        }
        if low
            .strip_prefix("--config-env=")
            .or_else(|| low.strip_prefix("-c").filter(|s| !s.is_empty()))
            .is_some_and(|v| v.starts_with("alias."))
        {
            return Ok(Some("dynamic-git-alias"));
        }
        args = if matches!(
            low.as_str(),
            "-c" | "-C"
                | "--work-tree"
                | "--git-dir"
                | "--config-env"
                | "--namespace"
                | "--attr-source"
                | "--super-prefix"
        ) {
            tail.get(1..).ok_or(Invalid)?
        } else {
            tail
        };
    }
    let Some((verb_raw, rest)) = args.split_first() else {
        return Ok(None);
    };
    let verb = strip_input_redirect(verb_raw);
    if verb.contains(['$', '{', '*', '?', '[']) {
        return Ok(Some("dynamic-git-verb"));
    }
    let verb_low = verb.to_ascii_lowercase();
    match verb_low.as_str() {
        "push" | "send-pack" => check_push(rest, protected, unqualified),
        "branch" => Ok(check_branch(rest, protected, current)),
        "update-ref" => Ok(check_update_ref(rest, protected)),
        "fetch" => Ok(check_fetch(rest, protected)),
        "subtree" => check_subtree(rest, protected, unqualified),
        "commit" if protected(current) => Ok(Some("protected-commit")),
        "checkout" | "switch" => {
            if let Some(raw_target) = force_create_target(&verb_low, rest) {
                let target = normalize_ref(raw_target);
                if target.contains(['$', '{']) {
                    return Ok(Some("dynamic-refspec"));
                }
                if protected(target) {
                    return Ok(Some("protected-branch"));
                }
                current.clear();
                current.push_str(target);
                return Ok(None);
            }
            if !rest.iter().any(|a| a == "--") {
                let i = rest.iter().position(|a| {
                    matches!(
                        a.as_str(),
                        "-b" | "-B" | "-c" | "-C" | "--orphan" | "--create" | "--force-create"
                    )
                });
                let target = if let Some(i) = i {
                    rest.get(i + 1)
                } else {
                    rest.iter().find(|a| !a.starts_with('-') || *a == "-")
                };
                if let Some(target) = target {
                    current.clone_from(target);
                }
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}
