//! Inspect literal command text without opening a repository or executing a shell.
#![forbid(unsafe_code)]
use super::{deobfuscate, envelope, unicode, Checked, Failure::Invalid, ALLOW, BRANCHES};
use serde_json::Value;

struct Guard<'a> {
    opts: &'a Value,
    current: String,
    unqualified: bool,
}

pub(super) fn is_lookup_only(launcher: &str, opt: &str) -> bool {
    match launcher {
        "command" => {
            opt.starts_with('-') && !opt.starts_with("--") && opt[1..].contains(['v', 'V'])
        }
        "sudo" => {
            matches!(opt, "--list" | "--validate" | "--remove-timestamp")
                || (opt.starts_with('-')
                    && !opt.starts_with("--")
                    && opt[1..].contains(['l', 'v', 'K'])
                    && !matches!(opt.as_bytes().get(1), Some(b'p' | b'u' | b'g')))
        }
        _ => false,
    }
}

type Options = (&'static [&'static str], &'static [&'static str]);

/// Shared flag and value-taking option tables for guards and pipeline stages.
pub(super) fn wrapper_options(exe: &str) -> Options {
    match exe {
        "env" => (
            &["-i", "--ignore-environment"],
            &["-u", "-C", "-a", "--unset", "--chdir", "--argv0"],
        ),
        "time" => (&["-p"], &["-f", "-o", "--format", "--output"]),
        "sudo" => (
            &["-n", "-E", "-H", "-S", "-k"],
            &[
                "-u",
                "-g",
                "-p",
                "-U",
                "-C",
                "-D",
                "-h",
                "-R",
                "-r",
                "-t",
                "-T",
                "--prompt",
                "--user",
                "--group",
                "--other-user",
                "--close-from",
                "--chdir",
                "--host",
                "--role",
                "--type",
                "--command-timeout",
                "--chroot",
            ],
        ),
        "doas" => (&["-n", "-s"], &["-u", "-C"]),
        "ionice" => (
            &["-t"],
            &["-c", "-n", "-p", "-P", "-u", "--class", "--classdata"],
        ),
        "stdbuf" => (&[], &["-i", "-o", "-e", "--input", "--output", "--error"]),
        "flock" => (
            &["-n", "-s", "-x", "-o", "-F", "--nonblock", "--exclusive"],
            &["-w", "--timeout", "-E"],
        ),
        "prlimit" => (&["--verbose"], &["-p", "--pid"]),
        "command" => (&["-p"], &[]),
        "exec" => (&["-c", "-l"], &["-a"]),
        "nice" => (&[], &["-n", "--adjustment"]),
        "timeout" => (
            &["--foreground", "--preserve-status"],
            &["-s", "--signal", "-k", "--kill-after"],
        ),
        "xargs" => (
            &["-0", "-r", "-t", "--null", "--no-run-if-empty"],
            &[
                "-n",
                "-P",
                "-I",
                "-d",
                "--max-args",
                "--max-procs",
                "--delimiter",
            ],
        ),
        "wsl" | "wsl.exe" => (
            &["-e", "--exec"],
            &["-d", "--distribution", "-u", "--user", "--cd"],
        ),
        _ => (&[], &[]),
    }
}

pub(super) fn wrapper_args<'a>(exe: &str, mut args: &'a [String]) -> Checked<&'a [String]> {
    let (flags, values) = wrapper_options(exe);
    while let Some((arg, tail)) = args.split_first() {
        if arg == "--" {
            args = tail;
            break;
        }
        if is_lookup_only(exe, arg) {
            return Ok(&[]);
        }
        if flags.contains(&arg.as_str())
            || (exe == "env" && !arg.starts_with('-') && arg.contains('='))
        {
            args = tail;
        } else if values.contains(&arg.as_str()) {
            args = tail.get(1..).ok_or(Invalid)?;
        } else if (exe == "prlimit" && arg.starts_with("--") && arg.contains('='))
            || values.iter().any(|v| {
                arg.strip_prefix(v).is_some_and(|suffix| {
                    !suffix.is_empty() && (v.len() == 2 || suffix.starts_with('='))
                })
            })
        {
            args = tail;
        } else if arg.starts_with('-') {
            return Err(Invalid);
        } else {
            break;
        }
    }
    if matches!(exe, "timeout" | "flock") {
        return args.get(1..).ok_or(Invalid);
    }
    Ok(args)
}

pub(super) fn shell_command(exe: &str, args: &[String]) -> Checked<String> {
    if exe == "eval" {
        return Ok(args.join(" "));
    }
    if matches!(exe, "sh" | "bash" | "dash" | "zsh" | "ksh") {
        let mut it = args.iter();
        let mut here_string = None;
        while let Some(option) = it.next() {
            match option.as_str() {
                "-o" | "+o" | "-O" | "+O" | "--rcfile" | "--init-file" => {
                    it.next().ok_or(Invalid)?;
                }
                "--" => break,
                "<<<" => here_string = Some(it.next().ok_or(Invalid)?.clone()),
                arg if arg.starts_with("<<<") => here_string = Some(arg[3..].to_owned()),
                flag if flag.starts_with('-') && !flag.starts_with("--") && flag.contains('c') => {
                    let mut body = it.next().ok_or(Invalid)?;
                    if body == "--" {
                        body = it.next().ok_or(Invalid)?;
                    }
                    return Ok(body.clone());
                }
                flag if flag.starts_with(['-', '+']) => {}
                _ => break,
            }
        }
        return Ok(here_string.unwrap_or_default());
    }
    if matches!(exe, "cmd" | "cmd.exe") {
        return Ok(
            super::windows_hardline::extract_windows_carrier_payload(exe, args).unwrap_or_default(),
        );
    }
    if matches!(exe, "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe") {
        let mut rest = args;
        while let Some((arg, tail)) = rest.split_first() {
            match arg.to_ascii_lowercase().as_str() {
                "-file" | "-f" => return Ok(String::new()),
                "-c" | "-command" => return Ok(tail.join(" ")),
                "-nologo" | "-noprofile" | "-noninteractive" | "-noexit" | "-sta" | "-mta" => {
                    rest = tail
                }
                s if s.starts_with("-ep:") || s.starts_with("-executionpolicy:") => rest = tail,
                "-ep" | "-executionpolicy" | "-inputformat" | "-outputformat" | "-windowstyle"
                | "-workingdirectory" | "-version" => rest = tail.get(1..).ok_or(Invalid)?,
                s if s.starts_with('-') => return Err(Invalid),
                _ => return Ok(rest.join(" ")),
            }
        }
        return Err(Invalid);
    }
    let i = args
        .iter()
        .position(|a| matches!(a.as_str(), "-c" | "--command"));
    let Some(i) = i else {
        return Ok(String::new());
    };
    args.get(i + 1).cloned().ok_or(Invalid)
}

impl Guard<'_> {
    fn protected(&self, name: &str) -> bool {
        self.opts["branches"].as_array().is_some_and(|a| {
            a.iter()
                .any(|v| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case(name)))
        })
    }

    fn push(&mut self, args: &[String]) -> Checked<Option<&'static str>> {
        let mut refs = Vec::new();
        let mut it = args.iter();
        let mut options = true;
        while let Some(a) = it.next() {
            if options && a == "--" {
                options = false;
            } else if options && a.starts_with('-') && a.len() > 1 {
                match a.as_str() {
                    "--all" | "--mirror" | "--branches" => return Ok(Some("protected-push")),
                    "-o"
                    | "--push-option"
                    | "--repo"
                    | "--receive-pack"
                    | "--exec"
                    | "--recurse-submodules" => {
                        it.next().ok_or(Invalid)?;
                    }
                    _ => {}
                }
            } else {
                refs.push(a);
            }
        }
        self.unqualified |= refs.len() <= 1;
        for spec in refs.into_iter().skip(1) {
            let target = spec
                .trim_start_matches('+')
                .rsplit(':')
                .next()
                .unwrap_or("");
            let target = target.strip_prefix("refs/heads/").unwrap_or(target);
            if self.protected(target) {
                return Ok(Some("protected-push"));
            }
            self.unqualified |= matches!(target, "" | "@" | "HEAD") || target.contains('*');
        }
        Ok(None)
    }

    fn inspect(&mut self, text: &str, depth: usize) -> Checked<Option<&'static str>> {
        if depth > 3 {
            return Err(Invalid);
        }
        for words in super::shell::split(text)? {
            let mut args = words.as_slice();
            while let Some((program, tail)) = args.split_first() {
                args = tail;
                let exe = program
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or(program)
                    .to_ascii_lowercase();
                match exe.as_str() {
                    "git" | "git.exe" => break,
                    "then" | "else" | "elif" | "do" | "!" | "time" => continue,
                    "sudo" | "env" | "nice" | "timeout" | "wsl" | "wsl.exe" | "xargs"
                    | "command" | "exec" | "nohup" => {
                        args = wrapper_args(&exe, args)?;
                        continue;
                    }
                    "sh" | "bash" | "dash" | "zsh" | "su" | "su.exe" | "cmd" | "cmd.exe"
                    | "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe" | "eval" => {
                        let command = shell_command(&exe, args)?;
                        if let Some(rule) = self.inspect(&command, depth + 1)? {
                            return Ok(Some(rule));
                        }
                    }
                    _ if program.split_once('=').is_some_and(|(k, _)| {
                        !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    }) =>
                    {
                        continue;
                    }
                    "echo" | "printf" | "grep" | "rg" | "cat" => {}
                    _ if args.iter().any(|a| mentions_git(a)) => return Err(Invalid),
                    _ => {}
                }
                args = &[];
            }
            while let Some((a, tail)) = args.split_first() {
                if !a.starts_with('-') {
                    break;
                }
                args = if matches!(
                    a.as_str(),
                    "-c" | "-C" | "--work-tree" | "--git-dir" | "--config-env" | "--namespace"
                ) {
                    tail.get(1..).ok_or(Invalid)?
                } else {
                    tail
                };
            }
            let Some((verb, rest)) = args.split_first() else {
                continue;
            };
            match verb.to_ascii_lowercase().as_str() {
                "push" => {
                    if let Some(rule) = self.push(rest)? {
                        return Ok(Some(rule));
                    }
                }
                "commit" if self.protected(&self.current) => return Ok(Some("protected-commit")),
                "checkout" | "switch" if !rest.iter().any(|a| a == "--") => {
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
                        self.current.clone_from(target);
                    }
                }
                _ => {}
            }
        }
        Ok(None)
    }
}

// Pre-filter wrapper parsing using complete executable names.
fn mentions_git(text: &str) -> bool {
    text.split(|c: char| c.is_whitespace() || ";|&(){}`'\"".contains(c))
        .any(|word| {
            let base = word.rsplit(['/', '\\']).next().unwrap_or(word);
            base.eq_ignore_ascii_case("git") || base.eq_ignore_ascii_case("git.exe")
        })
}

pub(super) fn evaluate(text: &str, opts: &Value) -> Checked<String> {
    let invisible = unicode::has_invisible_or_bidi(text);
    let deobf = deobfuscate::deobfuscated_variants(text)?;
    let any_mentions_git = |s: &str| {
        mentions_git(s) || (s.contains(['\'', '"']) && mentions_git(&s.replace(['\'', '"'], "")))
    };
    if !text.contains('\0')
        && !invisible
        && !any_mentions_git(text)
        && !deobf.iter().any(|v| any_mentions_git(v))
    {
        return Ok(ALLOW.into());
    }
    let message = opts["message"].as_str().unwrap_or("");
    let configured_action = opts["action"].as_str().ok_or(Invalid)?;
    if text.contains('\0') {
        for sep in ["", " "] {
            let mut guard = Guard {
                opts,
                current: String::new(),
                unqualified: false,
            };
            if let (Ok(Some(rule)), "deny") = (
                guard.inspect(&text.replace('\0', sep), 0),
                configured_action,
            ) {
                return Ok(envelope(BRANCHES, "deny", rule, message));
            }
        }
        return Err(Invalid);
    }
    let mut unqualified = false;
    let mut saw_invalid = false;
    for candidate in std::iter::once(text).chain(deobf.iter().map(String::as_str)) {
        if !any_mentions_git(candidate) {
            continue;
        }
        let mut guard = Guard {
            opts,
            current: String::new(),
            unqualified: false,
        };
        match guard.inspect(candidate, 0) {
            Ok(Some(rule)) => return Ok(envelope(BRANCHES, configured_action, rule, message)),
            Ok(None) => unqualified |= guard.unqualified,
            Err(super::Failure::ParserBudgetExceeded) => {
                return Err(super::Failure::ParserBudgetExceeded);
            }
            Err(Invalid) => saw_invalid = true,
        }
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
