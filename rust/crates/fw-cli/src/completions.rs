use crate::{invalid_args, ok_out, CliOutput, BINARY_NAME, PKG_VERSION, PRODUCT_NAME};

const COMMANDS: &[(&str, &str)] = &[
    ("watch", "Live terminal/NDJSON view of status and pace"),
    ("status", "Inspect watcher snapshot and optional --check-health status"),
    ("pace", "Evaluate provider pacing from saved balance input"),
    ("providers", "Inspect and validate the BYO-subscription/BYOK/local provider registry"),
    ("license", "Verify offline signed license status"),
    ("diagnostics", "Inspect or export a read-only, redacted diagnostics bundle"),
    #[cfg(feature = "host-auth")]
    ("auth", "Manage local browser login and recovery codes"),
    ("demo", "Zero-key synthetic Demo mode preview (no disk writes)"),
    ("doctor", "Plain-English preflight check (`orbis doctor`); --dry-run / --plan preview setup"),
    ("token-efficiency", "Inspect, apply or restore provider token settings"),
    ("hooks", "Install or preview client hook registrations"),
    ("update", "Inspect update state or verify an update"),
    ("harness", "Check native harness status or submit a prompt"),
    ("colab", "Manage Colab OAuth, inspect status and verify teardown"),
    ("backlog", "Claim, renew, release or complete a shared task lease"),
    ("onboard", "Set up this computer for linked read-only work"),
    ("ops", "Query or trigger daemon operational routes (cutover, dispatch, t3, local-llm, thread-output)"),
    ("compact-output", "Wrap a command or filter output with deterministic compaction"),
    ("version", "Print Fleet Watch version and runtime metadata"),
    ("config", "Export portable preferences or preview and apply an import"),
    ("completions", "Generate bash, zsh, fish or powershell completions"),
];

const FLAGS: &[&str] = &["--json", "--help", "--version"];
const USAGE: &str = "Usage: fleet-watch completions <bash|zsh|fish|powershell>";

pub(crate) fn known(name: &str) -> bool {
    COMMANDS.iter().any(|(cmd, _)| *cmd == name)
}

pub(crate) fn help() -> String {
    let list = COMMANDS
        .iter()
        .map(|(cmd, about)| format!("{cmd:12} {about}\n"))
        .collect::<String>();
    format!("{PRODUCT_NAME} ({BINARY_NAME}) {PKG_VERSION} - standalone headless CLI\n\n\
Usage: {BINARY_NAME} [--json] <command> [options]\n\nCommands:\n{list}\n\
Exit codes:\n  0  OK\n  2  Invalid arguments or input\n  3  Daemon unavailable or transport failure\n  4  Permission or policy refusal\n  5  Runtime or server failure\n")
}

pub(crate) fn run(args: &[String]) -> CliOutput {
    let [shell] = args else {
        return invalid_args(USAGE, false);
    };
    let words: Vec<_> = COMMANDS
        .iter()
        .map(|&(name, _)| name)
        .chain(FLAGS.iter().copied())
        .collect();
    let list = words.join(" ");
    ok_out(match shell.as_str() {
        "-h" | "--help" => USAGE.into(),
        "bash" => format!("complete -W '{list}' {BINARY_NAME}\n"),
        "zsh" => format!("_fleet_watch() {{\n  local -a words_fw\n  words_fw=({list})\n  compadd -- $words_fw\n}}\ncompdef _fleet_watch {BINARY_NAME}\n"),
        "fish" => format!("complete -c {BINARY_NAME} -f -a '{list}'\n"),
        "powershell" => format!(r#"Register-ArgumentCompleter -Native -CommandName {BINARY_NAME} -ScriptBlock {{
    param($wordToComplete, $commandAst, $cursorPosition)
    '{list}'.Split(' ') | Where-Object {{ $_.StartsWith($wordToComplete, [StringComparison]::OrdinalIgnoreCase) }}
}}
"#),
        _ => return invalid_args(USAGE, false),
    })
}
