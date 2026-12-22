//! Read-only classification of sensitive paths and command chains.
#![forbid(unsafe_code)]
use super::{
    redirects,
    shell::Finding,
    windows_hardline::{self as win, normalize_exe},
};

#[derive(Default)]
pub(super) struct Policy {
    /// A command named a credential.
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
    "nc",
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

fn is_ssh_folder(path: &str) -> bool {
    path.replace('\\', "/")
        .trim_end_matches('/')
        .ends_with("/.ssh")
}

/// Whether a network command sends more than its own literal arguments: an upload option, a
/// file copy, or an expansion. Takes the arguments in their original case.
fn sends_data(exe: &str, args: &[String]) -> bool {
    if exe == "scp" || args.iter().any(|a| a.contains(['$', '\x60'])) {
        return true;
    }
    args.iter().any(|arg| {
        let low = arg.to_ascii_lowercase();
        let long = |names: &[&str]| names.iter().any(|name| low.starts_with(name));
        match exe {
            "curl" => {
                long(&["--data", "--form", "--upload-file", "--json", "--config"])
                    || super::command_context::short_value(arg, "AbcCdDeEFhHKmoPQrtTuUwxXyYz")
                        .is_some_and(|(option, _)| matches!(option, 'd' | 'F' | 'T' | 'K'))
            }
            "wget" => long(&["--post", "--body"]),
            "iwr" | "irm" | "invoke-webrequest" | "invoke-restmethod" => {
                long(&["-b", "-inf", "-fo"])
            }
            _ => false,
        }
    })
}

fn credential_path(path: &str) -> bool {
    let path = path.replace('\\', "/");
    let p = path.trim_end_matches('/');
    p.ends_with("/.ssh")
        || p.contains(".ssh/id_") && !p.ends_with(".pub")
        || [
            ".aws/credentials",
            ".claude/.credentials.json",
            ".codex/auth.json",
        ]
        .iter()
        .any(|suffix| p.ends_with(suffix))
}
/// Shell startup files, Git hooks, and agent instructions. Expects a lowercase path.
pub(super) fn is_startup_path(path: &str) -> bool {
    let path = path.replace('\\', "/");
    let name = path.rsplit('/').next().unwrap_or("");
    matches!(
        name,
        "agents.md"
            | "claude.md"
            | ".bashrc"
            | ".bash_profile"
            | ".profile"
            | ".zshrc"
            | "$profile"
            | "authorized_keys"
    ) || path.contains(".git/hooks/")
}
fn glob_match(pattern: &[u8], text: &[u8]) -> bool {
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

fn has_credential_arg(exe: &str, args: &[String]) -> bool {
    let is_ssh = matches!(exe, "ssh" | "scp");
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if is_ssh {
            if a == "-i" {
                i += 2;
                continue;
            }
            if a.starts_with("-i") && a.len() > 2 {
                i += 1;
                continue;
            }
        }
        if credential_path(a) {
            return true;
        }
        i += 1;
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
    normalize_exe(program) == "rm"
        && rest.iter().take_while(|a| *a != "--").any(|arg| {
            let low = arg.to_ascii_lowercase();
            (low.starts_with("--r") && "--recursive".starts_with(&low))
                || (low.starts_with('-') && !low.starts_with("--") && low[1..].contains('r'))
                || win::is_ps_recurse_flag(&low)
        })
}

impl Policy {
    pub(super) fn inspect(
        &mut self,
        program: &str,
        exe: &str,
        all_args: &[String],
        raw_args: &[String],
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
        let network = NETWORK.contains(&exe);
        if !matches!(exe, "echo" | "printf" | "write-output") && has_credential_arg(exe, all_args) {
            if network {
                return Some(Finding::SensitiveTransfer);
            }
            let metadata = reads_metadata_only(exe);
            self.content |= !metadata;
            // Listing or fixing the mode of `~/.ssh` itself reveals no key.
            self.credential |= !metadata
                || all_args
                    .iter()
                    .any(|a| credential_path(a) && !is_ssh_folder(a));
        }
        self.sends |= network
            && (self.fed
                || (self.piped && matches!(exe, "ssh" | "nc"))
                || sends_data(exe, raw_args));
        if self.content && self.sends {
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
            || (matches!(
                exe,
                "cp" | "mv"
                    | "copy"
                    | "copy-item"
                    | "install"
                    | "add-content"
                    | "set-content"
                    | "out-file"
                    | "tee"
                    | "touch"
                    | "rm"
            ) && args.iter().any(|a| is_startup_path(a)))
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
            || feeds_recursive_rm(exe, args)
        {
            return Some(Finding::Windows);
        }
        None
    }
}
