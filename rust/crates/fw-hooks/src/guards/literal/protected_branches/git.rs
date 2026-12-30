//! What the arguments of `git` do to a protected branch.

use super::{expands, Branch, Checked, Guard, Invalid, MAX_DEPTH};
use crate::guards::literal::git_names::mentions_git;
use crate::guards::literal::powershell::{write_words, UNKNOWN};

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
    /// To one that was the current one still earlier.
    Earlier,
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
    /// Runs these commands on the way to a branch.
    Runs(Vec<String>, Target<'a>),
    /// Runs these in other repositories.
    Elsewhere(Vec<String>),
    /// Runs Git with these arguments in several repositories, which may include this one.
    Repeats(&'a [String]),
}

/// The verbs that the rules look at.
const VERBS: [&str; 13] = [
    "push",
    "commit",
    "checkout",
    "switch",
    "branch",
    "symbolic-ref",
    "stash",
    "rebase",
    "bisect",
    "submodule",
    "difftool",
    "filter-branch",
    "for-each-repo",
];

/// How many places are told apart.
const PLACES: usize = 8;

/// Whether this option of `git` takes the next argument.
fn takes_value(option: &str) -> bool {
    matches!(
        option,
        "-c" | "-C"
            | "--work-tree"
            | "--git-dir"
            | "--config-env"
            | "--namespace"
            | "--attr-source"
            | "--shallow-file"
    )
}

/// Skips the options of `git` that stand before its verb.
pub(in crate::guards) fn skip_options<T: AsRef<str>>(mut args: &[T]) -> Checked<&[T]> {
    while let Some((a, tail)) = args.split_first() {
        let a = a.as_ref();
        if !a.starts_with('-') {
            break;
        }
        args = if takes_value(a) {
            tail.get(1..).ok_or(Invalid)?
        } else {
            tail
        };
    }
    Ok(args)
}

/// Names the repository that options such as `-C` choose. Empty for the one of the shell.
fn place(args: &[String]) -> String {
    let mut place = String::new();
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next().filter(|arg| arg.starts_with('-')) {
        let value = if takes_value(arg) {
            args.next()
        } else {
            arg.split_once('=').map(|(_, value)| value)
        };
        let chooses = ["-C", "--git-dir", "--work-tree"];
        if !chooses.contains(&arg.split('=').next().unwrap_or(arg)) {
            continue;
        }
        let value = value.unwrap_or_default().trim_end_matches('/');
        let here = [
            "", ".", ".git", "./.git", "$PWD", "${PWD}", "$(pwd)", "`pwd`",
        ];
        if !here.contains(&value) {
            place.extend([value, "\n"]);
        }
    }
    place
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
                    Action::Elsewhere(for_each(skip_flags(rest)))
                }
                _ => Action::Nothing,
            }
        }
        // These run what some of their options hold.
        "difftool" | "filter-branch" if rest.iter().any(|arg| mentions_git(arg)) => Action::Unclear,
        "for-each-repo" => Action::Repeats(repeated(rest)),
        verb if expands(verb) && VERBS.iter().any(|name| may_be(verb, name)) => Action::Unclear,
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

/// The texts that `git submodule foreach` runs for `args`. A shell reads the first one, and gets
/// the others as its arguments.
fn for_each(args: &[String]) -> Vec<String> {
    let Some((text, rest)) = args.split_first().filter(|(_, rest)| !rest.is_empty()) else {
        return args.to_vec();
    };
    let mut more = String::new();
    write_words(rest, &mut more);
    let names = ["\"$@\"", "$@", "$*"].iter();
    let filled = names.fold(text.clone(), |text, name| {
        text.replacen(name, more.trim_end(), 2)
    });
    vec![text.clone(), format!("{filled} {more}")]
}

/// The arguments that `git for-each-repo` with `args` gives to Git.
fn repeated(mut args: &[String]) -> &[String] {
    while let Some((arg, tail)) = args.split_first().filter(|(arg, _)| arg.starts_with('-')) {
        args = tail;
        if arg == "--" {
            break;
        }
        // Git takes the start of a name for the name.
        if arg.len() > 2 && "--config".starts_with(arg.as_str()) {
            args = tail.get(1..).unwrap_or_default();
        }
    }
    args
}

/// The branch that `git branch` with `args` renames.
fn renames(args: &[String]) -> Action<'_> {
    let (mut moves, mut names) = (false, Vec::new());
    // Git refuses to delete or to copy a branch at the same time.
    let mut others = false;
    for arg in args.iter().map(String::as_str) {
        if let Some(name) = arg.strip_prefix("--") {
            moves |= name.len() > 1 && "move".starts_with(name);
            others |= name.len() > 2 && ["delete", "copy"].iter().any(|to| to.starts_with(name));
        } else if let Some(flags) = arg.strip_prefix('-') {
            // The rest of `-u` is the name of a branch.
            let flags = flags.split('u').next().unwrap_or_default();
            moves |= flags.contains(['m', 'M']);
            others |= flags.contains(['d', 'D', 'c', 'C']);
        } else {
            names.push(arg);
        }
    }
    match *names {
        _ if others => Action::Nothing,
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

/// The parts of `text` around its variables, such as `$a` and `${a}`.
fn around_variables(text: &str) -> Vec<&str> {
    let mut parts = text.split('$');
    let mut around = vec![parts.next().unwrap_or_default()];
    around.extend(parts.map(|part| {
        let is_name = |c: char| c == '_' || c.is_alphanumeric();
        let len = match part.find('}') {
            Some(end) if part.starts_with('{') => end + 1,
            _ if part.starts_with(is_name) => part.find(|c| !is_name(c)).unwrap_or(part.len()),
            // Such as `$?`.
            _ => part.chars().next().map_or(0, char::len_utf8),
        };
        &part[len..]
    }));
    around
}

/// Whether `word` is `name` for some value of what only the shell knows. Without a command in
/// it, it is not.
fn may_be(word: &str, name: &str) -> bool {
    let (word, name) = (word.to_lowercase(), name.to_lowercase());
    let Some((before, after)) = around_expansion(&word) else {
        return false;
    };
    let mut parts = around_variables(before);
    parts.extend(around_variables(after));
    let (first, last) = (parts.remove(0), parts.pop().unwrap_or_default());
    let rest = name.strip_prefix(first);
    let rest = rest.and_then(|rest| rest.strip_suffix(last));
    let end = parts
        .iter()
        .try_fold(rest.unwrap_or_default(), |rest, part| {
            rest.split_once(part).map(|(_, rest)| rest)
        });
    rest.is_some() && end.is_some()
}

/// Whether the program `word` may be Git, as in `/bin/$(echo git)`.
pub(in crate::guards) fn may_be_git(word: &str) -> bool {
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
            if is("no-track", 4) {
                tracks = false;
            } else if is("track", 1) {
                tracks = true;
            }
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
    let earlier = name.strip_prefix("@{-");
    let earlier = earlier.and_then(|name| name.strip_suffix('}')?.parse().ok());
    match name {
        "-" => Target::Back,
        _ if earlier == Some(1_u32) => Target::Back,
        _ if earlier.is_some() => Target::Earlier,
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

    /// Like `risk`, but for all places at once.
    pub(super) fn danger(&self, branch: &Branch) -> u8 {
        let others = branch.others.iter().map(|other| self.risk(other));
        self.risk(branch) + others.sum::<u8>()
    }

    /// Notes that no protected branch is surely the current one.
    pub(super) fn doubt(&mut self) {
        let mut current = std::mem::take(&mut self.current);
        for other in &mut current.others {
            other.unsure |= self.protected(&other.name);
        }
        current.unsure |= self.protected(&current.name);
        self.current = current;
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
            Target::Earlier => {
                self.current.unsure = true;
                return;
            }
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
                place: String::new(),
                others: std::mem::take(&mut self.current.others),
            };
        }
    }

    /// Checks the arguments of `git`.
    pub(super) fn git(&mut self, args: &[String], depth: usize) -> Checked<Option<&'static str>> {
        let place = place(args);
        if place.is_empty() {
            return self.git_there(args, depth);
        }
        let mut here = self.current.clone();
        let known = here.others.iter().position(|other| other.place == place);
        // Without a switch there, it may be the same repository.
        let start = match known {
            Some(at) => here.others.remove(at),
            None => here.clone(),
        };
        self.current = Branch {
            others: Vec::new(),
            ..start.clone()
        };
        let found = self.git_there(args, depth);
        let there = std::mem::replace(&mut self.current, here);
        let moved = there.name != start.name
            || there.unsure != start.unsure
            || there.previous != start.previous;
        if moved || known.is_some() {
            let there = Branch { place, ..there };
            let follows = moved && self.current.place == there.place;
            if follows || self.risk(&there) > self.risk(&self.current) {
                self.current = Branch {
                    others: std::mem::take(&mut self.current.others),
                    ..there.clone()
                };
            }
            if self.current.others.len() == PLACES {
                self.current.others.remove(0);
            }
            self.current.others.push(there);
        }
        found
    }

    /// Checks them in the repository that they choose.
    fn git_there(&mut self, args: &[String], depth: usize) -> Checked<Option<&'static str>> {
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
            Action::Repeats(_) if depth > MAX_DEPTH => return Err(Invalid),
            Action::Repeats(args) => {
                let start = self.current.clone();
                let found = self.git(args, depth + 1);
                if self.danger(&start) > self.danger(&self.current) {
                    self.current = start;
                }
                return found;
            }
            Action::Elsewhere(commands) => (commands, None),
            Action::Runs(commands, target) => (commands, Some(target)),
        };
        let mut start = self.current.clone();
        match target {
            None => self.current = Branch::default(),
            Some(Target::Stays) => {}
            // It is there before it runs them, and also at the end.
            Some(target) => {
                self.go_to(target);
                start.clone_from(&self.current);
            }
        }
        let mut unclear = false;
        for command in commands {
            match self.inspect(&command, depth + 1) {
                Ok(None) => {}
                Err(_) => unclear = true,
                found => return found,
            }
        }
        if target != Some(Target::Stays) {
            self.current = start;
        }
        (!unclear).then_some(None).ok_or(Invalid)
    }

    fn push(&mut self, args: &[String]) -> Checked<Option<&'static str>> {
        let mut refs = Vec::new();
        let mut it = args.iter();
        let mut options = true;
        // Only running such a command tells where this goes.
        let mut unclear = false;
        while let Some(a) = it.next() {
            if options && a == "--" {
                options = false;
            } else if options && a.starts_with('-') && a.len() > 1 {
                let all = ["--all", "--mirror", "--branches"];
                // Git takes the start of a name for the name.
                if a.len() > 2 && all.iter().any(|name| name.starts_with(a.as_str())) {
                    return Ok(Some("protected-push"));
                }
                unclear |= expands(a.split('=').next().unwrap_or(a));
                match a.as_str() {
                    "-o"
                    | "--push-option"
                    | "--repo"
                    | "--receive-pack"
                    | "--exec"
                    | "--recurse-submodules" => {
                        // Such a value may be several arguments.
                        unclear |= it.next().ok_or(Invalid)? == UNKNOWN;
                    }
                    _ => {}
                }
            } else {
                unclear |= [UNKNOWN, "$(", "`"].iter().any(|by| a.contains(by));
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
        (!unclear).then_some(None).ok_or(Invalid)
    }
}
