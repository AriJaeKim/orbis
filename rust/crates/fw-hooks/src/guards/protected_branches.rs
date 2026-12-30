//! Inspect literal command text without opening a repository or executing a shell.
#![forbid(unsafe_code)]
use super::{
    deobfuscate, envelope, git_branches, git_commands,
    held_commands::{self, Held},
    lex_words, ps_computed, ps_objects, ps_parens, ps_text,
    redirects::{self, plain},
    shell::Finding,
    text_readings, tool_commands, unicode,
    wrappers::{self, is_command_carrier, shell_command, wrapper_args},
    Checked, Failure,
    Failure::Invalid,
    ALLOW, BRANCHES,
};
use serde_json::Value;

struct Guard<'a> {
    opts: &'a Value,
    current: String,
    unqualified: bool,
    /// The command redefines names, so nested heredoc bodies stay visible.
    shadowed: bool,
    /// The commands that variables hold.
    held: Held,
}

/// Weaker results are kept until every statement was read, so that a deny outranks them.
#[derive(Default)]
struct Pending {
    ask: Option<&'static str>,
    invalid: bool,
    budget: bool,
}

impl Pending {
    /// Returns a rule that decides the command now.
    fn add(&mut self, result: Checked<Option<&'static str>>) -> Option<&'static str> {
        match result {
            Ok(Some(rule)) if git_branches::is_ask_rule(rule) => {
                self.ask.get_or_insert(rule);
                None
            }
            Ok(rule) => rule,
            Err(Invalid) => {
                self.invalid = true;
                None
            }
            Err(Failure::ParserBudgetExceeded) => {
                self.budget = true;
                None
            }
        }
    }

    /// Expand braces. A range over the limit is kept as written and reported at the end.
    fn expand(&mut self, words: &[String]) -> Vec<String> {
        super::command_context::expand(words).unwrap_or_else(|_| {
            self.budget = true;
            words.to_vec()
        })
    }
}

impl Guard<'_> {
    fn inspect_words(
        &mut self,
        words: &[String],
        depth: usize,
        ps: bool,
    ) -> Checked<Option<&'static str>> {
        let mut args = words;
        let dashed: Vec<String>;
        // An unknown command whose arguments name Git, seen before the command was found.
        let mut unresolved = false;
        // The rule for a command that a variable can hold. A known command outranks it.
        let mut held = None;
        while let Some((program, tail)) = args.split_first() {
            args = tail;
            if redirects::is_operator(program) {
                args = &[];
                break;
            }
            let exe = program
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(program)
                .to_ascii_lowercase();
            if let Some(verb) = git_branches::dashed_verb(&exe) {
                dashed = std::iter::once(verb.to_owned())
                    .chain(args.iter().cloned())
                    .collect();
                args = &dashed;
                break;
            }
            if program.contains('$') && !held_commands::is_assignment(program, ps) {
                match self.inspect_held(program, args, depth, ps) {
                    Ok(Some(rule)) if git_branches::is_ask_rule(rule) => held = Some(rule),
                    Ok(None) => {}
                    Err(Invalid) => unresolved = true,
                    decided => return decided,
                }
            }
            match exe.as_str() {
                "git" | "git.exe" => break,
                e if wrappers::is_shell_keyword(e) || wrappers::returns(e, args) => continue,
                // `for name do command` loops over the arguments of the script.
                "for" | "select" if args.get(1).is_some_and(|word| word == "do") => {
                    args = &args[2..];
                    continue;
                }
                e if is_command_carrier(e, args) => {
                    let command = shell_command(e, args)?;
                    if let Some(rule) = self.inspect(&command, depth + 1, false)? {
                        return Ok(Some(rule));
                    }
                }
                e if wrappers::is_wrapper(e) => {
                    args = wrapper_args(e, args)?;
                    continue;
                }
                "wsl.exe" => {
                    args = wrapper_args(&exe, args)?;
                    continue;
                }
                "sh" | "bash" | "dash" | "zsh" | "ksh" | "su" | "fish" | "ash" | "tcsh" | "csh"
                | "send-keys" | "iex" | "invoke-expression" | "watch" | "trap" | "tmux"
                | "script" | "su.exe" | "cmd" | "cmd.exe" | "powershell" | "powershell.exe"
                | "pwsh" | "pwsh.exe" | "start-process" | "saps" | "eval" | "forfiles" => {
                    let command = shell_command(&exe, args)?;
                    if let Some(paths) = exe
                        .starts_with("cmd")
                        .then(|| super::windows_hardline::cmd_literal_paths(&command))
                        .flatten()
                    {
                        // Text that does not parse is reported for the original below.
                        match self.inspect(&paths, depth + 1, false) {
                            Ok(Some(rule)) if !git_branches::is_ask_rule(rule) => {
                                return Ok(Some(rule));
                            }
                            _ => {}
                        }
                    }
                    if let Some(rule) = self.inspect(
                        &command,
                        depth + 1,
                        matches!(
                            exe.as_str(),
                            "pwsh"
                                | "powershell"
                                | "pwsh.exe"
                                | "powershell.exe"
                                | "iex"
                                | "invoke-expression"
                        ),
                    )? {
                        return Ok(Some(rule));
                    }
                    // `bash -s git push` gives a command to the script that it reads.
                    let reads =
                        |a: &String| a.starts_with('-') && !a.starts_with("--") && a.contains('s');
                    if plain(args)
                        .first()
                        .is_some_and(|a| reads(a) && !a.contains('c'))
                        && super::fetch_exec::is_shell_sink(&exe)
                        && plain(args).iter().any(|a| git_branches::is_git_program(a))
                    {
                        return Err(Invalid);
                    }
                }
                e if super::tmux::is_send_keys(e) => {
                    let command = shell_command(e, args)?;
                    if let Some(rule) = self.inspect(&command, depth + 1, false)? {
                        return Ok(Some(rule));
                    }
                }
                _ if program.split_once('=').is_some_and(|(k, _)| {
                    !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                }) =>
                {
                    continue;
                }
                e if !tool_commands::carried(e, plain(args)).is_empty() => {
                    for command in tool_commands::carried(e, plain(args)) {
                        if let Some(rule) = self.inspect(&command, depth + 1, false)? {
                            return Ok(Some(rule));
                        }
                    }
                    if args.iter().any(|a| git_branches::mentions_git(a)) {
                        return Err(Invalid);
                    }
                }
                _ if (program.contains(['$', '{'])
                    || super::command_policy::is_glob_program(program, ps))
                    && git_branches::runs_write_verb(plain(args)) =>
                {
                    return Ok(Some("dynamic-git-command"));
                }
                _ if wrappers::may_expand_to_nothing(program) && !args.is_empty() => {
                    unresolved |= args.iter().any(|a| git_branches::mentions_git(a))
                        && !args
                            .iter()
                            .find(|a| !wrappers::may_expand_to_nothing(a))
                            .is_some_and(|a| git_branches::is_git_program(a));
                    continue;
                }
                "echo" | "printf" | "grep" | "rg" | "cat" => {}
                _ if args.iter().any(|a| git_branches::mentions_git(a)) => {
                    return Err(Invalid);
                }
                _ => {}
            }
            args = &[];
        }
        let opts = self.opts;
        let protected = |name: &str| {
            opts["branches"].as_array().is_some_and(|a| {
                a.iter()
                    .any(|v| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case(name)))
            })
        };
        // PowerShell gives the elements of `@name` as arguments.
        let splats = |word: &String| {
            let name = word.strip_prefix('@').unwrap_or("");
            name.starts_with(|c: char| c == '_' || c.is_ascii_alphabetic())
        };
        if ps && plain(args).iter().any(splats) {
            return Ok(Some("dynamic-git-verb"));
        }
        // Commands such as those of `git submodule foreach` start on the current branch.
        for command in git_commands::carried("git", plain(args)) {
            let current = self.current.clone();
            let rule = self.inspect(&command, depth + 1, false);
            self.current = current;
            if let Some(rule) = rule? {
                return Ok(Some(rule));
            }
        }
        let found = git_branches::check_git_invocation(
            plain(args),
            &protected,
            &mut self.current,
            &mut self.unqualified,
        )?;
        let found = found.or(held);
        if found.is_none() && unresolved {
            return Err(Invalid);
        }
        Ok(found)
    }

    /// Inspect the commands that a program word such as `$x` can stand for.
    fn inspect_held(
        &mut self,
        program: &str,
        args: &[String],
        depth: usize,
        ps: bool,
    ) -> Checked<Option<&'static str>> {
        let (commands, unnamed, several) = self.held.commands(program, args);
        let mut found = unnamed.then_some("dynamic-git-command");
        for command in &commands {
            match self.inspect(command, depth + 1, ps)? {
                Some(rule) if !several => return Ok(Some(rule)),
                Some(_) => found = Some("dynamic-git-command"),
                None => {}
            }
        }
        Ok(found)
    }

    fn inspect(&mut self, text: &str, depth: usize, ps: bool) -> Checked<Option<&'static str>> {
        if depth > 3 {
            return Err(Invalid);
        }
        let text_owned;
        let text = if ps {
            text_owned = ps_text::strip_block_comments(text);
            &*text_owned
        } else if depth > 0 {
            text_owned = super::heredoc::mask_nested_heredoc_bodies(text, self.shadowed)?;
            &*text_owned
        } else {
            text
        };
        let entry_current = self.current.clone();
        let mut pending = Pending::default();
        if text.contains('$') {
            // The input of a shell below can use a variable that a later line assigns.
            let kept = text.contains(['|', '>']);
            for words in super::shell::split_dialect(text, ps).unwrap_or_default() {
                self.held.record(&words, ps, kept);
            }
            if !ps {
                self.held.record_printed(text);
            }
        }
        let exposed = lex_words::expose_param_hashes(text, ps).unwrap_or_else(|_| {
            pending.budget = true;
            None
        });
        let flattened = ps.then(|| ps_parens::flatten(text)).flatten();
        let stripped = ps.then(|| ps_text::strip_glued_comments(text)).flatten();
        let variants = exposed.into_iter().chain(flattened).chain(stripped);
        let (nested, truncated) = text_readings::nested(text, depth, ps);
        pending.budget |= truncated;
        for (variant, depth) in variants.map(|text| (text, depth)).chain(nested) {
            let mut sub_guard = self.nested(&entry_current);
            let result = sub_guard.inspect(&variant, depth, ps);
            self.unqualified |= sub_guard.unqualified;
            if let Some(rule) = pending.add(result) {
                return Ok(Some(rule));
            }
        }
        let mut sub_budget = deobfuscate::ScanBudget::default();
        for sub in deobfuscate::extract_double_quoted_substitutions(text, ps, &mut sub_budget)? {
            let result = self.inspect(&sub, depth + 1, ps);
            if let Some(rule) = pending.add(result) {
                return Ok(Some(rule));
            }
        }
        if !ps {
            for hidden in super::heredoc::hidden_commands(text, &mut sub_budget)? {
                let mut sub_guard = self.nested(&entry_current);
                let result = sub_guard.inspect(&hidden, depth + 1, ps);
                self.unqualified |= sub_guard.unqualified;
                if let Some(rule) = pending.add(result) {
                    return Ok(Some(rule));
                }
            }
        }
        let (bodies, finding) = super::pipelines::stdin_commands(text, ps, &None);
        match finding {
            Some(Finding::ParserBudgetExceeded) => pending.budget = true,
            // A shell runs input that could not be read.
            other => pending.invalid |= other.is_some(),
        }
        for body in bodies {
            if ps {
                // `sh` may read it instead of PowerShell, whose reading decides the review.
                let mut sub_guard = self.nested(&entry_current);
                if let Ok(found) = sub_guard.inspect(&body, depth + 1, false) {
                    if let Some(rule) = pending.add(Ok(found)) {
                        return Ok(Some(rule));
                    }
                }
            }
            let result = self.inspect(&body, depth + 1, ps);
            if let Some(rule) = pending.add(result) {
                return Ok(Some(rule));
            }
        }
        let unknown = || ps_computed::runs_unknown(text) || ps_objects::commands(text).1;
        if ps && (unknown() || ps_computed::group_writes(text)) {
            pending.ask.get_or_insert("dynamic-git-command");
        }
        for raw_words in super::shell::split_dialect(text, ps)? {
            if git_commands::sets_alias_variable(&raw_words) {
                pending.ask.get_or_insert("dynamic-git-alias");
            }
            let before_cmd = self.current.clone();
            for words in super::command_context::readings(raw_words.clone(), &mut pending.budget) {
                self.current.clone_from(&before_cmd);
                let result = self.inspect_words(&words, depth, ps);
                if let Some(rule) = pending.add(result) {
                    return Ok(Some(rule));
                }
            }
            if raw_words.len() > 1 && raw_words[0].contains('{') {
                let first_choices = pending.expand(&raw_words[..1]);
                if first_choices.len() > 1 {
                    let rest_expanded = pending.expand(&raw_words[1..]);
                    let mut seen_first = std::collections::HashSet::new();
                    let after_primary = self.current.clone();
                    for choice in first_choices {
                        if !seen_first.insert(choice.clone()) {
                            continue;
                        }
                        self.current.clone_from(&before_cmd);
                        let mut alt = Vec::with_capacity(1 + rest_expanded.len());
                        alt.push(choice);
                        alt.extend(rest_expanded.iter().cloned());
                        let result = self.inspect_words(&alt, depth, ps);
                        if let Some(rule) = pending.add(result) {
                            return Ok(Some(rule));
                        }
                    }
                    self.current = after_primary;
                }
            }
        }
        if text.contains("$(") || (!ps && text.contains('`')) {
            let collapsed = git_branches::collapse_subst_placeholders(text, ps);
            if collapsed != text {
                let mut sub_guard = self.nested(&entry_current);
                for words in super::shell::split_dialect(&collapsed, ps)? {
                    let result = sub_guard.inspect_words(&words, depth, ps);
                    if let Some(rule) = pending.add(result) {
                        return Ok(Some(rule));
                    }
                }
                self.unqualified |= sub_guard.unqualified;
            }
        }
        if pending.ask.is_none() && pending.budget {
            return Err(Failure::ParserBudgetExceeded);
        }
        if pending.ask.is_none() && pending.invalid {
            return Err(Invalid);
        }
        Ok(pending.ask)
    }

    /// A guard for text that runs in a subshell started from this command.
    fn nested(&self, current: &str) -> Self {
        Self {
            opts: self.opts,
            current: current.to_owned(),
            unqualified: false,
            shadowed: self.shadowed,
            held: self.held.clone(),
        }
    }
}

/// The strictest decision for the text and its other readings.
pub(super) fn evaluate(text: &str, opts: &Value, ps: bool) -> Checked<String> {
    let mut found = evaluate_text(text, opts, ps);
    let denies = |decision: &Checked<String>| matches!(decision, Ok(raw) if raw.contains(r#""permissionDecision": "deny""#));
    if denies(&found) {
        return found;
    }
    let readings = text_readings::others(text, ps);
    let allowed = matches!(&found, Ok(raw) if raw == ALLOW);
    if readings.truncated && allowed && git_branches::needs_branch_inspection(text) {
        found = Err(Failure::ParserBudgetExceeded);
    }
    for reading in readings.texts {
        if denies(&found) {
            break;
        }
        let other = evaluate_text(&reading, opts, ps);
        let allowed = matches!(&found, Ok(raw) if raw == ALLOW);
        if allowed || denies(&other) {
            found = other;
        }
    }
    if denies(&found) {
        return found;
    }
    // A quoted heredoc can contain prose that looks like a push. Only inspect
    // executable text, and keep the policy parser's verdict on ambiguous delimiters.
    let masked = super::heredoc::mask_inert_heredoc_bodies(text)?;
    if text.contains("<<") && found.is_err() {
        return found;
    }
    let joined = text_readings::collapse_line_continuations(&masked);
    let literal = super::literal::protected_branches::evaluate(&joined, opts);
    if denies(&literal) {
        return literal;
    }
    if !matches!(&found, Ok(raw) if raw == ALLOW) {
        return found;
    }
    // A brace can look like the end of a push. Recheck the expanded words
    // because only the literal reader follows git for-each-repo subcommands.
    if let Some(expanded) = expanded_brace_args(&joined) {
        let resolved = super::literal::protected_branches::evaluate(&expanded, opts);
        // Keep the policy verdict for a static pipeline the literal reader
        // cannot parse in either form.
        if matches!(
            (&literal, &resolved),
            (Err(Failure::Invalid), Err(Failure::Invalid))
        ) {
            return found;
        }
        if matches!(&literal, Ok(raw) if raw == ALLOW || raw.ends_with(":unqualified-push]\"}}\n"))
            || matches!(literal, Err(Failure::Invalid))
            || denies(&resolved)
        {
            return resolved;
        }
    }
    match &literal {
        Err(Failure::Invalid) if resolved_static_args(&joined) || inert_substitution(&joined) => {
            found
        }
        _ => literal,
    }
}

fn plain_arg_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || " -_./'=".contains(c)
}

fn resolved_static_args(text: &str) -> bool {
    if text.chars().all(plain_arg_char) {
        return true;
    }
    // An empty expansion in command position can expose a read-only Git command.
    if let Some(rest) = text.strip_prefix('$') {
        if let Some((var, tail)) = rest.split_once(' ') {
            if !var.is_empty()
                && var.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && tail.chars().all(plain_arg_char)
                && !tail.split_whitespace().any(git_branches::is_git_write_verb)
            {
                return true;
            }
        }
    }
    false
}

fn expanded_brace_args(text: &str) -> Option<String> {
    if !text.contains('{')
        || !text
            .chars()
            .all(|c| plain_arg_char(c) || "{,}|".contains(c))
    {
        return None;
    }
    // Keep enclosing script quotes out of the final brace word. Otherwise
    // expansion duplicates the closing quote on every alternative.
    let (prefix, text, suffix) = match text.split_once('\'') {
        Some((before, rest)) if before.ends_with(' ') && rest.contains(' ') => {
            let (script, after) = rest.split_once('\'')?;
            if !script.contains('{') || after.contains('\'') {
                return None;
            }
            (format!("{before}'"), script, format!("'{after}"))
        }
        _ => (String::new(), text, String::new()),
    };
    let words: Vec<_> = text.split_whitespace().map(String::from).collect();
    let expanded = super::brace_expand::expand(&words).ok()?;
    (expanded != words && expanded.iter().all(|w| !w.contains(['{', '}', ','])))
        .then(|| format!("{prefix}{}{suffix}", expanded.join(" ")))
}

// In Bash a closing parenthesis may immediately follow a quoted delimiter.
// The policy reader checks the nested command and alternate document endings.
fn inert_substitution(text: &str) -> bool {
    let Some((prefix, _)) = text.split_once("<<") else {
        return false;
    };
    let Some(outer) = prefix.trim_end().strip_suffix("\"$(cat") else {
        return false;
    };
    if !outer
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || " -_/.".contains(c))
    {
        return false;
    }
    let Some(op) = super::heredoc::parse_heredoc_operator(text, prefix.len()) else {
        return false;
    };
    op.quoted
        && text[op.end..].starts_with('\n')
        && text.ends_with(&format!("\n{})\"", op.delimiter))
}

fn evaluate_text(text: &str, opts: &Value, ps: bool) -> Checked<String> {
    let invisible = unicode::has_invisible_or_bidi(text);
    let masked = super::heredoc::mask_inert_heredoc_bodies(text)?;
    let mut deobf = deobfuscate::deobfuscated_variants(&masked, ps)?;
    if ps || masked.contains(['^', '`']) {
        let win_var = super::command_context::windows_variant(&masked);
        if win_var != masked && !deobf.contains(&win_var) {
            deobf.push(win_var);
        }
    }
    if !masked.contains('\0')
        && !invisible
        && !git_branches::needs_branch_inspection(&masked)
        && !deobf
            .iter()
            .any(|v| git_branches::needs_branch_inspection(v))
    {
        return Ok(ALLOW.into());
    }
    let shadowed = super::heredoc::redefines_commands(text)?;
    let message = opts["message"].as_str().unwrap_or("");
    let configured_action = opts["action"].as_str().ok_or(Invalid)?;
    if masked.contains('\0') {
        for sep in ["", " "] {
            let mut guard = Guard {
                opts,
                current: String::new(),
                unqualified: false,
                shadowed,
                held: Held::default(),
            };
            if let (Ok(Some(rule)), "deny") = (
                guard.inspect(&masked.replace('\0', sep), 0, ps),
                configured_action,
            ) {
                return Ok(envelope(BRANCHES, "deny", rule, message));
            }
        }
        return Err(Invalid);
    }
    let mut unqualified = false;
    let mut saw_invalid = false;
    let mut saw_budget = false;
    let mut ask_rule: Option<&'static str> = None;
    for candidate in std::iter::once(masked.as_str()).chain(deobf.iter().map(String::as_str)) {
        if !git_branches::needs_branch_inspection(candidate) {
            continue;
        }
        let mut guard = Guard {
            opts,
            current: String::new(),
            unqualified: false,
            shadowed,
            held: Held::default(),
        };
        match guard.inspect(candidate, 0, ps) {
            Ok(Some(rule)) if git_branches::is_ask_rule(rule) => {
                ask_rule.get_or_insert(rule);
            }
            Ok(Some(rule)) => return Ok(envelope(BRANCHES, configured_action, rule, message)),
            Ok(None) => unqualified |= guard.unqualified,
            Err(Failure::ParserBudgetExceeded) => saw_budget = true,
            Err(Invalid) => saw_invalid = true,
        }
    }
    if let Some(rule) = ask_rule {
        return Ok(envelope(BRANCHES, "ask", rule, message));
    }
    if saw_budget {
        return Err(Failure::ParserBudgetExceeded);
    }
    if saw_invalid {
        return Err(Invalid);
    }
    if invisible {
        return Ok(envelope(
            BRANCHES,
            "ask",
            "invisible-control",
            "Hidden Unicode control in shell input.",
        ));
    }
    let action = opts["unqualified_push"].as_str().ok_or(Invalid)?;
    if unqualified && action != "allow" {
        return Ok(envelope(BRANCHES, action, "unqualified-push", message));
    }
    Ok(ALLOW.into())
}
