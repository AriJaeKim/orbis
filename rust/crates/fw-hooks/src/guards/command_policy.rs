//! Read-only classification of sensitive paths and command chains.
#![forbid(unsafe_code)]
use super::{
    command_context::short_value,
    directories, redirects, self_repo,
    shell::Finding,
    windows_hardline::{self as win, normalize_exe},
};

#[derive(Default)]
pub(super) struct Policy {
    /// A command named a credential, if only to list it.
    named: bool,
    /// A command named a credential in a way that needs review.
    credential: bool,
    /// A command could read the credential itself, not only its name or mode.
    content: bool,
    /// A network command could send data that another command produced.
    sends: bool,
    /// Some text of the command contains a pipe.
    pub(super) piped: bool,
    /// `xargs` or `parallel` turns piped data into arguments.
    fed: bool,
}

const NETWORK: &[&str] = &[
    "curl",
    "wget",
    "ssh",
    "scp",
    "sftp",
    "rsync",
    "nc",
    "ncat",
    "netcat",
    "socat",
    "iwr",
    "irm",
    "invoke-webrequest",
    "invoke-restmethod",
];

/// Commands that read names, modes, and owners but never file contents.
fn reads_metadata_only(exe: &str) -> bool {
    matches!(
        exe,
        "ls" | "dir"
            | "gci"
            | "get-childitem"
            | "get-item"
            | "gi"
            | "get-acl"
            | "test-path"
            | "stat"
            | "du"
            | "chmod"
            | "chown"
            | "chgrp"
            | "icacls"
            | "mkdir"
            | "test"
            | "["
            | "[["
    )
}

/// Whether an `rsync` command names another host.
fn is_remote_copy(args: &[String]) -> bool {
    redirects::plain(args).iter().any(|arg| {
        let host = arg.split('/').next().unwrap_or("");
        !arg.starts_with('-')
            && !arg.contains(char::is_whitespace)
            // One letter before the colon is a drive.
            && host.find(':').is_some_and(|at| at > 1)
    })
}

/// Whether a command connects to another host.
fn is_network(exe: &str, args: &[String]) -> bool {
    NETWORK.contains(&exe) && (exe != "rsync" || is_remote_copy(args))
}

/// Commands that send what they read from a pipe without an option that says so.
fn sends_stdin(exe: &str) -> bool {
    matches!(
        exe,
        "ssh"
            | "sftp"
            | "nc"
            | "ncat"
            | "netcat"
            | "socat"
            | "iwr"
            | "irm"
            | "invoke-webrequest"
            | "invoke-restmethod"
    )
}

const WEB_SWITCHES: &[&str] = &[
    "allowinsecureredirect",
    "allowunencryptedauthentication",
    "debug",
    "disablekeepalive",
    "followrellink",
    "noproxy",
    "passthru",
    "preserveauthorizationonredirect",
    "preservehttpmethodonredirect",
    "proxyusedefaultcredentials",
    "resume",
    "skipcertificatecheck",
    "skipheadervalidation",
    "skiphttperrorcheck",
    "usebasicparsing",
    "usedefaultcredentials",
    "verbose",
];

/// Whether `name` is a switch of a PowerShell web command, which takes no value.
fn is_web_switch(name: &str) -> bool {
    name != "proxy" && WEB_SWITCHES.iter().any(|switch| switch.starts_with(name))
}

/// Whether a PowerShell web command names its address. A word after an option other than a
/// switch is the value of that option.
fn names_address(words: &[String]) -> bool {
    let mut it = words.iter();
    while let Some(word) = it.next() {
        let Some(option) = word.strip_prefix(win::PS_DASH_PREFIX) else {
            return true;
        };
        let option = option.to_ascii_lowercase();
        let (name, attached) = option.split_once(':').unwrap_or((&option, ""));
        if is_web_switch(name) {
            continue;
        }
        let value = !attached.is_empty() || it.next().is_some();
        if value && "uri".starts_with(name) {
            return true;
        }
    }
    false
}

/// Whether an argument of a PowerShell web command is an expression: its address, or the value
/// of its last option, as in `-Headers @{X=(...)}`. The lexer reads the expression as other
/// commands.
fn takes_expression(args: &[String]) -> bool {
    let words = redirects::plain(args);
    if !names_address(words) {
        return true;
    }
    let Some(last) = words.last() else {
        return true;
    };
    // The lexer leaves only the `@` of `@{...}`.
    let last = match last.strip_suffix('@') {
        Some("") => words.len().checked_sub(2).map_or("", |at| &words[at]),
        Some(option) => option,
        None => last,
    };
    // An array goes on after a comma, as in `-Body 'a',(...)`.
    last.ends_with(',')
        || last.strip_prefix(win::PS_DASH_PREFIX).is_some_and(|name| {
            let name = name.strip_suffix(':').unwrap_or(name);
            !name.contains(':') && !is_web_switch(&name.to_ascii_lowercase())
        })
}

/// Whether a curl option reads its value, or a part of it, from a file.
fn curl_sends_file(args: &[String], at: usize) -> bool {
    let arg = &args[at];
    let next = || args.get(at + 1).map_or("", String::as_str);
    if let Some(long) = arg.strip_prefix("--") {
        let (name, value) = long.split_once('=').unwrap_or_else(|| (long, next()));
        return [
            "data",
            "form",
            "upload-file",
            "json",
            "config",
            "expand-",
            "variable",
        ]
        .iter()
        .any(|name| long.starts_with(name))
            || (matches!(name, "header" | "proxy-header") && value.starts_with('@'))
            || (name == "url-query" && value.contains('@'));
    }
    match short_value(arg, "AbcCdDeEFhHKmoPQrtTuUwxXyYz") {
        Some(('d' | 'F' | 'T' | 'K', _)) => true,
        Some(('H', "")) => next().starts_with('@'),
        Some(('H', value)) => value.starts_with('@'),
        _ => false,
    }
}

/// Whether a network command sends more than its own literal arguments: an upload option, a
/// file copy, or an expansion. Takes the arguments in their original case.
fn sends_data(exe: &str, args: &[String]) -> bool {
    if matches!(exe, "scp" | "rsync") || args.iter().any(|a| a.contains(['$', '\x60'])) {
        return true;
    }
    if sends_stdin(exe)
        && redirects::replaces_stdin(args)
        && redirects::stdin_file(args) != Some("/dev/null")
    {
        return true;
    }
    let web = matches!(
        exe,
        "iwr" | "irm" | "invoke-webrequest" | "invoke-restmethod"
    );
    (web && takes_expression(args))
        || args.iter().enumerate().any(|(at, arg)| {
            let low = arg.to_ascii_lowercase();
            let long = |names: &[&str]| names.iter().any(|name| low.starts_with(name));
            match exe {
                "curl" => curl_sends_file(args, at),
                // `--input-file` requests each line of a file.
                "wget" => {
                    long(&["--post", "--body", "--input-file"])
                        || short_value(arg, "aABDeiIloOPQRtTUwX").is_some_and(|(o, _)| o == 'i')
                }
                "sftp" => short_value(arg, "BbcDFiJloPRSsX").is_some_and(|(o, _)| o == 'b'),
                "socat" => long(&["file:", "open:", "gopen:", "exec:", "system:"]),
                _ if web => {
                    long(&["-b", "-inf", "-fo"]) || (low.starts_with("@{") && low.contains('('))
                }
                _ => false,
            }
        })
}

/// Whether a pattern in a credential folder can match a file whose name starts with `name`.
fn may_match(pattern: &str, name: &str) -> bool {
    let Some(at) = pattern.find(['*', '?', '[', '{']) else {
        return false;
    };
    let literal = &pattern[..at];
    (literal.starts_with(name) || name.starts_with(literal)) && !pattern.ends_with(".pub")
}

/// The SSH folder itself, or a pattern for the files in it.
fn is_ssh_listing(path: &str) -> bool {
    let path = directories::normalize(path);
    let path = path.trim_end_matches('/');
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
    name == ".ssh" || (may_match(name, "id_") && (dir == ".ssh" || dir.ends_with("/.ssh")))
}

fn credential_path(path: &str) -> bool {
    // The part suffixes of `curl -F 'x=@FILE;type=TYPE'`.
    let end = [";type=", ";filename=", ";headers=", ";encoder="]
        .iter()
        .filter_map(|suffix| path.find(suffix))
        .min();
    let path = &path[..end.unwrap_or(path.len())];
    let normal = directories::normalize(path);
    let p = normal.trim_end_matches('/');
    let (dir, name) = p.rsplit_once('/').unwrap_or(("", p));
    is_ssh_listing(p)
        || p.contains(".ssh/id_") && !p.ends_with(".pub")
        || (dir.ends_with(".aws") && may_match(name, "credentials"))
        || [
            ".aws/credentials",
            ".claude/.credentials.json",
            ".codex/auth.json",
        ]
        .iter()
        .any(|suffix| p.ends_with(suffix))
}

/// The credentials that one argument names, read in the directory `local`.
fn credentials(arg: &str, local: Option<&str>) -> Vec<String> {
    let mut names = vec![arg.to_owned()];
    if !arg.contains(char::is_whitespace) {
        // A list of files, or the options of a `socat` address.
        names.extend(arg.split([',', ';']).map(str::to_owned));
    }
    if let Some(dir) = local {
        // A relative name can follow `-T`, `-d @`, `--upload-file=`, or `-Path:`.
        let value = win::ps_param_value(arg).map(|(_, value)| value);
        let attached = arg
            .strip_prefix('-')
            .filter(|flag| !flag.starts_with('-'))
            .and_then(|flag| flag.get(1..));
        names.extend(
            arg.split(['=', '@', ',', ';'])
                .chain(value)
                .chain(attached.map(|text| text.trim_start_matches('@')))
                .filter(|name| !name.is_empty())
                .map(|name| directories::resolve(Some(dir), name)),
        );
    }
    names.retain(|name| credential_path(name));
    names
}

/// Shell startup files, Git hooks, and agent instructions, read in the directory `local`.
/// Expects a lowercase path.
pub(super) fn is_startup_path(path: &str, local: Option<&str>) -> bool {
    let path = win::ps_param_value(path).map_or(path, |(_, value)| value);
    let path = match local {
        Some(_) if !path.is_empty() && !path.starts_with('-') => {
            directories::normalize(&directories::resolve(local, path))
        }
        _ => directories::normalize(path),
    };
    let name = path.rsplit('/').next().unwrap_or("");
    matches!(
        name,
        "agents.md"
            | "claude.md"
            | ".bashrc"
            | ".bash_profile"
            | ".bash_login"
            | ".bash_logout"
            | ".profile"
            | ".zshrc"
            | ".zshenv"
            | ".zprofile"
            | ".zlogin"
            | ".zlogout"
            | "config.fish"
            | "$profile"
            | "authorized_keys"
    ) || name.starts_with("$profile.")
        || path.contains(".git/hooks/")
        || path.ends_with(".git/hooks")
}
pub(super) fn glob_match(pattern: &[u8], text: &[u8]) -> bool {
    let (mut pi, mut ti) = (0, 0);
    let (mut star_p, mut star_t) = (None, 0);
    while ti < text.len() {
        if pi < pattern.len() && (pattern[pi] == b'?' || pattern[pi] == text[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pattern.len() && pattern[pi] == b'*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < pattern.len() && pattern[pi] == b'*' {
        pi += 1;
    }
    pi == pattern.len()
}

pub(super) fn process_name(a: &str) -> bool {
    let low = a.to_ascii_lowercase();
    let targets = [
        "fw-daemon",
        "fw-daemon.exe",
        "fw-hook-shim",
        "fw-hook-shim.exe",
    ];
    if low.contains(['*', '?']) {
        let literal_len = low.bytes().filter(|b| !matches!(b, b'*' | b'?')).count();
        literal_len >= 3
            && targets
                .iter()
                .any(|name| glob_match(low.as_bytes(), name.as_bytes()))
    } else {
        low.len() >= 3 && targets.iter().any(|name| name.starts_with(&low))
    }
}

/// `pkill` matches its operand as a pattern anywhere in the process name.
pub(super) fn process_pattern(a: &str) -> bool {
    if process_name(a) {
        return true;
    }
    let low = a.to_ascii_lowercase();
    if a.starts_with('-') || low.len() < 2 {
        return false;
    }
    let names = ["fw-daemon", "fw-hook-shim"];
    names.iter().any(|name| name.contains(&low))
        || regex::RegexBuilder::new(&low)
            .size_limit(1 << 16)
            .build()
            .is_ok_and(|pattern| names.iter().any(|name| pattern.is_match(name)))
}

const PS_BINARY_OPS: &[&str] = &[
    "eq",
    "ne",
    "gt",
    "ge",
    "lt",
    "le",
    "like",
    "notlike",
    "match",
    "notmatch",
    "replace",
    "contains",
    "notcontains",
    "in",
    "notin",
    "and",
    "or",
    "xor",
    "band",
    "bor",
    "bxor",
    "shl",
    "shr",
    "split",
    "join",
    "is",
    "isnot",
    "as",
    "f",
];

fn is_ps_binary_op(arg: &str) -> bool {
    let Some(rest) = arg.strip_prefix('-') else {
        return false;
    };
    let low = rest.to_ascii_lowercase();
    PS_BINARY_OPS.contains(&low.as_str())
        || low
            .strip_prefix(['c', 'i'])
            .is_some_and(|op| PS_BINARY_OPS.contains(&op))
}

/// Whether an argument names a credential. The key that SSH itself signs in with is not sent.
fn has_credential_arg(exe: &str, args: &[String], local: Option<&str>) -> bool {
    let is_ssh = matches!(exe, "ssh" | "scp" | "sftp");
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if is_ssh {
            if matches!(arg.as_str(), "-i" | "-o") {
                let value = it.next().map_or("", String::as_str);
                if arg == "-i" || value.starts_with("identityfile") {
                    continue;
                }
                if !credentials(value, local).is_empty() {
                    return true;
                }
                continue;
            }
            if (arg.starts_with("-i") && arg.len() > 2) || arg.starts_with("-oidentityfile") {
                continue;
            }
        }
        if exe == "rsync" {
            // `-e 'ssh -i KEY'` is an SSH command line.
            let shell = match arg.as_str() {
                "-e" | "--rsh" => it.next().map(String::as_str),
                _ => arg.strip_prefix("--rsh="),
            };
            if let Some(shell) = shell {
                let words: Vec<String> = shell.split_whitespace().map(str::to_owned).collect();
                if has_credential_arg("ssh", &words, local) {
                    return true;
                }
                continue;
            }
        }
        if !credentials(arg, local).is_empty() {
            return true;
        }
    }
    false
}

fn rm_has_unknown_var_target(args: &[String]) -> bool {
    let mut has_rec = false;
    let mut end_opts = false;
    let mut operands = Vec::new();
    for a in args {
        if !end_opts && a == "--" {
            end_opts = true;
            continue;
        }
        if !end_opts && a.starts_with('-') && a.len() > 1 {
            let low = a.to_ascii_lowercase();
            let posix_rec = !low.starts_with("--")
                && low[1..].contains('r')
                && low[1..]
                    .bytes()
                    .all(|b| matches!(b, b'r' | b'f' | b'i' | b'd' | b'v' | b'p' | b'w' | b'x'));
            if (low.starts_with("--r") && "--recursive".starts_with(&low))
                || posix_rec
                || win::is_ps_recurse_flag(&low)
            {
                has_rec = true;
            }
        } else {
            operands.push(a.as_str());
        }
    }
    has_rec
        && operands.iter().any(|op| {
            let low = op
                .trim_matches(['\'', '"'])
                .replace('\\', "/")
                .to_ascii_lowercase();
            let has_home_child = (low.starts_with("$home/")
                || low.starts_with("${home}/")
                || low.starts_with("$userprofile/")
                || low.starts_with("${userprofile}/"))
                && !low.contains("..");
            let tail = super::normalized_tail(&low, false);
            let first = tail.split('/').next().unwrap_or("");
            // `/$X`, `/./$X`, `//$X`, `/tmp/../$X` can collapse to `/` when `X` is empty.
            let root_child = low.starts_with('/') && first.contains('$');
            root_child || (low.starts_with('$') && !has_home_child)
        })
}

fn ps_remove_has_unknown_var_target(args: &[String], preview: bool) -> bool {
    if preview || !args.iter().any(|a| win::is_ps_recurse_flag(a)) {
        return false;
    }
    win::ps_target_operands(args).iter().any(|op| {
        let low = op
            .trim_matches(['\'', '"'])
            .replace('\\', "/")
            .to_ascii_lowercase();
        if low.is_empty() {
            return false;
        }
        let has_home_child = (low.starts_with("$home/")
            || low.starts_with("${home}/")
            || low.starts_with("$env:userprofile/")
            || low.starts_with("$userprofile/"))
            && !low.contains("..");
        (low.contains('$') || (low.starts_with('%') && low[1..].contains('%'))) && !has_home_child
    })
}

pub(super) fn is_glob_program(program: &str, ps: bool) -> bool {
    if program.contains(['*', '?']) {
        return true;
    }
    program.contains('[')
        && !matches!(program, "[" | "[[")
        && !program.contains("]::")
        && !(ps && program.starts_with('[') && program.contains(']'))
}

/// Windows recursive deletes outside the workspace. Protected roots are denied elsewhere.
fn deletes_unreviewed_tree(exe: &str, args: &[String], preview: bool) -> bool {
    if !win::is_cmd_delete(exe) || win::relative_targets(args) {
        return false;
    }
    let slash = |flag: &str| {
        args.iter()
            .any(|a| a.starts_with('/') && a.split('/').any(|f| f == flag))
    };
    (slash("s") && (slash("q") || slash("f")))
        || (!preview
            && args.iter().any(|a| win::is_ps_recurse_flag(a))
            && args.iter().any(|a| win::is_ps_force_flag(a)))
}

/// Whether an argument of `rm` makes it recursive.
fn is_recursive_rm_flag(arg: &str) -> bool {
    let low = arg.to_ascii_lowercase();
    (low.starts_with("--r") && "--recursive".starts_with(&low))
        || (low.starts_with('-') && !low.starts_with("--") && low[1..].contains('r'))
        || win::is_ps_recurse_flag(&low)
}

/// Whether the script that `sh -c` or a similar command in `words` runs has a recursive `rm` of
/// something that `placeholder` stands for.
fn script_removes(words: &[String], placeholder: &str, depth: usize) -> bool {
    let Some((program, args)) = super::wrappers::peel_wrappers(words) else {
        return false;
    };
    let exe = normalize_exe(program);
    if exe == "rm" {
        return depth > 0
            && args.iter().any(|a| is_recursive_rm_flag(a))
            && args.iter().any(|a| a.contains(placeholder));
    }
    let carries = matches!(exe.as_str(), "env" | "eval") || super::fetch_exec::is_shell_sink(&exe);
    if !carries || depth > 3 {
        return false;
    }
    super::wrappers::shell_command(&exe, args)
        .and_then(|script| super::shell::split_lenient(&script, false))
        .is_ok_and(|commands| {
            commands
                .iter()
                .any(|words| script_removes(words, placeholder, depth + 1))
        })
}

/// Whether `xargs` or `parallel` passes its standard input to a recursive `rm`.
fn feeds_recursive_rm(exe: &str, args: &[String]) -> bool {
    if !matches!(exe, "xargs" | "parallel") || args.iter().any(|a| a.starts_with(":::")) {
        return false;
    }
    let tail = super::wrappers::wrapper_tail(exe, args);
    let words: Vec<String> = match tail {
        // `parallel` also takes its whole template as one word.
        [template] if exe == "parallel" => template.split_whitespace().map(str::to_owned).collect(),
        _ => tail.to_vec(),
    };
    let Some((program, rest)) = words.split_first() else {
        return false;
    };
    if normalize_exe(program) == "rm" {
        return rest
            .iter()
            .take_while(|a| *a != "--")
            .any(|a| is_recursive_rm_flag(a));
    }
    let placeholder = super::parallel::replace_str(exe, args);
    let placeholder = placeholder.or((exe == "parallel").then_some("{"));
    placeholder.is_some_and(|p| !p.is_empty() && script_removes(&words, p, 0))
}

impl Policy {
    #[allow(
        clippy::too_many_arguments,
        reason = "each argument is a separate fact about the one command being checked"
    )]
    pub(super) fn inspect(
        &mut self,
        program: &str,
        exe: &str,
        all_args: &[String],
        raw_args: &[String],
        local: Option<&str>,
        ps: bool,
        whatif_ok: bool,
    ) -> Option<Finding> {
        let split;
        let mut args = redirects::plain(all_args);
        if win::is_cmd_delete(exe) {
            split = win::split_cmd_switches(args);
            args = &split;
        }
        let preview = whatif_ok && args.iter().any(|a| a.eq_ignore_ascii_case("-whatif"));
        let has = |word: &str| args.iter().any(|a| a == word);
        self.fed |= matches!(exe, "xargs" | "parallel");
        let network = is_network(exe, raw_args);
        if !matches!(exe, "echo" | "printf" | "write-output")
            && has_credential_arg(exe, all_args, local)
        {
            if network {
                return Some(Finding::SensitiveTransfer);
            }
            let metadata = reads_metadata_only(exe);
            self.named = true;
            self.content |= !metadata;
            // Listing or fixing the mode of `~/.ssh` itself reveals no key.
            self.credential |= !metadata
                || all_args
                    .iter()
                    .flat_map(|a| credentials(a, local))
                    .any(|name| !is_ssh_listing(&name));
        }
        self.sends |=
            network && (self.fed || (self.piped && sends_stdin(exe)) || sends_data(exe, raw_args));
        // `ls KEY | xargs cat` reads what another command only named.
        if (self.content || (self.named && self.fed)) && self.sends {
            return Some(Finding::SensitiveTransfer);
        }
        if self.credential {
            return Some(Finding::SensitiveRead);
        }
        if (exe == "schtasks" && has("/create"))
            || (exe == "reg"
                && has("add")
                && args
                    .iter()
                    .any(|a| a.ends_with("\\run") || a.ends_with("\\runonce")))
            || self_repo::writes_to(exe, args, redirects::plain(raw_args), &|path| {
                is_startup_path(path, local)
            })
        {
            return Some(Finding::Startup);
        }
        if matches!(exe, "pwsh" | "powershell") && win::ps_invocation(args).is_err()
            || (matches!(exe, "remove-item" | "ri")
                || (ps && matches!(exe, "rm" | "del" | "rd" | "rmdir" | "erase")))
                && (args.iter().any(|a| a.starts_with('@'))
                    || ps_remove_has_unknown_var_target(args, preview))
            || deletes_unreviewed_tree(exe, args, preview)
            || is_glob_program(program, ps)
            || (exe.contains('$')
                && !exe.contains('=')
                && (!ps || !args.first().is_some_and(|a| is_ps_binary_op(a))))
            || (exe == "rm" && !(ps && preview) && rm_has_unknown_var_target(args))
            || feeds_recursive_rm(exe, redirects::plain(raw_args))
        {
            return Some(Finding::Windows);
        }
        None
    }
}
