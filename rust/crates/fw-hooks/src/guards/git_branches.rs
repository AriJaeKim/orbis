//! Git subcommand and refspec inspection for `protected_branches`.
#![forbid(unsafe_code)]

use super::{
    command_context::short_value, fetch_subst, git_commands, ps_text,
    wrappers::may_expand_to_nothing, Checked, Failure::Invalid,
};

/// Whether `arg` is the long option `name` or an abbreviation of at least `min` bytes, with or
/// without an attached value. Git accepts any unambiguous abbreviation.
pub(super) fn is_long(arg: &str, name: &str, min: usize) -> bool {
    let key = arg.split('=').next().unwrap_or(arg);
    key.len() >= min && key.starts_with("--") && name.starts_with(key)
}

/// Whether a word is Git or a program such as `git-push`.
pub(super) fn mentions_git(text: &str) -> bool {
    any_word(text, |word| {
        is_git_program(word) || dashed_verb(&base_name(word).to_ascii_lowercase()).is_some()
    })
}

fn any_word(text: &str, accepts: impl Fn(&str) -> bool) -> bool {
    text.split(|c: char| c.is_whitespace() || ";|&(){}`'\"<".contains(c))
        .any(accepts)
}

fn base_name(word: &str) -> &str {
    word.rsplit(['/', '\\']).next().unwrap_or(word)
}

pub(super) fn is_git_program(word: &str) -> bool {
    let base = base_name(word);
    base.eq_ignore_ascii_case("git") || base.eq_ignore_ascii_case("git.exe")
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
    // The quotes are gone, since `git-"rebase"` is the same program.
    let bare = low.replace(['\'', '"'], "");
    // `exec=git` and `alias.p=push` name a command after the sign.
    if any_word(&bare, is_git_write_verb) || mentions_git(&bare.replace(['=', '+', '!'], " ")) {
        return true;
    }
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
        "symbolic-ref",
        "send-pack",
        "subtree",
        "checkout",
        "switch",
        "fetch",
        "commit",
        "pull",
        "worktree",
        "printf",
        "base64",
        "iex",
        "invoke-expression",
        "scriptblock",
        "addscript",
        "addcommand",
        "::start",
        "tar_options",
        "system",
        "exec",
        "popen",
        "spawn",
        "readpipe",
        "jobstart",
        "term_start",
        "sed",
        "wscript",
        "alias:",
        "function:",
        "start-process",
        "vim",
        "exe",
        "type]",
        "::create",
        "gettype",
        "getmethod",
        "getmember",
        "findmembers",
        "getconstructor",
        "getruntimemethod",
        "invokemember",
        "activator",
        "createinstance",
    ]
    .iter()
    .any(|kw| low.contains(kw) || bare.contains(kw))
        // A path that the text makes can be on the drive `alias:` or `function:`.
        || text.contains(['(', '$']) && any_word(&bare, super::ps_aliases::sets_item)
}

pub(super) fn normalize_ref(spec: &str) -> &str {
    let spec = spec.trim_start_matches('+');
    // The colon of `$env:name` belongs to the name of a PowerShell variable.
    let scoped = |at: usize| {
        let name = spec[..at].rsplit(['$', '{']).next().unwrap_or("");
        let scopes = [
            "env", "script", "global", "local", "private", "using", "variable",
        ];
        spec[..at - name.len()].ends_with(['$', '{'])
            && scopes.iter().any(|scope| name.eq_ignore_ascii_case(scope))
    };
    let mut colons = spec.rmatch_indices(':').map(|(at, _)| at);
    let target = colons
        .find(|&at| !scoped(at))
        .map_or(spec, |at| &spec[at + 1..]);
    target
        .strip_prefix("refs/heads/")
        .or_else(|| target.strip_prefix("heads/"))
        .unwrap_or(target)
}

pub(super) fn is_git_write_verb(word: &str) -> bool {
    matches!(
        word.to_ascii_lowercase().as_str(),
        "push"
            | "send-pack"
            | "branch"
            | "update-ref"
            | "fetch"
            | "pull"
            | "subtree"
            | "commit"
            | "checkout"
            | "switch"
            | "worktree"
            | "symbolic-ref"
            | "merge"
            | "cherry-pick"
            | "revert"
            | "am"
            | "rebase"
            | "reset"
    )
}

/// The verb of a program such as `git-push`.
pub(super) fn dashed_verb(exe: &str) -> Option<&str> {
    let verb = exe
        .strip_suffix(".exe")
        .unwrap_or(exe)
        .strip_prefix("git-")?;
    let runs_commands = matches!(
        verb,
        "submodule" | "bisect" | "filter-branch" | "for-each-repo"
    );
    (runs_commands || is_git_write_verb(verb)).then_some(verb)
}

pub(super) fn global_option_takes_value(option: &str) -> bool {
    matches!(
        option,
        "-c" | "-C"
            | "--work-tree"
            | "--git-dir"
            | "--config-env"
            | "--namespace"
            | "--attr-source"
            | "--super-prefix"
            | "--shallow-file"
    )
}

/// Whether the arguments of an unknown program read as a Git write command.
pub(super) fn runs_write_verb(args: &[String]) -> bool {
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if !arg.starts_with('-') {
            return is_git_write_verb(arg);
        }
        if global_option_takes_value(arg) {
            it.next();
        }
    }
    false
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
        if let Some(end) = super::ansi_c::skip_dollar(text, i, true).filter(|_| !ps) {
            out.push_str("$$");
            i = end;
            continue;
        }
        if b == b'$' && bytes.get(i + 1) == Some(&b'(') {
            // Quotes and comments can hold a `)`. Without an end, only count the parentheses.
            let end = if ps {
                ps_text::arguments(text, i + 2, 0).map(|(_, end)| end)
            } else {
                Some(fetch_subst::body_end(text, i + 2) + 1).filter(|&end| end <= bytes.len())
            };
            let mut depth = usize::from(end.is_none());
            let mut j = end.unwrap_or(i + 2);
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

/// Rules that ask for review because the target is not known.
pub(super) fn is_ask_rule(rule: &str) -> bool {
    matches!(
        rule,
        "dynamic-git-alias" | "dynamic-refspec" | "dynamic-git-verb" | "dynamic-git-command"
    )
}

/// The strongest of several results. A known protected branch outranks an unknown target.
fn strongest(rules: impl IntoIterator<Item = Option<&'static str>>) -> Option<&'static str> {
    let mut ask = None;
    for rule in rules.into_iter().flatten() {
        if !is_ask_rule(rule) {
            return Some(rule);
        }
        ask.get_or_insert(rule);
    }
    ask
}

pub(super) fn check_ref(
    target: &str,
    protected: &dyn Fn(&str) -> bool,
    rule: &'static str,
) -> Option<&'static str> {
    if target.contains(['$', '{']) {
        return Some("dynamic-refspec");
    }
    protected(target).then_some(rule)
}

fn check_push(
    args: &[String],
    protected: &dyn Fn(&str) -> bool,
    unqualified: &mut bool,
) -> Checked<Option<&'static str>> {
    let mut refs = Vec::new();
    let mut found = None;
    let mut it = args.iter();
    let mut options = true;
    while let Some(a) = it.next() {
        if options && a == "--" {
            options = false;
        } else if options && a.starts_with('-') && a.len() > 1 {
            // `--a` can also be `--atomic`.
            if [("--all", 4), ("--mirror", 3), ("--branches", 3)]
                .iter()
                .any(|(name, min)| is_long(a, name, *min))
            {
                return Ok(Some("protected-push"));
            }
            if is_long(a, "--stdin", 5) {
                found = Some("dynamic-refspec");
            }
            if matches!(
                a.as_str(),
                "-o" | "--push-option"
                    | "--repo"
                    | "--receive-pack"
                    | "--exec"
                    | "--recurse-submodules"
                    | "--remote"
            ) {
                it.next().ok_or(Invalid)?;
            }
        } else if !a.is_empty() {
            refs.push(a.as_str());
        }
    }
    *unqualified |= refs.len() <= 1;
    for spec in refs.into_iter().skip(1) {
        let target = normalize_ref(spec);
        found = strongest([found, check_ref(target, protected, "protected-push")]);
        *unqualified |= matches!(target, "" | "@" | "HEAD") || target.contains('*');
    }
    Ok(found)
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
        if options && a == "--" {
            options = false;
            continue;
        }
        if options && a.starts_with('-') && a.len() > 1 {
            if matches!(
                a.as_str(),
                "--set-upstream-to" | "--format" | "--sort" | "--points-at"
            ) {
                it.next();
                continue;
            }
            if matches!(
                a.as_str(),
                "--contains" | "--no-contains" | "--merged" | "--no-merged"
            ) {
                it.next_if(|n| !n.starts_with('-'));
                continue;
            }
            if a.starts_with("--") {
                delete |= is_long(a, "--delete", 3);
                force |= is_long(a, "--force", 4);
                rename |= is_long(a, "--move", 4);
                copy |= is_long(a, "--copy", 5);
            } else {
                // The value of `-u` may be attached, and its letters are not options.
                let letters = match short_value(a, "u") {
                    Some((_, upstream)) => {
                        if upstream.is_empty() {
                            it.next();
                        }
                        &a[..a.len() - upstream.len()]
                    }
                    None => a,
                };
                delete |= letters.contains(['d', 'D']);
                force |= letters.contains('f');
                rename |= letters.contains(['m', 'M']);
                copy |= letters.contains(['c', 'C']);
            }
        } else if !a.is_empty() {
            operands.push(normalize_ref(a));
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
    if rename && operands.len() == 1 && !current.is_empty() && protected(current) {
        return Some("protected-branch");
    }
    strongest(
        targets
            .iter()
            .map(|target| check_ref(target, protected, "protected-branch")),
    )
}

fn check_update_ref(
    args: &[String],
    protected: &dyn Fn(&str) -> bool,
    current: &str,
) -> Option<&'static str> {
    let mut it = args.iter();
    let mut options = true;
    let mut target = None;
    let mut deref = true;
    while let Some(a) = it.next() {
        if options && a == "--" {
            options = false;
        } else if options && a.starts_with('-') && a.len() > 1 {
            if is_long(a, "--stdin", 3) {
                return Some("dynamic-refspec");
            }
            deref &= !is_long(a, "--no-deref", 6);
            if short_value(a, "m").is_some_and(|(_, value)| value.is_empty()) {
                it.next();
            }
        } else if !a.is_empty() {
            target = target.or(Some(normalize_ref(a)));
        }
    }
    let target = target?;
    if target == "@" || target.eq_ignore_ascii_case("HEAD") {
        // `HEAD` is written through to the branch that is checked out.
        return (deref && protected(current)).then_some("protected-branch");
    }
    check_ref(target, protected, "protected-branch")
}

/// Refspecs of `git fetch` and `git pull` that write a local branch.
fn check_fetch(args: &[String], protected: &dyn Fn(&str) -> bool) -> Option<&'static str> {
    let mut positionals = Vec::new();
    let mut from_stdin = None;
    let mut options = true;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if options && a == "--" {
            options = false;
            continue;
        }
        if options && a.starts_with('-') && a.len() > 1 {
            if is_long(a, "--stdin", 5) {
                from_stdin = Some("dynamic-refspec");
            }
            if matches!(
                a.as_str(),
                "-j" | "--jobs"
                    | "-o"
                    | "-s"
                    | "-X"
                    | "--strategy"
                    | "--strategy-option"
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
        if !a.is_empty() {
            positionals.push(a.as_str());
        }
    }
    let refs = positionals
        .into_iter()
        .skip(1)
        .filter(|spec| spec.contains(':'))
        .map(|spec| check_ref(normalize_ref(spec), protected, "protected-push"));
    strongest(std::iter::once(from_stdin).chain(refs))
}

fn check_subtree(
    args: &[String],
    protected: &dyn Fn(&str) -> bool,
    unqualified: &mut bool,
) -> Checked<Option<&'static str>> {
    let Some((sub, rest)) = args.split_first() else {
        return Ok(None);
    };
    if !sub.eq_ignore_ascii_case("push") {
        return Ok(None);
    }
    let mut filtered = Vec::new();
    let mut it = rest.iter();
    let mut options = true;
    while let Some(a) = it.next() {
        if options && a == "--" {
            options = false;
            continue;
        }
        if options && a.starts_with('-') && a.len() > 1 {
            if matches!(
                a.as_str(),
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

/// `git worktree add -B NAME` resets a branch.
fn check_worktree(args: &[String], protected: &dyn Fn(&str) -> bool) -> Option<&'static str> {
    let (sub, rest) = args.split_first()?;
    if !sub.eq_ignore_ascii_case("add") {
        return None;
    }
    let mut it = rest.iter().take_while(|a| *a != "--");
    while let Some(a) = it.next() {
        match short_value(a, "bB") {
            Some(('B', attached)) => {
                let name = Some(attached).filter(|v| !v.is_empty());
                let name = name.or_else(|| it.next().map(String::as_str))?;
                return check_ref(normalize_ref(name), protected, "protected-branch");
            }
            Some((_, "")) => {
                it.next();
            }
            _ => {}
        }
    }
    None
}

/// The branch that `git checkout` or `git switch` makes current.
struct Checkout<'a> {
    branch: Option<&'a str>,
    /// The branch is created or reset even if it exists.
    forced: bool,
}

fn parse_checkout<'a>(verb: &str, args: &'a [String]) -> Checkout<'a> {
    let switch = verb == "switch";
    let mut operand = None;
    let mut paths = false;
    let mut track = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--" {
            if it.next().is_some() {
                // The words after `--` are paths, so the branch does not change.
                operand = None;
            }
            break;
        }
        if !a.starts_with('-') || a == "-" {
            // `git checkout main file` restores a path. An expansion may be no operand at all.
            paths |= !switch && operand.is_some() && !may_expand_to_nothing(a);
            operand = operand.or(Some(a.as_str()));
            continue;
        }
        let attached = a.split_once('=').map(|(_, value)| value);
        let forced = if a.starts_with("--") {
            let creates = switch && is_long(a, "--create", 4);
            // `--force` alone is a different option.
            let forces = switch && is_long(a, "--force-create", 8);
            if !creates && !forces && !is_long(a, "--orphan", 4) {
                track = is_long(a, "--track", 4) || (track && !is_long(a, "--no-track", 6));
                if attached.is_none() && is_long(a, "--conflict", 5) {
                    it.next();
                }
                continue;
            }
            forces
        } else {
            match short_value(a, if switch { "cC" } else { "bB" }) {
                Some((letter, value)) => {
                    let branch = Some(value).filter(|v| !v.is_empty());
                    return Checkout {
                        branch: branch.or_else(|| it.next().map(String::as_str)),
                        forced: letter.is_ascii_uppercase(),
                    };
                }
                None => {
                    track |= a.contains('t');
                    continue;
                }
            }
        };
        return Checkout {
            branch: attached.or_else(|| it.next().map(String::as_str)),
            forced,
        };
    }
    let mut branch = operand.filter(|_| !paths);
    if track {
        // The new branch takes its name from the remote one, without the remote.
        branch = branch.map(|name| {
            let name = name.strip_prefix("refs/").unwrap_or(name);
            let name = name.strip_prefix("remotes/").unwrap_or(name);
            name.split_once('/').map_or(name, |(_, branch)| branch)
        });
    }
    Checkout {
        branch,
        forced: false,
    }
}

/// Refspecs set for one command with `-c remote.NAME.push=...`.
fn check_config(
    verb: &str,
    configs: &[(&str, Option<&str>)],
    protected: &dyn Fn(&str) -> bool,
) -> Option<&'static str> {
    let kind = match verb {
        "push" => "push",
        "fetch" | "pull" => "fetch",
        _ => return None,
    };
    strongest(configs.iter().map(|(key, value)| {
        let key = key.to_ascii_lowercase();
        if key == "push.default" && kind == "push" {
            return (*value != Some("nothing")).then_some("dynamic-refspec");
        }
        let setting = key.strip_prefix("remote.")?.rsplit('.').next()?.to_owned();
        if setting == "mirror" && kind == "push" {
            return Some("protected-push");
        }
        if setting != kind {
            return None;
        }
        let Some(spec) = value else {
            return Some("dynamic-refspec");
        };
        if kind == "fetch" && !spec.contains(':') {
            return None;
        }
        check_ref(normalize_ref(spec), protected, "protected-push")
    }))
}

pub(super) fn check_git_invocation(
    mut args: &[String],
    protected: &dyn Fn(&str) -> bool,
    current: &mut String,
    unqualified: &mut bool,
) -> Checked<Option<&'static str>> {
    // Settings given for this command. `None` stands for a value read from the environment.
    let mut configs: Vec<(&str, Option<&str>)> = Vec::new();
    let mut alias = None;
    let mut repo_branch = None;
    while let Some((a, tail)) = args.split_first() {
        if a.is_empty() {
            args = tail;
            continue;
        }
        if a.eq_ignore_ascii_case("for-each-repo") {
            // Inspect the expanded argv in place. A switch in another repository
            // must not change the branch tracked for subsequent shell commands.
            repo_branch.get_or_insert_with(|| current.clone());
            args = git_commands::repeated(tail);
            continue;
        }
        if !a.starts_with('-') {
            break;
        }
        let next = tail.first().map(String::as_str);
        let config = match a.as_str() {
            "-c" => next.map(|v| (v, false)),
            "--config-env" => next.map(|v| (v, true)),
            _ => a
                .strip_prefix("--config-env=")
                .map(|v| (v, true))
                .or_else(|| a.strip_prefix("-c").map(|v| (v, false))),
        };
        if let Some((setting, from_env)) = config {
            let (key, value) = setting
                .split_once('=')
                .map_or((setting, ""), |(key, value)| (key, value));
            if key.to_ascii_lowercase().starts_with("alias.") {
                alias = Some("dynamic-git-alias");
            }
            configs.push((key, (!from_env).then_some(value)));
        }
        args = if global_option_takes_value(a) {
            tail.get(1..).ok_or(Invalid)?
        } else {
            tail
        };
    }
    let Some((verb, rest)) = args.split_first() else {
        return Ok(alias);
    };
    if verb.contains(['$', '{', '*', '?', '[']) {
        return Ok(Some("dynamic-git-verb"));
    }
    let verb = verb.to_ascii_lowercase();
    let config = check_config(&verb, &configs, protected);
    let current = repo_branch.as_mut().unwrap_or(current);
    let rule = check_verb(&verb, rest, protected, current, unqualified)?;
    Ok(strongest([config, rule, alias]))
}

fn check_verb(
    verb: &str,
    rest: &[String],
    protected: &dyn Fn(&str) -> bool,
    current: &mut String,
    unqualified: &mut bool,
) -> Checked<Option<&'static str>> {
    match verb {
        "push" | "send-pack" => check_push(rest, protected, unqualified),
        "branch" => Ok(check_branch(rest, protected, current)),
        "update-ref" => Ok(check_update_ref(rest, protected, current)),
        "fetch" | "pull" => Ok(check_fetch(rest, protected)),
        "subtree" => check_subtree(rest, protected, unqualified),
        "worktree" => Ok(check_worktree(rest, protected)),
        "config" if git_commands::sets_alias(rest) => Ok(Some("dynamic-git-alias")),
        "symbolic-ref" => Ok(git_commands::check_symbolic_ref(rest, protected, current)),
        "commit" if protected(current) => Ok(Some("protected-commit")),
        "merge" | "cherry-pick" | "revert" | "am" | "rebase" | "reset" => {
            Ok(git_commands::check_history(verb, rest, protected, current))
        }
        "checkout" | "switch" => {
            let target = parse_checkout(verb, rest);
            let Some(branch) = target.branch else {
                return Ok(None);
            };
            if target.forced {
                let branch = normalize_ref(branch);
                if let Some(rule) = check_ref(branch, protected, "protected-branch") {
                    return Ok(Some(rule));
                }
                branch.clone_into(current);
            } else {
                branch.clone_into(current);
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}
