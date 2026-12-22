//! Commands that change the current directory, and where a relative one leads.
#![forbid(unsafe_code)]

use super::{
    command_context::protected_path,
    self_repo,
    windows_hardline::{
        is_ps_non_path_value_flag, is_ps_path_param, protected_root, ps_param_value, PS_DASH_PREFIX,
    },
    wrappers::is_shell_keyword,
};
use std::rc::Rc;

/// Expects a normalized lowercase program name.
pub(super) fn is_change(exe: &str) -> bool {
    matches!(
        exe,
        "cd" | "chdir" | "sl" | "set-location" | "pushd" | "push-location"
    )
}

/// The directory operand, including an attached `-Path:C:\`.
pub(super) fn target(args: &[String]) -> Option<&str> {
    let mut it = args.iter();
    let mut switch = None;
    while let Some(arg) = it.next() {
        if let Some((key, value)) = ps_param_value(arg) {
            if is_ps_path_param(&key) && !value.is_empty() {
                return Some(value);
            }
        } else if is_ps_non_path_value_flag(arg) {
            // The value of `-ErrorAction Stop` is not a directory.
            it.next();
        } else if arg.eq_ignore_ascii_case("/d") && switch.is_none() {
            // The drive switch of cmd, or a POSIX directory when nothing follows.
            switch = Some(arg.as_str());
        } else if !arg.starts_with(PS_DASH_PREFIX) {
            return Some(arg);
        }
    }
    switch
}

fn is_absolute(path: &str) -> bool {
    path.starts_with(['/', '\\', '~', '$', '%']) || path.contains(':')
}

/// Join `target` to the known directory and resolve `.` and `..`. Without a known directory a
/// relative target is kept as written.
pub(super) fn resolve(current: Option<&str>, target: &str) -> String {
    let path = target.replace('\\', "/");
    if is_absolute(target) {
        let climbs = path.split('/').any(|part| part == "..");
        return if climbs {
            collapse(&path)
        } else {
            target.to_owned()
        };
    }
    match current {
        Some(dir) => collapse(&format!("{}/{path}", dir.replace('\\', "/"))),
        None => target.to_owned(),
    }
}

/// The path with `/` separators and without repeated separators, `.`, and `name/..` segments.
/// A closing separator is kept, since it says that the path is a directory.
pub(super) fn normalize(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    let path = path.replace('\\', "/");
    let mut out = collapse(&path);
    if (path.ends_with('/') || path.ends_with("/.")) && !out.ends_with('/') {
        out.push('/');
    }
    out
}

fn collapse(full: &str) -> String {
    let mut rooted = full.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in full.split('/') {
        match part {
            "" | "." => {}
            ".." => match parts.last() {
                Some(last) if parts.len() == 1 && last.ends_with(':') => {}
                Some(last) if parts.len() == 1 && is_home(last) => {
                    rooted = true;
                    parts[0] = "home";
                }
                Some(last) if last.starts_with(['$', '%', '~']) || *last == ".." => {
                    parts.push(part);
                }
                Some(_) => {
                    parts.pop();
                }
                None if rooted => {}
                None => parts.push(part),
            },
            other => parts.push(other),
        }
    }
    let joined = parts.join("/");
    if rooted {
        format!("/{joined}")
    } else if joined.ends_with(':') {
        format!("{joined}/")
    } else if joined.is_empty() {
        ".".to_owned()
    } else {
        joined
    }
}

fn is_home(part: &str) -> bool {
    matches!(
        part.to_ascii_lowercase().as_str(),
        "~" | "$home" | "${home}" | "$env:userprofile" | "%userprofile%"
    )
}

/// The boundary that the unquoted separator at `index` forms, as a command of its own. The lexer
/// drops this control character from its input, so no written command can look like one.
pub(super) fn boundary(text: &str, index: usize) -> Option<Vec<String>> {
    let bytes = text.as_bytes();
    let (last, next) = (
        index.checked_sub(1).map_or(b' ', |i| bytes[i]),
        bytes.get(index + 1).copied().unwrap_or(b' '),
    );
    let kind = match bytes[index] {
        b'(' => "(",
        b')' => ")",
        b'`' => "`",
        b';' => ";",
        b'\n' => "\n",
        // `||` ends a pipeline in the same way as `&&`.
        same @ (b'&' | b'|') if last == same => "&&",
        b'|' if next != b'|' => "|",
        b'&' if !matches!(last, b'|' | b';') && next != b'&' => "&",
        _ => return None,
    };
    Some(vec![format!("{BOUNDARY}{kind}")])
}

const BOUNDARY: &str = "\u{2}:";

/// A directory in the form it was written, when it is known.
pub(super) type Dir = Option<Rc<str>>;

#[derive(Clone, Default)]
struct State {
    dir: Dir,
    previous: Dir,
    /// What `popd` returns to, with the next one first.
    stack: Rc<Vec<Dir>>,
    /// Whether the way to the directory was written for cmd or PowerShell. The directory may not
    /// show it, as for the `/home` that `%USERPROFILE%\..` leads to.
    windows: bool,
}

/// A subshell that has not ended, with what its parent shell returns to.
struct Outer {
    state: State,
    statement: State,
    pipe_start: Option<State>,
    cases: usize,
    backtick: bool,
}

/// Follows the current directory through the commands of one text.
#[derive(Default)]
pub(super) struct Tracker {
    state: State,
    /// The state before the last command.
    before: State,
    /// The state before the current statement, which `&` runs in a subshell.
    statement: State,
    /// The state before the current pipeline, whose commands each run in a subshell.
    pipe_start: Option<State>,
    /// Open `case` commands, whose patterns end with a `)`.
    cases: usize,
    /// The last operator still needs a command, which may follow on a later line.
    open: bool,
    outer: Vec<Outer>,
}

impl Tracker {
    pub(super) fn new(dir: Dir) -> Self {
        let state = State {
            windows: dir.as_deref().is_some_and(is_windows),
            dir,
            ..State::default()
        };
        Self {
            before: state.clone(),
            statement: state.clone(),
            state,
            ..Self::default()
        }
    }

    pub(super) fn dir(&self) -> Option<&str> {
        self.state.dir.as_deref()
    }

    pub(super) fn shared(&self) -> Dir {
        self.state.dir.clone()
    }

    /// Start the `nth` reading of a command. Each reading starts in the same directory.
    /// Returns true for a [`boundary`], which is not a command.
    pub(super) fn command(&mut self, nth: usize, words: &[String]) -> bool {
        if nth > 0 {
            self.state = self.before.clone();
            return false;
        }
        if let Some(kind) = words.first().and_then(|w| w.strip_prefix(BOUNDARY)) {
            self.cross(kind);
            self.before = self.state.clone();
            return true;
        }
        self.before = self.state.clone();
        self.open &= words.is_empty();
        match words
            .iter()
            .find(|w| !is_shell_keyword(w))
            .map(|w| w.as_str())
        {
            Some("case") => self.cases += 1,
            Some("esac") => self.cases = self.cases.saturating_sub(1),
            _ => {}
        }
        false
    }

    /// Whether the directory is one that some shell stays in after a subshell of the others,
    /// and that is worth guarding.
    fn is_guarded(&self) -> bool {
        self.dir().is_some_and(|dir| {
            protected_root(dir)
                || protected_path(dir)
                || self_repo::is_control_dir(dir)
                || self_repo::holds_grants(dir, None)
        })
    }

    fn end_pipeline(&mut self) {
        if let Some(start) = self.pipe_start.take() {
            // zsh and ksh run the last command in the current shell.
            if !self.is_guarded() {
                self.state = start;
            }
        }
    }

    fn cross(&mut self, kind: &str) {
        if kind == "\n" && self.open {
            return;
        }
        self.open = matches!(kind, "|" | "&&");
        let in_backticks = self.outer.last().is_some_and(|outer| outer.backtick);
        let enters = kind == "(" || (kind == "`" && !in_backticks);
        if !enters && kind != "|" {
            self.end_pipeline();
        }
        match kind {
            _ if enters => self.enter(kind == "`"),
            // A pattern of `case` ends here, not a subshell.
            ")" if self.cases > 0 => {}
            ")" | "`" => {
                if let Some(outer) = self.outer.pop() {
                    // cmd also groups with parentheses, but stays in the new directory.
                    if !(self.is_guarded() && self.state.windows) {
                        self.state = outer.state;
                    }
                    self.statement = outer.statement;
                    self.cases = outer.cases;
                    self.pipe_start = outer.pipe_start;
                }
            }
            "|" => {
                let start = self.pipe_start.get_or_insert_with(|| self.before.clone());
                self.state = start.clone();
            }
            // The statement that a later `&` runs in a subshell goes on.
            "&&" => {}
            "&" => {
                // For cmd this only separates two commands.
                if !self.state.windows {
                    self.state = self.statement.clone();
                }
                self.statement = self.state.clone();
            }
            _ => self.statement = self.state.clone(),
        }
    }

    fn enter(&mut self, backtick: bool) {
        self.outer.push(Outer {
            state: self.state.clone(),
            statement: std::mem::replace(&mut self.statement, self.state.clone()),
            pipe_start: self.pipe_start.take(),
            cases: std::mem::take(&mut self.cases),
            backtick,
        });
    }

    /// Apply a command that changes the directory. Returns whether it is one.
    pub(super) fn follow(&mut self, exe: &str, args: &[String]) -> bool {
        let pushes = matches!(exe, "pushd" | "push-location");
        let pops = matches!(exe, "popd" | "pop-location");
        if !pops && !is_change(exe) {
            return false;
        }
        let from = self.state.dir.clone();
        // A POSIX path from the root says nothing about the directory before it.
        self.state.windows &= !target(args).is_some_and(is_absolute);
        self.state.windows |= target(args).is_some_and(is_windows);
        // The directory that `+N` or `-N` counts from the start or the end of the stack.
        let count = self.state.stack.len() + 1;
        let nth = args.iter().find_map(|arg| {
            let index = match arg.strip_prefix('+') {
                Some(n) => n.parse::<usize>().ok()?,
                None => (count - 1).checked_sub(arg.strip_prefix('-')?.parse().ok()?)?,
            };
            (index < count).then_some(index)
        });
        // `-n` changes only the stack.
        if (pushes || pops) && args.iter().take_while(|a| *a != "--").any(|a| a == "-n") {
            let mut stack = self.state.stack.to_vec();
            if pushes {
                if let Some(to) = self.destination(args) {
                    stack.insert(0, to);
                }
            } else {
                let index = nth.unwrap_or(1).saturating_sub(1);
                if index < stack.len() {
                    stack.remove(index);
                }
            }
            self.state.stack = Rc::new(stack);
            return true;
        }
        if pushes || pops {
            let mut dirs = vec![from.clone()];
            dirs.extend(self.state.stack.iter().cloned());
            if pops {
                if dirs.len() > 1 {
                    dirs.remove(nth.unwrap_or(0));
                }
            } else if let Some(nth) = nth {
                dirs.rotate_left(nth);
            } else if let Some(to) = self.destination(args) {
                dirs.insert(0, to);
            } else if exe == "pushd" && dirs.len() > 1 {
                dirs.swap(0, 1);
            } else {
                dirs.insert(0, from.clone());
            }
            self.state.dir = dirs.remove(0);
            self.state.stack = Rc::new(dirs);
        } else {
            self.state.dir = self.destination(args).unwrap_or_else(|| Some("~".into()));
        }
        self.state.windows |= self.dir().is_some_and(is_windows);
        self.state.previous = from;
        true
    }

    fn destination(&self, args: &[String]) -> Option<Dir> {
        if args.iter().any(|a| a == "-") {
            return Some(self.state.previous.clone());
        }
        target(args).map(|to| Some(resolve(self.dir(), to).into()))
    }
}

/// A directory that only cmd or PowerShell, or a POSIX shell on Windows, can be in.
fn is_windows(dir: &str) -> bool {
    dir.contains([':', '\\', '%'])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_directories_are_normalized() {
        for (current, target, expected) in [
            (Some("/tmp"), "..", "/"),
            (Some("/tmp/a"), "..", "/tmp"),
            (Some("/tmp/a"), "../../..", "/"),
            (Some("/tmp"), "/a/../b", "/b"),
            (Some(r"C:\Users\example"), r"..\..", "C:/"),
            (Some(r"C:\"), "..", "C:/"),
            (Some("C:/a"), "b", "C:/a/b"),
            (Some("~"), "..", "/home"),
            (Some("~/a"), "..", "~"),
            (Some("$X"), "..", "$X/.."),
            (None, "..", ".."),
            (None, "/etc", "/etc"),
            (Some("/tmp"), "~", "~"),
            (Some(".collab"), "ref", ".collab/ref"),
            (Some("a"), "..", "."),
            (Some("a"), "../..", ".."),
            (Some("~"), "../..", "/"),
            (Some("~"), "../example", "/home/example"),
        ] {
            assert_eq!(resolve(current, target), expected, "{current:?} {target:?}");
        }
    }

    #[test]
    fn normalized_paths_keep_their_root_and_closing_separator() {
        for (path, expected) in [
            ("", ""),
            ("/", "/"),
            ("//", "/"),
            (".", "."),
            ("./a", "a"),
            ("~/.claude//x/../settings.json", "~/.claude/settings.json"),
            (r"C:\Users\.\example\", "C:/Users/example/"),
            ("C:/..", "C:/"),
            ("a//b/.", "a/b/"),
            ("../a/../b", "../b"),
            ("$X/../a", "$X/../a"),
            ("~/../example/.ssh/id_rsa", "/home/example/.ssh/id_rsa"),
            ("$HOME/../example/a", "/home/example/a"),
            ("%USERPROFILE%/../example/a", "/home/example/a"),
            ("$env:USERPROFILE/../example/a", "/home/example/a"),
            ("~/x/../../example/", "/home/example/"),
        ] {
            assert_eq!(normalize(path), expected, "{path:?}");
        }
    }

    #[test]
    fn the_directory_operand_is_the_first_path() {
        for (args, expected) in [
            (&["-ErrorAction", "Stop", "C:/"][..], Some("C:/")),
            (&["C:/", "-ErrorAction", "Stop"], Some("C:/")),
            (&["-Path", "C:/", "-EA", "Stop"], Some("C:/")),
            (&["-Path:C:/", "-PassThru"], Some("C:/")),
            (&["/d", "C:/"], Some("C:/")),
            (&["/a"], Some("/a")),
            (&["/d"], Some("/d")),
            (&["-P", "--", "/a"], Some("/a")),
            (&["-PassThru"], None),
            (&[], None),
        ] {
            let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
            assert_eq!(target(&args), expected, "{args:?}");
        }
    }

    #[test]
    fn the_directory_stack_is_followed() {
        let mut dirs = Tracker::new(Some("/src".into()));
        for (command, expected) in [
            ("pushd /a", "/a"),
            ("pushd b", "/a/b"),
            ("pushd", "/a"),
            ("popd", "/a/b"),
            ("popd", "/src"),
            ("popd", "/src"),
            ("pushd /a", "/a"),
            ("pushd /b", "/b"),
            ("pushd +2", "/src"),
            ("popd +1", "/src"),
            ("popd", "/a"),
            ("cd -", "/src"),
            ("pushd -n /c", "/src"),
            ("popd", "/c"),
            ("pushd /d", "/d"),
            ("pushd /e", "/e"),
            ("popd -n", "/e"),
            ("popd", "/c"),
            ("cd", "~"),
            ("ls /", "~"),
        ] {
            let words: Vec<String> = command.split(' ').map(str::to_owned).collect();
            dirs.follow(&words[0], &words[1..]);
            assert_eq!(dirs.dir(), Some(expected), "{command:?}");
        }
    }
}
