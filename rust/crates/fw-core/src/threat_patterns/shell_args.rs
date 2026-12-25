//! How shells read their own arguments, for every guard that follows a nested shell.
#![forbid(unsafe_code)]

use super::shell::PARAM_PREFIX;

/// Shells that run POSIX-like command text with `-c`.
pub fn is_posix_shell(exe: &str) -> bool {
    matches!(
        exe,
        "sh" | "bash" | "rbash" | "dash" | "ash" | "zsh" | "ksh" | "mksh" | "fish" | "csh" | "tcsh"
    )
}

pub fn is_powershell(exe: &str) -> bool {
    matches!(exe, "pwsh" | "powershell" | "pwsh-preview")
}

/// Where a POSIX shell takes its commands from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellSource<'a> {
    /// The text given with `-c`, or `None` when it is missing.
    Command(Option<&'a str>),
    Script(&'a str),
    Input,
}

/// A shell's command source, and what it runs before that.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellArgs<'a> {
    pub source: ShellSource<'a>,
    /// A file, as in `bash --rcfile file`.
    pub startup: Option<&'a str>,
    /// Command texts, as in `fish -C text`.
    pub init: Vec<&'a str>,
    /// False when an option of Fish is unknown or lacks its value.
    pub known: bool,
}

impl ShellArgs<'_> {
    /// All command text in the arguments, or `None` when `-c` is given without any.
    pub fn text(&self) -> Option<String> {
        let mut texts = self.init.clone();
        if let ShellSource::Command(text) = self.source {
            texts.push(text?);
        }
        Some(texts.join("\n"))
    }
}

/// Option names that a cluster of short flags takes from the next arguments. Each
/// `o` or `O` takes one, wherever it stands, as in `bash -oe errexit -c ...`.
pub(super) fn option_names(flags: &str) -> usize {
    flags.chars().filter(|c| matches!(c, 'o' | 'O')).count()
}

/// Bash also accepts these after a single dash.
fn is_bash_long_option(name: &str) -> bool {
    matches!(
        name,
        "debug"
            | "debugger"
            | "dump-po-strings"
            | "dump-strings"
            | "help"
            | "init-file"
            | "login"
            | "noediting"
            | "noprofile"
            | "norc"
            | "posix"
            | "protected"
            | "rcfile"
            | "restricted"
            | "verbose"
            | "version"
            | "wordexp"
    )
}

/// Reads the arguments of the shell `exe`. Options may also follow `-c`, as in
/// `bash -c -e 'text'`.
pub fn shell_args<'a>(exe: &str, args: &'a [String]) -> ShellArgs<'a> {
    if exe == "fish" {
        return fish_args(args);
    }
    let text = |at: usize| args.get(at).map(String::as_str);
    let (mut at, mut command, mut input, mut startup) = (0, false, false, None);
    while let Some(arg) = text(at) {
        if !arg.starts_with(['-', '+']) {
            break;
        }
        at += 1;
        if matches!(arg, "-" | "--") {
            break;
        }
        let single = |name: &&str| matches!(exe, "bash" | "rbash") && is_bash_long_option(name);
        let long = arg
            .strip_prefix("--")
            .or_else(|| arg.strip_prefix('-').filter(single));
        if let Some(name) = long {
            if let Some(body) = name.strip_prefix("command=") {
                return ShellArgs {
                    source: ShellSource::Command(Some(body)),
                    startup,
                    init: Vec::new(),
                    known: true,
                };
            }
            command |= name == "command";
            if matches!(name, "rcfile" | "init-file") {
                startup = text(at);
                at += 1;
            } else if name == "emulate" && exe == "zsh" {
                at += 1;
            }
            continue;
        }
        let mut flags = &arg[1..];
        let mut names = option_names(flags);
        if matches!(exe, "zsh" | "ksh" | "mksh") {
            // The value may be attached, as in `zsh -oerrexit`. It ends the cluster.
            let has_value = |c: char| c == 'o' || (c == 'T' && exe == "mksh");
            names = 0;
            if let Some(end) = flags.find(has_value) {
                let missing = end + 1 == flags.len();
                if missing && flags.ends_with('T') {
                    at += 1;
                } else {
                    names = usize::from(missing);
                }
                flags = &flags[..end];
            }
        }
        if arg.starts_with('-') {
            command |= flags.contains('c');
            input |= flags.contains('s');
        }
        for _ in 0..names {
            // No option name starts with a dash.
            at += usize::from(text(at).is_some_and(|name| !name.starts_with(['-', '+'])));
        }
    }
    let source = match text(at) {
        body if command => ShellSource::Command(body),
        Some(file) if !input => ShellSource::Script(file),
        _ => ShellSource::Input,
    };
    ShellArgs {
        source,
        startup,
        init: Vec::new(),
        known: true,
    }
}

/// The long options of Fish, each with a short one. Those that take a value have the
/// letter of an option in [`FISH_VALUES`].
const FISH_LONG_FLAGS: &[(&str, char)] = &[
    ("command", 'c'),
    ("init-command", 'C'),
    ("debug", 'd'),
    ("debug-output", 'o'),
    ("debug-stack-frames", 'D'),
    ("features", 'f'),
    ("profile", 'p'),
    ("profile-startup", 'p'),
    ("help", 'h'),
    ("interactive", 'i'),
    ("login", 'l'),
    ("no-config", 'N'),
    ("no-execute", 'n'),
    ("print-debug-categories", 'h'),
    ("print-rusage-self", 'h'),
    ("private", 'P'),
    ("version", 'v'),
];
const FISH_VALUES: [char; 7] = ['c', 'C', 'd', 'D', 'f', 'o', 'p'];
const FISH_SWITCHES: [char; 7] = ['h', 'i', 'l', 'N', 'n', 'P', 'v'];

/// The short option for the long option `name`, unless that is short for several.
fn fish_option(name: &str) -> Option<char> {
    let long = |test: fn(&str, &str) -> bool| {
        let mut found = FISH_LONG_FLAGS.iter().filter(|(full, _)| test(full, name));
        found.next().filter(|_| found.next().is_none())
    };
    let flag =
        long(|full, name| full == name).or_else(|| long(|full, name| full.starts_with(name)));
    flag.map(|(_, short)| *short)
}

/// Fish runs the text of every `-C` and `-c`. As in `getopt`, a value may be attached
/// to its option and long names may be cut short. Fish stops at an unknown option, but
/// a later version may know it, so the rest is still read.
fn fish_args(args: &[String]) -> ShellArgs<'_> {
    let (mut init, mut commands, mut missing) = (Vec::new(), Vec::new(), false);
    let mut args = args.iter().map(String::as_str);
    let (mut script, mut known) = (None, true);
    while let Some(arg) = args.next() {
        if arg == "--" {
            script = args.next();
            break;
        }
        let Some(flags) = arg.strip_prefix('-').filter(|flags| !flags.is_empty()) else {
            script = Some(arg);
            break;
        };
        let (option, attached) = if let Some(name) = flags.strip_prefix('-') {
            let (name, value) = name
                .split_once('=')
                .map_or((name, None), |(name, value)| (name, Some(value)));
            let option = fish_option(name);
            known &= option.is_some();
            (option.filter(|short| FISH_VALUES.contains(short)), value)
        } else {
            let at = flags.find(FISH_VALUES);
            let switches = &flags[..at.unwrap_or(flags.len())];
            known &= switches.chars().all(|c| FISH_SWITCHES.contains(&c));
            let option = at.and_then(|at| flags[at..].chars().next());
            let value = at.map(|at| &flags[at + 1..]);
            (option, value.filter(|value| !value.is_empty()))
        };
        if let Some(option) = option {
            let value = attached.or_else(|| args.next());
            known &= value.is_some();
            match option {
                'c' => {
                    missing |= value.is_none();
                    commands.extend(value);
                }
                'C' => init.extend(value),
                _ => {}
            }
        }
    }
    let last = commands.pop();
    init.append(&mut commands);
    let source = match script {
        _ if missing || last.is_some() => ShellSource::Command(last),
        Some(file) => ShellSource::Script(file),
        None => ShellSource::Input,
    };
    ShellArgs {
        source,
        startup: None,
        init,
        known,
    }
}

/// The arguments of `su`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuArgs<'a> {
    /// What the shell started by `su` reads.
    pub shell: ShellArgs<'a>,
    /// False when an option is unknown or lacks its value.
    pub known: bool,
}

const SU_LONG_FLAGS: &[(&str, bool)] = &[
    ("command", true),
    ("session-command", true),
    ("shell", true),
    ("group", true),
    ("supp-group", true),
    ("whitelist-environment", true),
    ("login", false),
    ("fast", false),
    ("preserve-environment", false),
    ("pty", false),
    ("no-pty", false),
    ("help", false),
    ("version", false),
];

/// Reads the arguments of `su`. As in `getopt`, a value may be attached to its option,
/// long names may be cut short, and options may follow the user name. The shell gets
/// the arguments after the user name.
pub fn su_args(args: &[String]) -> SuArgs<'_> {
    let (mut commands, mut known, mut at) = (Vec::new(), true, 0);
    let (mut operands, mut rest) = (0, args.len());
    let mut only_operands = false;
    while let Some(arg) = args.get(at) {
        at += 1;
        let flags = arg.strip_prefix('-').filter(|flags| !flags.is_empty());
        let Some(flags) = flags.filter(|_| !only_operands) else {
            // `-` alone asks for a login shell. The next operand is the user name.
            operands += usize::from(arg != "-");
            if operands == 2 && rest == args.len() {
                rest = at - 1;
            }
            continue;
        };
        if flags == "-" {
            only_operands = true;
            continue;
        }
        let (command, attached) = if let Some(name) = flags.strip_prefix('-') {
            let (name, value) = name
                .split_once('=')
                .map_or((name, None), |(name, value)| (name, Some(value)));
            let flag = SU_LONG_FLAGS
                .iter()
                .find(|(full, _)| full.starts_with(name));
            known &= flag.is_some();
            let Some((full, true)) = flag else {
                continue;
            };
            (full.ends_with("command"), value)
        } else {
            let Some(end) = flags.find(|c| !matches!(c, 'l' | 'm' | 'p' | 'f' | 'P' | 'T')) else {
                continue;
            };
            let flag = &flags[end..];
            if !flag.starts_with(['c', 's', 'g', 'G', 'w']) {
                known &= matches!(flag, "h" | "V");
                continue;
            }
            let value = &flag[1..];
            (flag.starts_with('c'), (!value.is_empty()).then_some(value))
        };
        let value = attached.or_else(|| {
            at += 1;
            args.get(at - 1).map(String::as_str)
        });
        known &= value.is_some();
        if command {
            commands.extend(value);
        }
    }
    let mut shell = shell_args("sh", &args[rest..]);
    if let Some(last) = commands.pop() {
        shell.source = ShellSource::Command(Some(last));
        shell.init = commands;
    }
    SuArgs { shell, known }
}

/// The words that `eval`, `.` and `source` use, without a leading `--`.
pub fn after_dashes(args: &[String]) -> &[String] {
    match args {
        [first, rest @ ..] if first == "--" => rest,
        _ => args,
    }
}

/// The file that `.` or `source` runs, after options such as the search path in
/// `. -p path file`. The second value is false when an option is unknown.
pub fn sourced_file(args: &[String]) -> (Option<&str>, bool) {
    let mut at = 0;
    loop {
        match args.get(at).map(String::as_str) {
            Some("--") => return (args.get(at + 1).map(String::as_str), true),
            Some("-p") => at += 2,
            Some(arg) if arg.starts_with("-p") => at += 1,
            Some(arg) if arg.len() > 1 && arg.starts_with('-') => return (None, false),
            file => return (file, true),
        }
    }
}

/// The characters of [`PARAM_PREFIX`] that also start an option in pairs.
const DASHES: [char; 4] = ['-', '\u{2013}', '\u{2014}', '\u{2015}'];

/// Where PowerShell takes its commands from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerShellSource<'a> {
    /// Text, or a script and its arguments. PowerShell joins them with spaces.
    Command(&'a [String]),
    File(&'a [String]),
    Encoded,
    Input,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PowerShellArgs<'a> {
    pub source: PowerShellSource<'a>,
    /// False when an option is unknown or lacks its value.
    pub known: bool,
    /// The source after an unknown option, for a version that knows that option.
    pub later: Option<PowerShellSource<'a>>,
}

impl PowerShellArgs<'_> {
    /// All command text in the arguments, or `None` when there is none.
    pub fn text(&self) -> Option<String> {
        let texts = [Some(self.source), self.later].into_iter().flatten();
        let texts: Vec<String> = texts
            .filter_map(|source| match source {
                PowerShellSource::Command(text) if !text.is_empty() => Some(text.join(" ")),
                _ => None,
            })
            .collect();
        (!texts.is_empty()).then(|| texts.join("\n"))
    }
}

#[derive(Clone, Copy)]
enum Flag {
    Switch,
    Value,
    Command,
    File,
    Encoded,
}

/// Options by their full name and the length of the shortest accepted form.
const POWERSHELL_FLAGS: &[(&str, usize, Flag)] = &[
    ("command", 1, Flag::Command),
    ("commandwithargs", 8, Flag::Command),
    ("cwa", 3, Flag::Command),
    ("file", 1, Flag::File),
    ("encodedcommand", 1, Flag::Encoded),
    ("ec", 2, Flag::Encoded),
    ("encodedarguments", 8, Flag::Value),
    ("ea", 2, Flag::Value),
    ("executionpolicy", 2, Flag::Value),
    ("ep", 2, Flag::Value),
    ("windowstyle", 1, Flag::Value),
    ("workingdirectory", 2, Flag::Value),
    ("wd", 2, Flag::Value),
    ("inputformat", 2, Flag::Value),
    ("if", 2, Flag::Value),
    ("interactive", 1, Flag::Switch),
    ("outputformat", 1, Flag::Value),
    ("of", 2, Flag::Value),
    ("version", 1, Flag::Value),
    ("configurationname", 4, Flag::Value),
    ("configurationfile", 4, Flag::Value),
    ("custompipename", 2, Flag::Value),
    ("settingsfile", 2, Flag::Value),
    ("psconsolefile", 1, Flag::Value),
    ("noprofile", 3, Flag::Switch),
    ("nologo", 3, Flag::Switch),
    ("noninteractive", 4, Flag::Switch),
    ("noexit", 3, Flag::Switch),
    ("noprofileloadtime", 10, Flag::Switch),
    ("login", 1, Flag::Switch),
    ("sta", 1, Flag::Switch),
    ("mta", 1, Flag::Switch),
    ("sshservermode", 3, Flag::Switch),
    ("help", 1, Flag::Switch),
    ("?", 1, Flag::Switch),
];

/// Windows PowerShell does not know the option `name`, short for `full`, at this place.
/// Then it runs the option and all that follows as text.
fn is_new_option(name: &str, full: &str, at: usize) -> bool {
    match full {
        "custompipename" | "settingsfile" | "configurationfile" | "login" | "interactive"
        | "noprofileloadtime" | "sshservermode" => {
            // `-se` is `-ServerMode`.
            name != "se"
        }
        "configurationname" => name.len() < "config".len(),
        "mta" => name != full,
        "version" | "psconsolefile" => at > 0,
        _ => false,
    }
}

/// Reads the arguments of the PowerShell `exe`, which accepts shortened option names after a
/// dash or a slash, with blanks around them. An unknown word after a slash is a path, or
/// text if another prefix follows. An option never has its value attached: Windows
/// PowerShell runs `-c:;...` as text, like any unknown option.
pub fn powershell_args<'a>(exe: &str, args: &'a [String]) -> PowerShellArgs<'a> {
    let (mut at, mut known, mut unknown) = (0, true, None);
    let source = loop {
        let Some(arg) = args.get(at) else {
            break PowerShellSource::Input;
        };
        let arg = arg.trim();
        let name = arg.strip_prefix(PARAM_PREFIX).unwrap_or_default();
        let doubled = name.starts_with(PARAM_PREFIX);
        if name.is_empty() || (doubled && arg.starts_with('/')) {
            break PowerShellSource::Command(&args[at..]);
        }
        // Only newer versions know `--file`, and none knows `---file` or `-/file`.
        let second = name.strip_prefix(DASHES).unwrap_or(name);
        if doubled && (exe == "powershell" || second.starts_with(PARAM_PREFIX)) {
            unknown.get_or_insert(at);
        }
        let mut name = name.trim_start_matches(PARAM_PREFIX).to_ascii_lowercase();
        // Newer versions read `-i` as `-Interactive`.
        if exe == "powershell" && name == "i" {
            name.push('n');
        }
        let flag = POWERSHELL_FLAGS
            .iter()
            .find(|(full, least, _)| name.len() >= *least && full.starts_with(&name));
        if exe == "powershell" && flag.is_some_and(|(full, ..)| is_new_option(&name, full, at)) {
            unknown.get_or_insert(at);
        }
        match flag.map(|(_, _, flag)| flag) {
            Some(Flag::Command) => break PowerShellSource::Command(&args[at + 1..]),
            Some(Flag::File) => break PowerShellSource::File(&args[at + 1..]),
            Some(Flag::Encoded) => break PowerShellSource::Encoded,
            Some(Flag::Switch) => {}
            Some(Flag::Value) => {
                at += 1;
                known &= at < args.len();
            }
            None if arg.starts_with('/') => break PowerShellSource::Command(&args[at..]),
            None => {
                unknown.get_or_insert(at);
            }
        }
        at += 1;
    };
    match unknown {
        Some(at) => PowerShellArgs {
            source: PowerShellSource::Command(&args[at..]),
            known: false,
            later: Some(source),
        },
        None => PowerShellArgs {
            source,
            known,
            later: None,
        },
    }
}
