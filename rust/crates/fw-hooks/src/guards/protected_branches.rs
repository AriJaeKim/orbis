//! Inspect literal command text without opening a repository or executing a shell.
use super::{
    bash_quotes::{is_assignment, requote, requote_apart, Heredocs, Rules},
    cmd, envelope,
    git_names::{forms, is_git, mentions_git, names_self, runs_words, ESCAPES, MAX_DEPTH},
    powershell::{self, Extent, UNKNOWN},
    redirects::{drop_redirects, take_here_strings, Reading},
    Checked,
    Failure::Invalid,
    ALLOW, BRANCHES,
};
use fw_core::threat_patterns::shell_args::{
    after_dashes, is_posix_shell, is_powershell, powershell_args, shell_args, su_args,
    PowerShellSource,
};
use serde_json::Value;

struct Guard<'a> {
    opts: &'a Value,
    current: String,
    unqualified: bool,
    /// How many readings were checked so far.
    readings: usize,
}

/// How much a reading of a text counts.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Trust {
    /// Only what it finds counts.
    Guess,
    Certain,
    /// The text may mean something else, so finding nothing proves nothing.
    Unsure,
}

/// Whether short flags in one word, as in `setsid -wf`, need the next argument. `None`
/// when one of them is unknown.
fn short_flags(exe: &str, arg: &str) -> Option<bool> {
    let flags = arg.strip_prefix('-').filter(|flags| !flags.is_empty())?;
    match (exe, flags.trim_start_matches('t')) {
        ("setsid", _) => {
            let known = flags.chars().all(|c| matches!(c, 'c' | 'f' | 'w'));
            known.then_some(false)
        }
        ("ionice", "") => Some(false),
        ("ionice", "c" | "n") => Some(true),
        ("ionice", flags) => flags.starts_with(['c', 'n']).then_some(false),
        _ => None,
    }
}

pub(super) fn wrapper_args<'a>(exe: &str, mut args: &'a [String]) -> Checked<&'a [String]> {
    let (flags, values): (&[&str], &[&str]) = match exe {
        "env" => (&["-i", "--ignore-environment"], &["-u", "--unset"]),
        "sudo" => (&["-n", "-E", "-H"], &["-u", "-g"]),
        "doas" => (&["-L", "-n", "-s"], &["-C", "-u"]),
        "stdbuf" => (&[], &["-i", "-o", "-e", "--input", "--output", "--error"]),
        "command" => (&["-p"], &[]),
        "exec" => (&["-c", "-l"], &["-a"]),
        "nice" => (&[], &["-n", "--adjustment"]),
        "ionice" => (&["--ignore"], &["--class", "--classdata"]),
        "setsid" => (&["--ctty", "--fork", "--wait"], &[]),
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
    };
    while let Some((arg, tail)) = args.split_first() {
        if arg == "--" {
            args = tail;
            break;
        }
        if flags.contains(&arg.as_str())
            || (exe == "env" && arg.contains('='))
            || (exe == "stdbuf"
                && arg.len() > 2
                && (arg.starts_with("-i") || arg.starts_with("-o") || arg.starts_with("-e")))
            || (exe == "ionice" && (arg.starts_with("--class=") || arg.starts_with("--classdata=")))
            || short_flags(exe, arg) == Some(false)
        {
            args = tail;
        } else if values.contains(&arg.as_str()) || short_flags(exe, arg) == Some(true) {
            args = tail.get(1..).ok_or(Invalid)?;
        } else if arg.starts_with('-') {
            return Err(Invalid);
        } else {
            break;
        }
    }
    if exe == "timeout" {
        return args.get(1..).ok_or(Invalid);
    }
    Ok(args)
}

pub(super) fn shell_command(exe: &str, args: &[String]) -> Checked<String> {
    let exe = exe.strip_suffix(".exe").unwrap_or(exe);
    if exe == "eval" {
        return Ok(after_dashes(args).join(" "));
    }
    if exe == "su" {
        let args = su_args(args);
        let text = args.shell.text().filter(|_| args.known);
        return text.ok_or(Invalid);
    }
    if is_powershell(exe) {
        let args = powershell_args(exe, args);
        return match args.source {
            _ if !args.known => Err(Invalid),
            PowerShellSource::Command(text) => Ok(text.join(" ")),
            PowerShellSource::File(_) | PowerShellSource::Input => Ok(String::new()),
            PowerShellSource::Encoded => Err(Invalid),
        };
    }
    if is_posix_shell(exe) {
        let args = shell_args(exe, args);
        let text = args.text().filter(|_| args.known).ok_or(Invalid)?;
        // Fish reads `\'` in single quotes as a quote, unlike other shells.
        let quoted = text.split_once('\'').map(|(_, quoted)| quoted);
        if exe == "fish" && quoted.is_some_and(|quoted| quoted.contains('\\')) {
            return Err(Invalid);
        }
        return Ok(text);
    }
    if exe == "cmd" {
        return cmd_command(&args.join(" "));
    }
    let is_command = |a: &String| a.starts_with('-') && !a.starts_with("--") && a.contains('c');
    let Some(i) = args.iter().position(is_command) else {
        return Ok(String::new());
    };
    args.get(i + 1).cloned().ok_or(Invalid)
}

/// The command in the arguments of `cmd`. It takes the first `/c`, `/k` or `/r` wherever that
/// stands, as in `/d/c` and `/cgit`. Git for Windows turns `//c` into `/c`.
fn cmd_command(line: &str) -> Checked<String> {
    let mut switches = line.split('/').skip(1);
    let at = |switch: &str| switch.as_ptr() as usize - line.as_ptr() as usize;
    match switches.find(|switch| switch.starts_with(['c', 'C', 'k', 'K', 'r', 'R'])) {
        Some(switch) => {
            let command = &line[at(switch) + 1..];
            let skipped = |c: char| c.is_whitespace() || ",;=@".contains(c);
            Ok(command.trim_start_matches(skipped).to_owned())
        }
        None if mentions_git(line) => Err(Invalid),
        None => Ok(String::new()),
    }
}

/// Skips the options of `git` that stand before its verb.
fn skip_options(mut args: &[String]) -> Checked<&[String]> {
    while let Some((a, tail)) = args.split_first() {
        if !a.starts_with('-') {
            break;
        }
        args = if matches!(
            a.as_str(),
            "-c" | "-C"
                | "--work-tree"
                | "--git-dir"
                | "--config-env"
                | "--namespace"
                | "--attr-source"
                | "--shallow-file"
        ) {
            tail.get(1..).ok_or(Invalid)?
        } else {
            tail
        };
    }
    Ok(args)
}

/// The branch that `git checkout` or `git switch` with `args` goes to.
fn switches_to<'a>(verb: &str, args: &'a [String]) -> Option<&'a str> {
    let checkout = verb == "checkout";
    let (mut created, mut named, mut tracks) = (None, None, false);
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        if arg == "--" {
            // In `checkout main -- a` and `checkout -- a` the names after it are files.
            match args.next() {
                Some(_) if checkout => named = None,
                next => named = named.or(next),
            }
            break;
        }
        if let Some(long) = arg.strip_prefix("--") {
            let (name, value) = long.split_once('=').unzip();
            let name = name.unwrap_or(long);
            // Git takes the start of a name for the name if no other one starts like that.
            let is = |full: &str, least: usize| name.len() >= least && full.starts_with(name);
            tracks |= is("track", 1) || is("no-track", 4);
            let creates =
                is("orphan", 2) || (!checkout && (is("create", 2) || is("force-create", 6)));
            let files =
                is("unified", 1) || is("inter-hunk-context", 3) || is("pathspec-from-file", 9);
            if creates || is("conflict", 2) || (checkout && files) {
                let value = value.or_else(|| args.next());
                created = value.filter(|_| creates).or(created);
            }
        } else if let Some(flags) = arg.strip_prefix('-').filter(|_| arg != "-") {
            // `-t` takes only what stands right after it.
            let takes = if checkout { "bBUt" } else { "cCt" };
            let Some(at) = flags.find(|c| takes.contains(c)) else {
                continue;
            };
            let (flag, glued) = flags[at..].split_at(1);
            tracks |= flag == "t";
            let value = match glued {
                _ if flag == "t" => None,
                "" => args.next(),
                _ => Some(glued),
            };
            created = value.filter(|_| flag != "U").or(created);
        } else {
            named = named.or(Some(arg));
        }
    }
    let named = named.map(|name: &str| {
        if !tracks {
            return name;
        }
        // `-t origin/main` makes a `main`. Git drops these and the name of the remote.
        let name = name.strip_prefix("refs/").unwrap_or(name);
        let name = name.strip_prefix("remotes/").unwrap_or(name);
        name.split_once('/').map_or(name, |(_, branch)| branch)
    });
    created.or(named)
}

/// Whether `word` is a verb of Git that the rules look at.
fn is_verb(word: &str) -> bool {
    matches!(
        &*word.to_ascii_lowercase(),
        "push" | "commit" | "checkout" | "switch"
    )
}

/// Puts a sign before each `$(...)` and `` `...` `` that no quotes hold. The splitter reads those
/// as commands of their own, so nothing else tells that a word has one.
fn mark_expansions(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let (mut quote, mut open) = (None, false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if quote != Some('\'') => {
                out.push(c);
                out.extend(chars.next());
                continue;
            }
            '\'' | '"' if quote.is_none() => quote = Some(c),
            _ if quote == Some(c) => quote = None,
            '$' if quote.is_none() && chars.peek() == Some(&'(') => out.push_str(UNKNOWN),
            '`' if quote.is_none() => {
                open = !open;
                out.push_str(if open { UNKNOWN } else { "" });
            }
            _ => {}
        }
        out.push(c);
    }
    out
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
                let all = ["--all", "--mirror", "--branches"];
                // Git takes the start of a name for the name.
                if a.len() > 2 && all.iter().any(|name| name.starts_with(a.as_str())) {
                    return Ok(Some("protected-push"));
                }
                match a.as_str() {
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
        for spec in refs.iter().skip(1) {
            let target = spec
                .trim_start_matches('+')
                .rsplit(':')
                .next()
                .unwrap_or("");
            // Git also finds the branch by `heads/main`.
            let mut roots = ["refs/heads/", "heads/"].iter();
            let name = roots.find_map(|root| target.strip_prefix(root));
            let target = name.unwrap_or(target);
            if self.protected(target) {
                return Ok(Some("protected-push"));
            }
            self.unqualified |= matches!(target, "" | "@" | "HEAD") || target.contains('*');
        }
        // Only running such a command tells where this goes.
        let expands = |arg: &String| arg.contains("$(") || arg.contains('`');
        let unclear = args.iter().any(|arg| arg.contains(UNKNOWN)) || refs.into_iter().any(expands);
        (!unclear).then_some(None).ok_or(Invalid)
    }

    /// Bash and PowerShell read quotes, backslashes and `$'main'` in different ways, so
    /// each reading is checked.
    fn inspect(&mut self, text: &str, depth: usize) -> Checked<Option<&'static str>> {
        let mut readings: Vec<(String, Reading, Trust)> = Vec::new();
        let mut add = |text: String, reading: Reading, trust: Trust| {
            let reading = reading.simplest(&text);
            let mut known = readings.iter_mut();
            match known.find(|(other, how, _)| *other == text && *how == reading) {
                Some((.., most)) => *most = trust.max(*most),
                None => readings.push((text, reading, trust)),
            }
        };
        let mut broken = false;
        for (commands, extent) in powershell::commands(text) {
            broken |= extent == Extent::Broken;
            let trust = match extent {
                Extent::Part => Trust::Unsure,
                _ => Trust::Guess,
            };
            add(commands, Reading::Bash, trust);
        }
        for form in forms(text) {
            let ways = [Heredocs::Text, Heredocs::Commands, Heredocs::Ignored];
            // They only differ if there may be a heredoc.
            let ways = &ways[..if form.text.contains("<<") { 3 } else { 1 }];
            for &heredocs in ways {
                let bash = true;
                let (reading, sure) = requote(&form.text, Rules { bash, heredocs });
                let trust = match (heredocs, form.exact, sure) {
                    _ if form.changed => Trust::Guess,
                    (Heredocs::Ignored, ..) | (_, false, false) => Trust::Guess,
                    (_, _, true) => Trust::Certain,
                    (_, true, false) => Trust::Unsure,
                };
                add(reading, Reading::Bash, trust);
            }
            let trust = if form.changed {
                Trust::Guess
            } else {
                Trust::Certain
            };
            let apart = requote_apart(&form.text);
            if !apart.lines.is_empty() {
                add(apart.lines, Reading::Bash, trust);
            }
            if !apart.whole {
                add(apart.spliced, Reading::Bash, Trust::Unsure);
            } else if !apart.spliced.is_empty() {
                add(apart.spliced, Reading::Bash, Trust::Guess);
            }
            let (bash, heredocs) = (false, Heredocs::Text);
            let (reading, sure) = requote(&form.text, Rules { bash, heredocs });
            // Dash is not the usual shell, so what it cannot read is no failure.
            if sure {
                add(reading, Reading::Dash, Trust::Guess);
            }
            // Only Bash has `a[1<2]=b`, so there the other shells may fail to read the text.
            let assigns = ["]=", "]+="].iter().any(|end| form.text.contains(end));
            if assigns && form.text.contains(['<', '>']) {
                add(form.text.clone(), Reading::Bash, trust);
                add(form.text, Reading::Typed, Trust::Guess);
            } else {
                add(form.text, Reading::Typed, trust);
            }
        }
        let start = self.current.clone();
        let (mut found, mut current) = (Ok(None), None);
        if broken && self.is_suspect(text) {
            found = Err(Invalid);
        }
        for (text, reading, trust) in readings {
            self.readings += 1;
            if self.readings > MAX_READINGS {
                return Err(Invalid);
            }
            self.current.clone_from(&start);
            match self.inspect_reading(&text, reading, depth) {
                Ok(None) if trust == Trust::Unsure => found = Err(Invalid),
                // A later commit counts if any reading is on a protected branch.
                Ok(None)
                    if self.protected(&self.current)
                        || (current.is_none() && trust == Trust::Certain) =>
                {
                    current = Some(self.current.clone());
                }
                Ok(None) => {}
                Ok(rule) => return Ok(rule),
                Err(_) if trust == Trust::Guess => {}
                failure => found = failure,
            }
        }
        self.current = current.unwrap_or(start);
        found
    }

    /// Whether `text`, which PowerShell seems not to run at all, has something that would break
    /// a rule, or might, if it did.
    fn is_suspect(&mut self, text: &str) -> bool {
        let unqualified = self.unqualified;
        let commands = powershell::suspects(text);
        let suspect = commands.is_none_or(|all| {
            all.iter().any(|args| {
                let hides = |args: &[String]| {
                    args.split_first().is_some_and(|(verb, rest)| {
                        // A variable or a group may hold the `push`, or the end of it.
                        let name = verb.split_once('$').map(|(name, _)| name);
                        name.is_some_and(|name| name.chars().all(char::is_alphabetic))
                            || verb.starts_with('@')
                            || (verb == "(" && !rest.is_empty())
                    })
                };
                skip_options(args).is_ok_and(hides) || !matches!(self.git(args), Ok(None))
            })
        });
        // This proves no push, so it must not deny one without a branch.
        self.unqualified = unqualified;
        suspect
    }

    /// Checks all commands of one reading. One that breaks a rule counts more than one that is
    /// unclear, wherever they stand.
    fn inspect_reading(
        &mut self,
        text: &str,
        reading: Reading,
        depth: usize,
    ) -> Checked<Option<&'static str>> {
        if depth > MAX_DEPTH {
            return Err(Invalid);
        }
        let (text, closed) = drop_redirects(text, reading);
        let commands = super::shell::split(&mark_expansions(&text))?;
        let commands: Vec<_> = commands
            .into_iter()
            .map(|mut words| (take_here_strings(&mut words), words))
            .collect();
        // The shell may be in a group before the `<<<`, in a function or in a pipe.
        let runs = |words: &Vec<String>| runs_words(words.iter().map(String::as_str));
        // The splitter ends a command at the brace of `${0}`.
        let runs_self = commands.windows(2).any(|pair| {
            let (before, after) = (pair[0].1.last(), pair[1].1.first());
            before.is_some_and(|word| word.ends_with('$'))
                && after.is_some_and(|word| names_self(&format!("${word}")))
        });
        let shell = commands.iter().any(|(inputs, _)| !inputs.is_empty())
            && (runs_self || commands.iter().any(|(_, words)| runs(words)));
        let mut unclear = false;
        for command in &commands {
            match self.inspect_command(command, &commands, shell, depth) {
                Ok(None) => {}
                Err(_) => unclear = true,
                found => return found,
            }
        }
        // A shell may read on where this reading stopped.
        (closed && !unclear).then_some(None).ok_or(Invalid)
    }

    /// Checks one command of `commands`, which has the texts of its `<<<` before its words.
    /// `shell` says whether one of them may run those texts.
    fn inspect_command(
        &mut self,
        command: &(Vec<String>, Vec<String>),
        commands: &[(Vec<String>, Vec<String>)],
        shell: bool,
        depth: usize,
    ) -> Checked<Option<&'static str>> {
        let (inputs, words) = command;
        let runs = runs_words(words.iter().map(String::as_str));
        let mut unclear = false;
        for input in inputs.iter().filter(|_| shell) {
            match self.inspect(input, depth + 1) {
                Ok(None) => {}
                Err(_) => unclear |= runs || mentions_git(input),
                found => return found,
            }
        }
        // What an unclear text does hides nothing in the words.
        match self.inspect_words(command, commands, shell, depth) {
            Ok(None) if unclear => Err(Invalid),
            found => found,
        }
    }

    /// Checks the words of such a command.
    fn inspect_words(
        &mut self,
        (inputs, words): &(Vec<String>, Vec<String>),
        commands: &[(Vec<String>, Vec<String>)],
        shell: bool,
        depth: usize,
    ) -> Checked<Option<&'static str>> {
        let all_inputs = || commands.iter().flat_map(|(inputs, _)| inputs);
        // The splitter ends a command at a `$(...)`, so the verb may stand in a later one.
        let verbs = |(_, words): &(_, Vec<String>)| words.first().is_some_and(|w| is_verb(w));
        let later_verb = || commands.iter().any(verbs);
        // Such as `$(which git) push`, with or without double quotes.
        if let Some((program, tail)) = words.split_first() {
            let expands = [UNKNOWN, "$(", "`"]
                .iter()
                .any(|by| program.starts_with(by));
            if expands && tail.first().map_or_else(later_verb, |word| is_verb(word)) {
                return Err(Invalid);
            }
        }
        let mut args = words.as_slice();
        let mut takes_input = false;
        while let Some((program, tail)) = args.split_first() {
            args = tail;
            let name = program
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(program)
                .to_ascii_lowercase();
            let exe = name.strip_suffix(".exe").unwrap_or(&name);
            match exe {
                "git" => break,
                // `g\it` and `$'git'` run Git. The splitter keeps the backslash and the dollar.
                _ if is_git(&program.replace(ESCAPES, "").replace('$', "")) => break,
                "if" | "then" | "else" | "elif" | "while" | "until" | "do" | "!" | "{" => continue,
                "time" => {
                    while args.first().is_some_and(|a| a == "-p" || a == "--") {
                        args = &args[1..];
                    }
                    continue;
                }
                "sudo" | "doas" | "env" | "nice" | "ionice" | "timeout" | "wsl" | "xargs"
                | "command" | "builtin" | "exec" | "nohup" | "setsid" | "stdbuf" | "coproc" => {
                    takes_input |= exe == "xargs";
                    args = wrapper_args(exe, args)?;
                    continue;
                }
                _ if cmd::is_cmd(program) => {
                    if let Some(rule) = self.inspect_cmd(args, depth + 1)? {
                        return Ok(Some(rule));
                    }
                }
                _ if is_posix_shell(exe) || is_powershell(exe) || matches!(exe, "su" | "eval") => {
                    let command = shell_command(exe, args)?;
                    if let Some(rule) = self.inspect(&command, depth + 1)? {
                        return Ok(Some(rule));
                    }
                }
                _ if is_assignment(program) => continue,
                // The texts of `<<<` for this group are read above.
                "fi" | "done" | "esac" if shell && args.is_empty() => {}
                "echo" | "printf" | "grep" | "rg" | "cat" => {}
                _ if args.iter().chain(inputs).any(|a| mentions_git(a)) => return Err(Invalid),
                // `start cmd /c @git` has the name of Git in no word.
                _ if args.iter().any(|a| cmd::is_cmd(a)) && mentions_git(&args.join(" ")) => {
                    return Err(Invalid);
                }
                _ => {}
            }
            args = &[];
            takes_input = false;
        }
        let mut with_input = Vec::new();
        if takes_input && all_inputs().next().is_some() {
            // `xargs` adds the words of a `<<<` to the command.
            let plain = |word: &str| word.replace(['\'', '"', '\\'], "");
            with_input.extend_from_slice(args);
            with_input.extend(all_inputs().flat_map(|text| text.split_whitespace().map(plain)));
            args = &with_input;
        }
        if args.is_empty() {
            return Ok(None);
        }
        let cut = args.last().is_some_and(|a| a.contains(UNKNOWN))
            && skip_options(args).is_ok_and(<[_]>::is_empty);
        if cut && later_verb() {
            return Err(Invalid);
        }
        let mut found = self.git(args);
        if !matches!(found, Ok(Some(_))) && args.iter().any(|a| a.contains(ESCAPES)) {
            // Shells drop the backslash of `pu\sh`, and the splitter keeps it.
            let plain: Vec<_> = args.iter().map(|a| a.replace(ESCAPES, "")).collect();
            let other = self.git(&plain);
            if found.is_ok() || matches!(other, Ok(Some(_))) {
                found = other;
            }
        }
        found
    }

    /// Checks the arguments of `git`.
    fn git(&mut self, args: &[String]) -> Checked<Option<&'static str>> {
        let Some((verb, rest)) = skip_options(args)?.split_first() else {
            return Ok(None);
        };
        match verb.to_ascii_lowercase().as_str() {
            "push" => {
                if let Some(rule) = self.push(rest)? {
                    return Ok(Some(rule));
                }
            }
            "commit" if self.protected(&self.current) => return Ok(Some("protected-commit")),
            verb @ ("checkout" | "switch") => {
                if let Some(target) = switches_to(verb, rest) {
                    target.clone_into(&mut self.current);
                }
            }
            _ if verb.contains(UNKNOWN) => return Err(Invalid),
            _ => {}
        }
        Ok(None)
    }

    /// Checks what `cmd` runs for `args`, in each way in which it may read them.
    fn inspect_cmd(&mut self, args: &[String], depth: usize) -> Checked<Option<&'static str>> {
        if depth > MAX_DEPTH {
            return Err(Invalid);
        }
        let Some(readings) = cmd::readings(args) else {
            let mentions = mentions_git(&format!("cmd {}", args.join(" ")));
            return (!mentions).then_some(None).ok_or(Invalid);
        };
        let start = self.current.clone();
        let (mut current, mut unclear) = (None, false);
        for commands in readings {
            self.readings += 1;
            if self.readings > MAX_READINGS {
                return Err(Invalid);
            }
            self.current.clone_from(&start);
            for words in commands {
                match self.inspect_words(&(Vec::new(), words), &[], false, depth) {
                    Ok(None) => {}
                    Err(_) => unclear = true,
                    found => return found,
                }
            }
            if current.is_none() || self.protected(&self.current) {
                current = Some(self.current.clone());
            }
        }
        self.current = current.unwrap_or(start);
        (!unclear).then_some(None).ok_or(Invalid)
    }
}

/// Each nested command has several readings, so their number can grow fast.
const MAX_READINGS: usize = 4096;

pub(super) fn evaluate(text: &str, opts: &Value) -> Checked<String> {
    if !text.contains('\0') && !mentions_git(text) {
        return Ok(ALLOW.into());
    }
    let mut guard = Guard {
        opts,
        current: String::new(),
        unqualified: false,
        readings: 0,
    };
    let message = opts["message"].as_str().unwrap_or("");
    if text.contains('\0') {
        for sep in ["", " "] {
            if let (Ok(Some(rule)), Some("deny")) = (
                guard.inspect(&text.replace('\0', sep), 0),
                opts["action"].as_str(),
            ) {
                return Ok(envelope(BRANCHES, "deny", rule, message));
            }
        }
        return Err(Invalid);
    }
    if let Some(rule) = guard.inspect(text, 0)? {
        return Ok(envelope(
            BRANCHES,
            opts["action"].as_str().ok_or(Invalid)?,
            rule,
            message,
        ));
    }
    let action = opts["unqualified_push"].as_str().ok_or(Invalid)?;
    if guard.unqualified && action != "allow" {
        return Ok(envelope(BRANCHES, action, "unqualified-push", message));
    }
    Ok(ALLOW.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn option_names_do_not_hide_a_nested_push() {
        let opts = json!({"branches": ["main"], "action": "deny", "unqualified_push": "allow",
                          "message": ""});
        let decide = |command: &str| evaluate(command, &opts).unwrap();
        for shell in [
            "bash -oe errexit -c",
            "bash -oo pipefail errexit -c",
            "bash -oec errexit",
            "bash -c -e",
            "/usr/bin/bash.exe -Oe extglob -c",
            "ksh -c",
            "ash -c",
            "mksh -c",
            "rbash -c",
            "fish -c",
        ] {
            let push = format!("{shell} 'git push origin main'");
            assert!(decide(&push).contains("protected-push"), "{push}");
            let push = format!("{shell} 'git push origin feature'");
            assert_eq!(decide(&push), ALLOW, "{push}");
        }
    }
}
