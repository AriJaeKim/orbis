//! Read-only classification of sensitive paths and command chains.
#![forbid(unsafe_code)]
use super::{
    fetch_exec, hardline,
    shell::{self, Finding},
    windows_hardline::{self as win, normalize_exe},
};

#[derive(Default)]
pub(super) struct Policy {
    credential: bool,
    network: bool,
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
fn startup(path: &str) -> bool {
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
pub(super) fn process_name(a: &str) -> bool {
    let pattern = a.trim_matches(['*', '?']);
    pattern.len() >= 3
        && ["fw-daemon.exe", "fw-hook-shim.exe"]
            .iter()
            .any(|name| name.starts_with(pattern))
}

impl Policy {
    pub(super) fn inspect(&mut self, exe: &str, args: &[String], ps: bool) -> Option<Finding> {
        let has = |word: &str| args.iter().any(|a| a == word);
        self.network |= matches!(
            exe,
            "curl"
                | "wget"
                | "ssh"
                | "scp"
                | "nc"
                | "iwr"
                | "irm"
                | "invoke-webrequest"
                | "invoke-restmethod"
        );
        self.credential |= args.iter().any(|a| credential_path(a))
            && !matches!(exe, "echo" | "printf" | "write-output");
        if self.credential && self.network {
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
            || args.windows(2).any(|w| w[0] == ">" && startup(&w[1]))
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
            ) && args.iter().any(|a| startup(a)))
        {
            return Some(Finding::Startup);
        }
        if matches!(exe, "pwsh" | "powershell") && win::ps_invocation(args).is_err()
            || matches!(exe, "remove-item" | "ri") && args.iter().any(|a| a.starts_with('@'))
            || (exe.contains('$')
                && !exe.contains('=')
                && (!ps || !args.first().is_some_and(|a| a.starts_with('-'))))
            || (exe == "xargs"
                && has("rm")
                && args
                    .last()
                    .is_some_and(|v| v.starts_with('-') && v.contains('r')))
        {
            return Some(Finding::Windows);
        }
        None
    }
}

// Only re-inspect literal producer arguments when a command consumes stdin.
// Do not decode unknown pipelines or execute input to resolve them.
pub(super) fn stdin_commands(text: &str) -> (Vec<String>, Option<Finding>) {
    let mut bodies = Vec::new();
    let mut review = None;
    if !text.contains('|') && !text.contains("<(") {
        return (bodies, None);
    }
    let mut literal = None::<String>;
    let mut recursive = false;
    let mut shadow = false;
    let mut daemon = false;
    let mut decoder = false;
    for stage in fetch_exec::split_pipe_stages(text) {
        if matches!(stage, ";" | "||") {
            literal = None;
            recursive = false;
            shadow = false;
            daemon = false;
            decoder = false;
            continue;
        }
        let Ok(commands) = shell::split_lenient(stage, false) else {
            continue;
        };
        let mut process_sink = false;
        for words in commands {
            let Some((p, args)) = hardline::peel_wrappers(&words) else {
                continue;
            };
            let exe = normalize_exe(p);
            if matches!(
                exe.as_str(),
                "sh" | "bash" | "zsh" | "cmd" | "pwsh" | "powershell" | "fish" | "ash"
            ) {
                process_sink = stage.contains("<(");
                if decoder {
                    review = Some(Finding::Escape);
                } else if let Some(body) = literal.take() {
                    bodies.push(body);
                }
            }
            if matches!(exe.as_str(), "echo" | "printf") {
                let data = if exe == "printf" && args.first().is_some_and(|s| s.starts_with('%')) {
                    &args[1..]
                } else {
                    args
                };
                if process_sink {
                    bodies.push(data.join(" "));
                } else {
                    literal = Some(data.join(" "));
                }
            }
            recursive |= matches!(exe.as_str(), "get-childitem" | "gci")
                && args.iter().any(|a| win::is_ps_recurse_flag(a));
            shadow |= exe == "get-ciminstance"
                && args
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case("win32_shadowcopy"));
            daemon |=
                exe == "get-process" && args.iter().any(|a| process_name(&a.to_ascii_lowercase()));
            decoder |= matches!(exe.as_str(), "base64" | "openssl");
            if daemon && exe == "stop-process" {
                return (bodies, Some(Finding::SelfRepo));
            }
            if ((recursive
                && matches!(exe.as_str(), "remove-item" | "ri")
                && args.iter().any(|a| win::is_ps_force_flag(a)))
                || (shadow && exe == "remove-ciminstance"))
                && !args.iter().any(|a| a.eq_ignore_ascii_case("-whatif"))
            {
                return (
                    bodies,
                    Some(Finding::Hardline(
                        hardline::HardlineKind::WindowsDestructive,
                    )),
                );
            }
        }
    }
    (bodies, review)
}
