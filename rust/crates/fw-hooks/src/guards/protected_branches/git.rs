//! What the arguments of `git` do to a protected branch.

use super::{Branch, Checked, Guard, Invalid};
use crate::guards::git_names::mentions_git;
use crate::guards::powershell::{write_words, UNKNOWN};

/// Where a command goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Target<'a> {
    /// It stays on the branch, as when it only restores files.
    Stays,
    To(&'a str),
    /// Git takes this for a file if it knows no such branch.
    Maybe(&'a str),
    /// There, unless something that only the shell knows is the name of a file.
    Unless(&'a str),
    /// To the branch before this one.
    Back,
}

/// What a command does that the rules look at.
enum Action<'a> {
    Nothing,
    /// Only running it would tell.
    Unclear,
    Push(&'a [String]),
    Commit,
    Goes(Target<'a>),
    /// Renames the first branch, or the current one, to the second.
    Renames(Option<&'a str>, &'a str),
    /// Runs these commands, and goes somewhere then.
    Runs(Vec<String>, Target<'a>),
    /// Runs this one in other repositories.
    Elsewhere(String),
}

/// Skips the options of `git` that stand before its verb.
pub(in crate::guards) fn skip_options<T: AsRef<str>>(mut args: &[T]) -> Checked<&[T]> {
    while let Some((a, tail)) = args.split_first() {
        let a = a.as_ref();
        if !a.starts_with('-') {
            break;
        }
        args = if matches!(
            a,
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

/// Whether the rules look at what `git` does with `args`.
pub(super) fn acts(args: &[String]) -> bool {
    let nothing = |args| matches!(action(args), Action::Nothing | Action::Unclear);
    skip_options(args).is_ok_and(|args| !nothing(args))
}

fn action(args: &[String]) -> Action<'_> {
    let Some((verb, rest)) = args.split_first() else {
        return Action::Nothing;
    };
    let first = rest.first().map(String::as_str);
    match verb.to_ascii_lowercase().as_str() {
        "push" => Action::Push(rest),
        "commit" => Action::Commit,
        verb @ ("checkout" | "switch") => Action::Goes(switches_to(verb, rest)),
        "branch" => renames(rest),
        "symbolic-ref" => points_head(rest),
        "stash" if first == Some("branch") => match rest.get(1) {
            Some(name) => Action::Goes(Target::To(name)),
            None => Action::Nothing,
        },
        "rebase" => rebases(rest),
        "bisect" => match first {
            Some("run") => Action::Runs(vec![command(&rest[1..])], Target::Stays),
            Some("reset") if rest.len() > 1 => Action::Goes(Target::To(&rest[1])),
            _ => Action::Nothing,
        },
        "submodule" => {
            let rest = skip_flags(rest);
            match rest.split_first() {
                Some((verb, rest)) if verb == "foreach" => {
                    Action::Elsewhere(command(skip_flags(rest)))
                }
                _ => Action::Nothing,
            }
        }
        // These run what some of their options hold.
        "difftool" | "filter-branch" | "for-each-repo"
            if rest.iter().any(|arg| mentions_git(arg) || arg == "push") =>
        {
            Action::Unclear
        }
        verb if verb.contains(UNKNOWN) => Action::Unclear,
        _ => Action::Nothing,
    }
}

fn skip_flags(args: &[String]) -> &[String] {
    let flags = args.iter().take_while(|arg| arg.starts_with('-')).count();
    &args[flags..]
}

/// The text that a shell runs for `args`.
fn command(args: &[String]) -> String {
    if let [text] = args {
        return text.clone();
    }
    let mut text = String::new();
    write_words(args, &mut text);
    text
}

/// The branch that `git branch` with `args` renames.
fn renames(args: &[String]) -> Action<'_> {
    let (mut moves, mut names) = (false, Vec::new());
    for arg in args.iter().map(String::as_str) {
        if let Some(name) = arg.strip_prefix("--") {
            moves |= name.len() > 1 && "move".starts_with(name);
        } else if let Some(flags) = arg.strip_prefix('-') {
            // The rest of `-u` is the name of a branch.
            let flags = flags.split('u').next().unwrap_or_default();
            moves |= flags.contains(['m', 'M']);
        } else {
            names.push(arg);
        }
    }
    match *names {
        [name] if moves => Action::Renames(None, name),
        [.., old, new] if moves => Action::Renames(Some(old), new),
        _ => Action::Nothing,
    }
}

/// The branch that `git symbolic-ref` with `args` makes the current one.
fn points_head(args: &[String]) -> Action<'_> {
    let mut names = Vec::new();
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "-m" => drop(args.next()),
            _ if arg.starts_with('-') => {}
            _ => names.push(arg),
        }
    }
    match *names {
        [head, name, ..] if head.eq_ignore_ascii_case("HEAD") => {
            Action::Goes(Target::To(name.strip_prefix("refs/heads/").unwrap_or(name)))
        }
        _ => Action::Nothing,
    }
}

/// What `git rebase` with `args` runs, and the branch that it ends on.
fn rebases(args: &[String]) -> Action<'_> {
    let (mut commands, mut names, mut root) = (Vec::new(), Vec::new(), false);
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        if arg == "--" {
            names.extend(args.by_ref());
        } else if let Some(long) = arg.strip_prefix("--") {
            let (name, value) = long.split_once('=').unzip();
            let name = name.unwrap_or(long);
            // Git takes the start of a name for the name.
            let is = |full: &str, least: usize| name.len() >= least && full.starts_with(name);
            root |= is("root", 2);
            let takes =
                is("onto", 1) || is("strategy-option", 3) || is("whitespace", 1) || is("empty", 2);
            if is("exec", 2) {
                commands.extend(value.or_else(|| args.next()));
            } else if takes && value.is_none() {
                args.next();
            }
        } else if let Some(flags) = arg.strip_prefix('-').filter(|flags| !flags.is_empty()) {
            // `-r` and `-S` take only what stands right after them.
            let Some(at) = flags.find(|c| "xsXCrS".contains(c)) else {
                continue;
            };
            let (flag, glued) = flags[at..].split_at(1);
            let value = match glued {
                "" if matches!(flag, "r" | "S") => None,
                "" => args.next(),
                _ => Some(glued),
            };
            commands.extend(value.filter(|_| flag == "x"));
        } else {
            names.push(arg);
        }
    }
    let name = names.get(usize::from(!root));
    let target = name.map_or(Target::Stays, |name| Target::To(name));
    match target {
        _ if !commands.is_empty() => {
            Action::Runs(commands.into_iter().map(str::to_owned).collect(), target)
        }
        Target::Stays => Action::Nothing,
        _ => Action::Goes(target),
    }
}

/// The text before and after what only the shell knows of `word`, if it has such a part.
fn around_expansion(word: &str) -> Option<(&str, &str)> {
    let starts = [UNKNOWN, "$(", "`"].iter().filter_map(|by| word.find(by));
    let start = starts.min()?;
    let ends = |c: char| c == ')' || c == '`' || UNKNOWN.contains(c);
    let end = word.rfind(ends).map_or(word.len(), |at| {
        at + word[at..].chars().next().map_or(0, char::len_utf8)
    });
    Some((&word[..start], &word[end..]))
}

/// Whether `word` is `name` for some value of what only the shell knows.
fn may_be(word: &str, name: &str) -> bool {
    let (word, name) = (word.to_lowercase(), name.to_lowercase());
    around_expansion(&word).is_some_and(|(before, after)| {
        let rest = name.strip_prefix(before);
        rest.is_some_and(|rest| rest.ends_with(after))
    })
}

/// Whether the program `word` may be Git, as in `/bin/$(echo git)`.
pub(super) fn may_be_git(word: &str) -> bool {
    // The splitter leaves the dollar of a `$(` that it ends a command at.
    let word = word.trim_end_matches('$');
    let start = around_expansion(word).map_or(0, |(before, _)| before.len());
    let name = word[..start].rfind(['/', '\\']).map_or(0, |at| at + 1);
    may_be(&word[name..], "git") || may_be(&word[name..], "git.exe")
}

/// Whether `arg` is surely one argument. An empty variable may be none at all.
fn is_plain(arg: &str) -> bool {
    !arg.is_empty() && !arg.contains(['$', '`', '%']) && !arg.contains(UNKNOWN)
}

/// Whether `name` is the current commit, or can only be a file.
fn stays(name: &str) -> bool {
    matches!(name, "HEAD" | "@" | "." | "..")
        || ["./", "../", ":"].iter().any(|by| name.starts_with(by))
        || name.ends_with('/')
        || name.contains(['*', '?', '['])
}

/// The branch that `git checkout` or `git switch` with `args` goes to.
pub(super) fn switches_to<'a>(verb: &str, args: &'a [String]) -> Target<'a> {
    let checkout = verb == "checkout";
    let (mut created, mut names, mut tracks) = (None, Vec::new(), false);
    // Whether it only takes files from a commit.
    let mut files = false;
    let mut sure = !checkout;
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        if arg == "--" {
            // In `checkout main -- a` and `checkout -- a` the names after it are files.
            match args.next() {
                Some(name) if checkout && (is_plain(name) || names.is_empty()) => files = true,
                next => {
                    sure = true;
                    names.extend(next);
                }
            }
            break;
        }
        if let Some(long) = arg.strip_prefix("--") {
            let (name, value) = long.split_once('=').unzip();
            let name = name.unwrap_or(long);
            // Git takes the start of a name for the name if no other one starts like that.
            let is = |full: &str, least: usize| name.len() >= least && full.starts_with(name);
            tracks |= is("track", 1) || is("no-track", 4);
            files |= checkout
                && (is("patch", 4)
                    || is("ours", 2)
                    || is("theirs", 2)
                    || is("pathspec-from-file", 9));
            let creates =
                is("orphan", 2) || (!checkout && (is("create", 2) || is("force-create", 6)));
            let takes =
                is("unified", 1) || is("inter-hunk-context", 3) || is("pathspec-from-file", 9);
            if creates || is("conflict", 2) || (checkout && takes) {
                let value = value.or_else(|| args.next());
                created = value.filter(|_| creates).or(created);
            }
        } else if let Some(flags) = arg.strip_prefix('-').filter(|_| arg != "-") {
            // `-t` takes only what stands right after it.
            let takes = if checkout { "bBUt" } else { "cCt" };
            let at = flags.find(|c| takes.contains(c));
            let (alone, rest) = flags.split_at(at.unwrap_or(flags.len()));
            files |= checkout && alone.contains(['p', '2', '3']);
            if rest.is_empty() {
                continue;
            }
            let (flag, glued) = rest.split_at(1);
            tracks |= flag == "t";
            let value = match glued {
                _ if flag == "t" => None,
                "" => args.next(),
                _ => Some(glued),
            };
            created = value.filter(|_| flag != "U").or(created);
        } else {
            names.push(arg);
        }
    }
    if let Some(name) = created {
        return Target::To(name);
    }
    let plain: Vec<&str> = names
        .iter()
        .copied()
        .filter(|name| is_plain(name))
        .collect();
    let Some(&name) = plain.first().or(names.first()).filter(|_| !files) else {
        return Target::Stays;
    };
    if tracks {
        // `-t origin/main` makes a `main`. Git drops these and the name of the remote.
        let name = name.strip_prefix("refs/").unwrap_or(name);
        let name = name.strip_prefix("remotes/").unwrap_or(name);
        return Target::To(name.split_once('/').map_or(name, |(_, branch)| branch));
    }
    // Git also finds the branch by this name.
    let name = name.strip_prefix("heads/").unwrap_or(name);
    match name {
        "-" | "@{-1}" => Target::Back,
        _ if stays(name) || (checkout && plain.len() > 1) => Target::Stays,
        _ if checkout && names.len() > 1 => Target::Unless(name),
        _ if sure => Target::To(name),
        _ => Target::Maybe(name),
    }
}

impl Guard<'_> {
    /// How sure it is that a commit on `branch` goes to a protected one.
    pub(super) fn risk(&self, branch: &Branch) -> u8 {
        match (self.protected(&branch.name), branch.unsure) {
            (true, false) => 2,
            (_, true) => 1,
            _ => 0,
        }
    }

    /// Whether `name` is a protected branch for some value of what only the shell knows.
    fn may_be_protected(&self, name: &str) -> bool {
        let branches = self.opts["branches"].as_array();
        branches.is_some_and(|all| {
            let mut all = all.iter().filter_map(|name| name.as_str());
            all.any(|branch| may_be(name, branch))
        })
    }

    fn go_to(&mut self, target: Target) {
        let risky = self.risk(&self.current) > 0;
        let name = match target {
            Target::Stays => return,
            Target::Back => {
                if !self.current.unsure {
                    let Branch { name, previous, .. } = &mut self.current;
                    std::mem::swap(name, previous);
                }
                return;
            }
            Target::To(name) | Target::Maybe(name) | Target::Unless(name) => name,
        };
        let kept = match target {
            Target::Unless(_) => risky || self.protected(name),
            // A variable may hold the same name.
            _ if self.protected(name) => false,
            Target::Maybe(_) => risky,
            _ => risky && name.contains('$'),
        };
        if kept || self.may_be_protected(name) {
            self.current.unsure = true;
        } else if !matches!(target, Target::Unless(_)) {
            self.current = Branch {
                name: name.to_owned(),
                unsure: false,
                previous: std::mem::take(&mut self.current.name),
            };
        }
    }

    /// Checks the arguments of `git`.
    pub(super) fn git(&mut self, args: &[String], depth: usize) -> Checked<Option<&'static str>> {
        let (commands, target) = match action(skip_options(args)?) {
            Action::Nothing => return Ok(None),
            Action::Unclear => return Err(Invalid),
            Action::Push(args) => return self.push(args),
            Action::Commit => {
                return match self.risk(&self.current) {
                    2 => Ok(Some("protected-commit")),
                    1 => Err(Invalid),
                    _ => Ok(None),
                };
            }
            Action::Goes(target) => {
                self.go_to(target);
                return Ok(None);
            }
            Action::Renames(old, new) => {
                let current = self
                    .current
                    .name
                    .eq_ignore_ascii_case(old.unwrap_or_default());
                if old.is_none() || (current && !self.current.unsure) {
                    self.go_to(Target::To(new));
                } else if self.protected(new) {
                    // The old one may be the current one.
                    self.current.unsure |= self.risk(&self.current) == 0;
                }
                return Ok(None);
            }
            Action::Elsewhere(command) => {
                let current = std::mem::take(&mut self.current);
                let found = self.inspect(&command, depth + 1);
                self.current = current;
                return found;
            }
            Action::Runs(commands, target) => (commands, target),
        };
        let mut unclear = false;
        for command in commands {
            match self.inspect(&command, depth + 1) {
                Ok(None) => {}
                Err(_) => unclear = true,
                found => return found,
            }
        }
        self.go_to(target);
        (!unclear).then_some(None).ok_or(Invalid)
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
}
