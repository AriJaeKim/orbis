//! Native PreToolUse command, path, and protected branch guards.

use crate::core_compat::json::{
    parse_strict, to_python_json_string_literal, JsonLimits, NonFinitePolicy,
};
use crate::event::ToolName;
use crate::{prompt_cache_guard, registry, surgical_read_guard, write_security_scan};
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read};
use std::path::PathBuf;

pub const COMMANDS: &str = "guard_commands";
pub const PATHS: &str = "guard_paths";
pub const BRANCHES: &str = "guard_protected_branches";
const MAX_NAME_CHARS: usize = 100;
const MAX_PATH_BYTES: usize = 4096;
const MAX_CONFIG_BYTES: usize = 64 * 1024;
const MAX_INPUT: usize = 1024 * 1024;
const INVALID: &str = "The guard configuration is missing or invalid; confirm to proceed.";
const ERROR: &str = "A configured guard could not evaluate this tool call; confirm to proceed.";
pub const ALLOW: &str = "{}\n";

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Invalid,
    ParserBudgetExceeded,
}
use Failure::Invalid;
mod ansi_c;
mod brace_expand;
mod command_context;
mod command_policy;
#[cfg(test)]
mod command_regressions;
#[cfg(test)]
mod command_regressions_r10;
#[cfg(test)]
mod command_regressions_r11;
#[cfg(test)]
mod command_regressions_r12;
#[cfg(test)]
mod command_regressions_r13;
#[cfg(test)]
mod command_regressions_r14;
#[cfg(test)]
mod command_regressions_r2;
#[cfg(test)]
mod command_regressions_r3;
#[cfg(test)]
mod command_regressions_r4;
#[cfg(test)]
mod command_regressions_r5;
#[cfg(test)]
mod command_regressions_r6;
#[cfg(test)]
mod command_regressions_r7;
#[cfg(test)]
mod command_regressions_r8;
#[cfg(test)]
mod command_regressions_r9;
mod commands;
mod deobfuscate;
mod desktop;
mod directories;
mod fetch_download;
mod fetch_exec;
mod fetch_subst;
mod file_removal;
mod finding;
mod git_branches;
mod git_commands;
mod hardline;
mod heredoc;
mod heredoc_commit;
mod heredoc_shadow;
mod lex_words;
pub use desktop::valid_matcher;
mod parallel;
mod pipelines;
mod printf;
mod protected_branches;
mod ps_parens;
mod ps_text;
mod redirects;
mod self_repo;
mod shell;
mod start_process;
mod subst_state;
mod tmux;
mod unicode;
mod whatif;
mod windows_hardline;
mod wrapper_options;
mod wrappers;
pub type Checked<T> = Result<T, Failure>;

/// Built-in deobfuscated command-guard verdict for daemon guard preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuiltinPreviewVerdict {
    pub decision: &'static str,
    pub rule_id: &'static str,
}

/// Evaluate a shell command with the shared deobfuscated hardline / Windows / Unicode /
/// budgeted-lexer engine used by `guard_commands`.
pub fn preview_builtin_command(command: &str) -> Option<BuiltinPreviewVerdict> {
    preview_builtin_command_with_shell(command, false)
}

/// Tool names under which a preview evaluates only its own rules, without the built-in shell
/// findings. The second one reads the command in the PowerShell dialect.
pub const PREVIEW_TOOL: &str = "Preview";
pub const PREVIEW_POWERSHELL_TOOL: &str = "PreviewPowerShell";

/// Evaluate a shell command with an explicit PowerShell dialect flag so daemon previews
/// match live `Bash` and `PowerShell` hook verdicts.
pub fn preview_builtin_command_with_shell(
    command: &str,
    powershell: bool,
) -> Option<BuiltinPreviewVerdict> {
    let Some(finding) = unwinding(|| shell::inspect(command, None, powershell)) else {
        return Some(BuiltinPreviewVerdict {
            decision: "require_approval",
            rule_id: "guard_error",
        });
    };
    finding.map(|finding| BuiltinPreviewVerdict {
        decision: if finding.is_deny() {
            "block"
        } else {
            "require_approval"
        },
        rule_id: finding.code(),
    })
}

pub struct GuardCli {
    pub config: PathBuf,
    pub module: String,
}

pub fn parse(data: &[u8]) -> Checked<Value> {
    let limits = JsonLimits {
        max_bytes: usize::MAX,
        max_depth: 128,
        allow_bom: true,
        reject_duplicate_keys: true,
        non_finite: NonFinitePolicy::Reject,
        max_int_digits: None,
        reject_out_of_range_ints: true,
    };
    parse_strict(data, limits).map_err(|_| Invalid)
}

pub fn bounded(reader: impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    reader.take((limit + 1) as u64).read_to_end(&mut buf)?;
    Ok(buf)
}

fn require(condition: bool) -> Checked<()> {
    if condition {
        Ok(())
    } else {
        Err(Invalid)
    }
}

fn object(value: &Value) -> Checked<&Map<String, Value>> {
    value.as_object().ok_or(Invalid)
}

fn merge(defaults: &Value, options: &Value) -> Checked<Value> {
    let mut result = defaults.clone();
    for (key, value) in object(options)? {
        require(defaults.get(key).is_some())?;
        result[key] = value.clone();
    }
    Ok(result)
}

fn names(value: &Value, branches: bool) -> Checked<()> {
    let values = value.as_array().ok_or(Invalid)?;
    require(values.len() <= 32 && (branches || !values.is_empty()))?;
    let mut seen = HashSet::new();
    for value in values {
        let name = value.as_str().ok_or(Invalid)?;
        let mcp = crate::event::mcp_tool_id(name).is_some();
        let mut chars = name.bytes();
        let first = chars.next().ok_or(Invalid)?;
        require(
            name.len() <= MAX_NAME_CHARS
                && seen.insert(name)
                && (first.is_ascii_alphabetic() || branches && first.is_ascii_digit())
                && chars.all(|c| {
                    c.is_ascii_alphanumeric()
                        || c == b'_'
                        || mcp && b".-".contains(&c)
                        || branches && b"./-".contains(&c)
                }),
        )?;
    }
    Ok(())
}

fn printable(s: &str, max: usize) -> bool {
    s.chars().count() <= max && !s.bytes().any(|b| b < 32 || b == 127)
}

fn action(opts: &Value) -> Checked<()> {
    require(
        matches!(opts["action"].as_str(), Some("deny" | "ask"))
            && opts["message"].as_str().is_some_and(|s| printable(s, 300)),
    )
}

fn guard(name: &str, opts: &mut Value) -> Checked<()> {
    let enabled = opts["enabled"].as_bool().ok_or(Invalid)?;
    require(matches!(opts["on_error"].as_str(), Some("ask" | "allow")))?;
    if name == prompt_cache_guard::MODULE_NAME {
        return require(!opts["strict"].as_bool().ok_or(Invalid)? || opts["on_error"] == "ask");
    }
    if name == surgical_read_guard::MODULE_NAME {
        return Ok(());
    }
    if name == write_security_scan::MODULE_NAME {
        return require(matches!(
            opts["action"].as_str(),
            Some("warn" | "ask" | "deny")
        ));
    }
    if name == BRANCHES {
        names(&opts["tools"], false)?;
        names(&opts["branches"], true)?;
        require(!enabled || opts["branches"].as_array().is_some_and(|a| !a.is_empty()))?;
        require(matches!(
            opts["unqualified_push"].as_str(),
            Some("allow" | "deny" | "ask")
        ))?;
        return action(opts);
    }
    if name == COMMANDS {
        require(matches!(
            opts["coach_decision"].as_str(),
            Some("ask" | "deny")
        ))?;
    }
    let rules = opts["rules"].as_array_mut().ok_or(Invalid)?;
    require(rules.len() <= 32 && (!enabled || name == COMMANDS || !rules.is_empty()))?;
    let defaults = if name == COMMANDS {
        serde_json::json!({"id":null, "pattern":null, "tools":["Bash","PowerShell"], "message":"", "action":"deny"})
    } else {
        serde_json::json!({"id":null, "prefixes":null, "tools":["Write","Edit","Read"],
                           "message":"", "action":"deny", "ignore_case":false})
    };
    let mut ids = HashSet::new();
    for rule in rules {
        *rule = merge(&defaults, rule)?;
        let id = rule["id"].as_str().ok_or(Invalid)?;
        require(
            id.len() <= 48
                && id.starts_with(|c: char| c.is_ascii_alphanumeric())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                && ids.insert(id.to_owned()),
        )?;
        names(&rule["tools"], false)?;
        action(rule)?;
        if name == COMMANDS {
            continue;
        }
        require(rule["ignore_case"].is_boolean())?;
        let prefixes = rule["prefixes"].as_array().ok_or(Invalid)?;
        require((1..=32).contains(&prefixes.len()))?;
        for prefix in prefixes {
            let p = prefix.as_str().ok_or(Invalid)?;
            require(printable(p, 4096))?;
            require(absolute(p, windows_prefix(p)).is_some())?;
        }
    }
    Ok(())
}

pub struct Config {
    pub enabled: bool,
    pub opts: Value,
    patterns: Vec<regex::Regex>,
    pub input_limit: usize,
    pub(crate) waivers: write_security_scan::Waivers,
}

pub fn config(doc: &Value, module: &str) -> Checked<Config> {
    config_with_switch(doc, module, None)
}

fn config_with_switch(doc: &Value, module: &str, switch: Option<bool>) -> Checked<Config> {
    let doc = object(doc)?;
    require(
        doc.get("schema_version")
            .is_none_or(|v| v.as_u64() == Some(1)),
    )?;
    let enabled = doc
        .get("enabled")
        .map_or(Ok(false), |v| v.as_bool().ok_or(Invalid))?;
    let limits = doc.get("limits").map(object).transpose()?;
    let limit = limits
        .and_then(|o| o.get("input_bytes"))
        .map_or(Ok(MAX_INPUT as u64), |v| v.as_u64().ok_or(Invalid))?;
    require((1..=MAX_INPUT as u64).contains(&limit))?;
    let mut opts = match module {
        prompt_cache_guard::MODULE_NAME => {
            serde_json::json!({"enabled":false,"strict":false,"on_error":"ask"})
        }
        surgical_read_guard::MODULE_NAME => serde_json::json!({"enabled":false,"on_error":"allow"}),
        write_security_scan::MODULE_NAME => {
            serde_json::json!({"enabled":false,"action":"warn","on_error":"allow"})
        }
        PATHS => serde_json::json!({"enabled":false,"rules":[],"on_error":"ask"}),
        COMMANDS => {
            serde_json::json!({"enabled":false,"rules":[],"on_error":"ask","coach_decision":"deny"})
        }
        BRANCHES => {
            serde_json::json!({"enabled":false,"on_error":"ask","branches":[],"tools":["Bash","PowerShell"],
                            "action":"deny","message":"","unqualified_push":"ask"})
        }
        _ => return Err(Invalid),
    };
    let modules = doc.get("modules").map(object).transpose()?;
    if let Some(settings) = modules.and_then(|m| m.get(module)) {
        opts = merge(&opts, settings)?;
    }
    if let Some(enabled) = switch {
        opts["enabled"] = enabled.into();
    }
    guard(module, &mut opts)?;
    let patterns = if module == COMMANDS {
        commands::compile(&opts)?
    } else {
        Vec::new()
    };
    Ok(Config {
        enabled: enabled && opts["enabled"] == true,
        opts,
        input_limit: limit as usize,
        patterns,
        waivers: Default::default(),
    })
}

fn drive_absolute(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\')
}

pub(crate) fn windows_prefix(path: &str) -> bool {
    !path.starts_with('/') || path.starts_with("//")
}

// Normalize as text, without consulting the host filesystem or crossing a volume root.
pub(crate) fn normalized_tail(path: &str, windows: bool) -> String {
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    if windows {
        parts = parts
            .into_iter()
            .map(|s| s.trim_end_matches(['.', ' ']))
            .filter(|s| !s.is_empty())
            .collect();
    }
    parts.join("/")
}

fn windows_root(path: &str) -> Option<(String, &str)> {
    let mut p = path;
    if let Some(tail) = p.strip_prefix("//?/").or_else(|| p.strip_prefix("//./")) {
        p = tail;
        if p.get(..4)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("UNC/"))
        {
            return share_root(&p[4..]);
        }
    }
    if let Some(share) = p.strip_prefix("//") {
        return share_root(share);
    }
    if drive_absolute(p) {
        return Some((p[..2].to_owned(), &p[3..]));
    }
    let b = p.as_bytes();
    if b.first() == Some(&b'/')
        && b.get(1).is_some_and(u8::is_ascii_alphabetic)
        && matches!(b.get(2), None | Some(b'/'))
    {
        return Some((format!("{}:", b[1] as char), p.get(3..).unwrap_or("")));
    }
    None
}

fn share_root(path: &str) -> Option<(String, &str)> {
    let (host, rest) = path.split_once('/')?;
    let (share, tail) = rest.split_once('/').unwrap_or((rest, ""));
    if host.is_empty() || share.is_empty() || matches!(share, "." | "..") {
        return None;
    }
    Some((format!("//{host}/{share}"), tail))
}

fn absolute(path: &str, windows: bool) -> Option<String> {
    if !windows {
        return path
            .starts_with('/')
            .then(|| format!("/{}", normalized_tail(path, false)));
    }
    let p = path.replace('\\', "/");
    let (root, tail) = windows_root(&p)?;
    Some(caseless::default_case_fold_str(&format!(
        "{root}/{}",
        normalized_tail(tail, true)
    )))
}

pub fn candidate(path: &str, cwd: Option<&str>, windows: bool) -> Checked<Option<String>> {
    if windows && path.as_bytes().get(1) == Some(&b':') && !drive_absolute(path) {
        return Err(Invalid);
    }
    if let Some(p) = absolute(path, windows) {
        return Ok(Some(p));
    }
    if windows && path.starts_with(r"\\") {
        return Err(Invalid);
    }
    if absolute(path, !windows).is_some() {
        return Ok(None);
    }
    let cwd = cwd
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .ok_or(Invalid)?;
    let Some(base) = absolute(cwd, windows) else {
        return if absolute(cwd, !windows).is_some() {
            Ok(None)
        } else {
            Err(Invalid)
        };
    };
    let joined = if windows && path.starts_with('\\') {
        let (root, _) = windows_root(&base).ok_or(Invalid)?;
        format!("{root}{path}")
    } else {
        format!("{}/{path}", base.trim_end_matches('/'))
    };
    absolute(&joined, windows).map(Some).ok_or(Invalid)
}

fn guarded(opts: &Value, tool: ToolName<'_>) -> bool {
    opts["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .any(|name| tool.matches(name) || name == crate::event::tool_alias(tool.name))
}

fn guarded_command(opts: &Value, tool: ToolName<'_>) -> bool {
    guarded(opts, tool)
        || tool.name == "Monitor"
            && (guarded(opts, ToolName::flat("Bash")) || guarded(opts, ToolName::flat("PowerShell")))
}

enum Decision<'a> {
    Allow,
    Rule(&'a Value),
}

fn paths<'a>(
    opts: &'a Value,
    tool: ToolName<'_>,
    input: &Value,
    cwd: Option<&str>,
) -> Checked<Decision<'a>> {
    let mut matched = Decision::Allow;
    for rule in opts["rules"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| guarded(r, tool))
    {
        let path = match tool.name {
            "read_file" | "write_file" | "edit_file" => tool_path(tool.name, input).ok(),
            _ => input["file_path"]
                .as_str()
                .or_else(|| input["notebook_path"].as_str()),
        }
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .ok_or(Invalid)?;
        for prefix in rule["prefixes"].as_array().unwrap() {
            let prefix = prefix.as_str().unwrap();
            let windows = windows_prefix(prefix);
            let base = absolute(prefix, windows).ok_or(Invalid)?;
            if let Some(mut p) = candidate(path, cwd, windows)? {
                let mut base = base.trim_end_matches('/').to_owned();
                if rule["ignore_case"] == true {
                    base = caseless::default_case_fold_str(&base);
                    p = caseless::default_case_fold_str(&p);
                }
                let p = p.trim_end_matches('/');
                if let Some(rest) = p.strip_prefix(&base) {
                    if rest.is_empty() || rest.starts_with('/') {
                        if rule["action"] == "deny" {
                            return Ok(Decision::Rule(rule));
                        }
                        if matches!(matched, Decision::Allow) {
                            matched = Decision::Rule(rule);
                        }
                        break;
                    }
                }
            }
        }
    }
    Ok(matched)
}

pub fn envelope(module: &str, action: &str, rule: &str, message: &str) -> String {
    let message = match (message, action) {
        ("", "deny") => "Blocked by a configured guard rule.",
        ("", _) => "Confirmation required by a configured guard rule.",
        _ => message,
    };
    let ascii = to_python_json_string_literal(&format!("{message} [hooks-pack {module}:{rule}]"));
    format!("{{\"hookSpecificOutput\": {{\"hookEventName\": \"PreToolUse\", \"permissionDecision\": \"{action}\", \"permissionDecisionReason\": {ascii}}}}}\n")
}

pub(crate) fn advisory(event: &str, message: &str) -> String {
    serde_json::json!({"hookSpecificOutput": {
        "hookEventName": event, "additionalContext": message
    }})
    .to_string()
}

pub(crate) fn tool_path<'a>(tool: &str, input: &'a Value) -> Checked<&'a str> {
    // Select the tool's native field first. A malformed native field must
    // not silently redirect the check to a different alias.
    let native = match tool {
        "read_file" | "write_file" | "edit_file" => "Path",
        "view_file" => "AbsolutePath",
        "write_to_file" | "replace_file_content" | "multi_replace_file_content" => "TargetFile",
        _ => "file_path",
    };
    [
        native,
        "TargetFile",
        "AbsolutePath",
        "absolute_path",
        "Path",
        "file_path",
        "path",
    ]
    .iter()
    .find_map(|key| input.get(*key))
    .and_then(Value::as_str)
    .filter(|path| !path.is_empty() && path.len() <= MAX_PATH_BYTES && !path.contains('\0'))
    .ok_or(Invalid)
}

fn under_root(target: &str, root: &str) -> bool {
    target
        .strip_prefix(root.trim_end_matches('/'))
        .is_some_and(|rest| rest.starts_with('/'))
}

pub(crate) fn in_workspace(path: &str, cwd: &str) -> Checked<bool> {
    let windows = windows_prefix(cwd);
    let root = absolute(cwd, windows).ok_or(Invalid)?;
    if windows {
        let bytes = path.as_bytes();
        let first_sep = bytes.first().is_some_and(|b| matches!(b, b'/' | b'\\'));
        let second_sep = bytes.get(1).is_some_and(|b| matches!(b, b'/' | b'\\'));
        if first_sep && second_sep {
            let target = absolute(path, true).ok_or(Invalid)?;
            return Ok(under_root(&target, &root));
        }
        if first_sep {
            let (vol, _) = windows_root(&root).ok_or(Invalid)?;
            let joined = format!("{vol}{path}");
            let volume_target = absolute(&joined, true).ok_or(Invalid)?;
            if under_root(&volume_target, &root) {
                return Ok(true);
            }
            if path.starts_with('/') {
                if let Some(msys_target) = absolute(path, true) {
                    return Ok(under_root(&msys_target, &root));
                }
            }
            return Ok(false);
        }
    }
    let Some(target) = candidate(path, Some(cwd), windows)? else {
        return Ok(false);
    };
    Ok(under_root(&target, &root))
}

/// `None` if the check panicked. A guard must not allow a call that it could not check.
fn unwinding<T>(check: impl FnOnce() -> T) -> Option<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(check)).ok()
}

fn ask(module: &str) -> String {
    envelope(module, "ask", "guard_error", ERROR)
}

pub fn evaluate(module: &str, cfg: &Config, event: &Value) -> Checked<String> {
    let name = event["hook_event_name"].as_str().ok_or(Invalid)?;
    require(event.get("stop_hook_active").is_none_or(Value::is_boolean))?;
    if module == prompt_cache_guard::MODULE_NAME && name == "UserPromptSubmit" {
        return prompt_cache_guard::evaluate(event, false);
    }
    if name != "PreToolUse" {
        require(matches!(
            name,
            "SessionStart"
                | "PreInvocation"
                | "UserPromptSubmit"
                | "PostToolUse"
                | "PostToolUseFailure"
                | "PreCompact"
                | "Stop"
                | "StopFailure"
        ))?;
        return Ok(ALLOW.to_owned());
    }
    let short = |v: &Value, limit| v.as_str().is_some_and(|s| s.chars().count() <= limit);
    require(event["transcript_path"].is_null() || short(&event["transcript_path"], 4096))?;
    let tool = ToolName::from_event(event).ok_or(Invalid)?;
    let input = &event["tool_input"];
    require(tool.within_limit(MAX_NAME_CHARS) && input.is_object())?;
    if module == prompt_cache_guard::MODULE_NAME {
        return prompt_cache_guard::evaluate(event, cfg.opts["strict"] == true);
    }
    if module == surgical_read_guard::MODULE_NAME {
        return surgical_read_guard::evaluate(tool.name, input, event);
    }
    if module == write_security_scan::MODULE_NAME {
        return write_security_scan::evaluate(tool.name, input, event, cfg);
    }
    let canonical = match tool.name.to_ascii_lowercase().as_str() {
        "bash" | "sh" | "shell" | "exec_command" | "run_command" | "shell_command" => "Bash",
        "powershell" | "pwsh" => "PowerShell",
        "monitor" => "Monitor",
        _ => tool.name,
    };
    let sent = tool;
    let normalized;
    let (tool, input) = if matches!(module, COMMANDS | BRANCHES)
        && matches!(canonical, "Bash" | "PowerShell" | "Monitor")
    {
        let mut fields = input.as_object().ok_or(Invalid)?.iter().filter(|(k, _)| {
            matches!(
                k.to_ascii_lowercase().as_str(),
                "command" | "commandline" | "cmd" | "command_line"
            )
        });
        let Some((key, cmd)) = fields.next() else {
            return Ok(ask(module));
        };
        if !cmd.is_string() || fields.next().is_some() {
            return Ok(ask(module));
        }
        if key == "command" {
            (ToolName::flat(canonical), input)
        } else {
            normalized = serde_json::json!({"command":cmd});
            (ToolName::flat(canonical), &normalized)
        }
    } else {
        (tool, input)
    };
    for key in ["command", "file_path", "notebook_path"] {
        let field = &input[key];
        require(
            field.is_null() || (field.is_string() && (key == "command" || short(field, 4096))),
        )?;
    }
    if module == COMMANDS {
        return commands::evaluate(cfg, (tool, sent), input, event["cwd"].as_str());
    }
    if module == BRANCHES {
        if guarded_command(&cfg.opts, tool) || guarded_command(&cfg.opts, sent) {
            let cmd = input["command"].as_str().ok_or(Invalid)?;
            return protected_branches::evaluate(cmd, &cfg.opts, tool.name == "PowerShell");
        }
        return Ok(ALLOW.to_owned());
    }
    let cwd = event["cwd"].as_str().filter(|s| s.chars().count() <= 4096);
    match paths(&cfg.opts, tool, input, cwd) {
        Ok(Decision::Allow) => Ok(ALLOW.to_owned()),
        Ok(Decision::Rule(r)) => Ok(envelope(
            module,
            r["action"].as_str().unwrap(),
            r["id"].as_str().unwrap(),
            r["message"].as_str().unwrap(),
        )),
        Err(e) => Err(e),
    }
}

/// Add a Safety warning to a guard's own output without changing its decision.
fn with_warning(output: String, warning: Option<String>) -> String {
    let Some(warning) = warning else {
        return output;
    };
    let mut doc: Value = serde_json::from_str(&output).unwrap_or_default();
    let Some(result) = doc.get_mut("hookSpecificOutput") else {
        return advisory("PreToolUse", &warning);
    };
    let context = match result["additionalContext"].as_str() {
        Some(own) => format!("{warning}\n{own}"),
        None => warning,
    };
    result["additionalContext"] = context.into();
    format!("{doc}\n")
}

pub fn run(cli: &GuardCli) -> String {
    run_with_reader(cli, io::stdin().lock())
}

#[cfg(test)]
thread_local! {
    static RUNNER_REQUIRE_BLOOM_OVERRIDE: std::cell::Cell<Option<bool>> =
        const { std::cell::Cell::new(None) };
}

fn require_bloom_for_runner() -> bool {
    #[cfg(test)]
    if let Some(override_val) = RUNNER_REQUIRE_BLOOM_OVERRIDE.with(std::cell::Cell::get) {
        return override_val;
    }
    write_security_scan::require_bloom_enabled(&|k| std::env::var(k).ok())
}

#[cfg(test)]
pub(crate) fn run_with_reader_env(
    cli: &GuardCli,
    reader: impl Read,
    env_get: &impl Fn(&str) -> Option<String>,
) -> String {
    struct ResetGuard(Option<bool>);
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            RUNNER_REQUIRE_BLOOM_OVERRIDE.with(|cell| cell.set(self.0));
        }
    }
    let next = Some(write_security_scan::require_bloom_enabled(env_get));
    let prev = RUNNER_REQUIRE_BLOOM_OVERRIDE.with(|cell| cell.replace(next));
    let _reset = ResetGuard(prev);
    run_with_reader(cli, reader)
}

pub fn run_with_reader(cli: &GuardCli, reader: impl Read) -> String {
    let overlay = desktop::load(cli);
    if matches!(&overlay, Ok(state) if state.enabled == Some(false)) {
        return ALLOW.to_owned();
    }
    let cfg = overlay.and_then(|overlay| {
        let bytes = bounded(
            File::open(&cli.config).map_err(|_| Invalid)?,
            MAX_CONFIG_BYTES,
        )
        .map_err(|_| Invalid)?;
        require(bytes.len() <= MAX_CONFIG_BYTES)?;
        let doc = parse(&bytes)?;
        let mut cfg = config_with_switch(&doc, &cli.module, overlay.enabled)?;
        if cfg.enabled && cli.module == write_security_scan::MODULE_NAME {
            cfg.waivers = desktop::waivers(cli);
        }
        Ok((cfg, overlay))
    });
    let mut data = Vec::new();
    let scanner = cli.module == write_security_scan::MODULE_NAME;
    let require_bloom = scanner && require_bloom_for_runner();
    let (cfg, overlay) = match cfg {
        Ok((c, _)) if !c.enabled => return ALLOW.to_owned(),
        Ok(pair) => pair,
        Err(_) if cli.module == surgical_read_guard::MODULE_NAME => return ALLOW.to_owned(),
        Err(_) => {
            let _ = reader.take(MAX_INPUT as u64).read_to_end(&mut data);
            let (wire, submit) = crate::event::prefix(&data);
            let reply = if scanner {
                write_security_scan::not_scanned(
                    "invalid settings",
                    if require_bloom { "deny" } else { "allow" },
                )
            } else if cli.module == prompt_cache_guard::MODULE_NAME && submit {
                ALLOW.to_owned()
            } else {
                envelope(&cli.module, "ask", "invalid_config", INVALID)
            };
            return wire.line(reply);
        }
    };
    let advisory_only = cli.module == surgical_read_guard::MODULE_NAME
        || cli.module == prompt_cache_guard::MODULE_NAME && cfg.opts["strict"] != true;
    let not_scanned = |reason: &str| {
        let on_error = if require_bloom {
            "deny"
        } else {
            cfg.opts["on_error"].as_str().unwrap_or("allow")
        };
        write_security_scan::not_scanned(reason, on_error)
    };
    let input_error = |(wire, submit): (crate::event::Wire, bool)| {
        let reply = if scanner {
            not_scanned("the hook input is too large or unreadable")
        } else if advisory_only || cli.module == prompt_cache_guard::MODULE_NAME && submit {
            ALLOW.to_owned()
        } else {
            ask(&cli.module)
        };
        wire.line(reply)
    };
    let read = reader
        .take((cfg.input_limit + 1) as u64)
        .read_to_end(&mut data);
    if read.is_err() || data.len() > cfg.input_limit {
        return input_error(crate::event::prefix(&data));
    }
    let Ok(event) = parse(&data) else {
        return if !scanner && cfg.opts["on_error"] == "allow" {
            ALLOW.to_owned()
        } else {
            input_error(crate::event::prefix(&data))
        };
    };
    let wire = crate::event::Wire::detect(&event);
    let Some(event) = crate::event::normalize(event) else {
        return input_error((wire, false));
    };
    let checked = unwinding(|| {
        (
            overlay.evaluate(&event),
            evaluate(&cli.module, &cfg, &event),
        )
    });
    let Some((custom, verdict)) = checked else {
        return wire.line(if advisory_only {
            ALLOW.to_owned()
        } else {
            ask(&cli.module)
        });
    };
    let warning = match custom {
        Ok(desktop::Verdict::Block(id)) => return wire.line(envelope(&cli.module, "deny", id, "")),
        Ok(desktop::Verdict::Warn(id)) => {
            Some(format!("Guard warning: {id}"))
        }
        Ok(desktop::Verdict::Allow) => None,
        Err(_) => return wire.line(ask(&cli.module)),
    };
    let output = match verdict {
        Err(_) if scanner => not_scanned("the hook input is not a valid tool call"),
        Err(_) if advisory_only || event["hook_event_name"] == "UserPromptSubmit" => {
            ALLOW.to_owned()
        }
        Ok(s) => s,
        Err(Failure::ParserBudgetExceeded) => envelope(
            &cli.module,
            "ask",
            "ParserBudgetExceeded",
            "Shell inspection exceeded its work limit.",
        ),
        Err(_) if cfg.opts["on_error"] == "allow" => ALLOW.to_owned(),
        Err(_) => ask(&cli.module),
    };
    wire.line(with_warning(output, warning))
}

#[test]
fn guard_tool_names_match_the_example_schema() {
    let schema: Value = serde_json::from_str(include_str!("../../../../examples/hooks/schema.json"))
        .unwrap();
    let modules = &schema["properties"]["modules"]["properties"];
    let limit = format!("mcp_{}", "a".repeat(96));
    let too_long = format!("{limit}b");
    for module in [COMMANDS, BRANCHES, PATHS] {
        let properties = &modules[module]["properties"];
        let owner = if module == BRANCHES {
            properties
        } else {
            &properties["rules"]["items"]["properties"]
        };
        let pattern = owner["tools"]["items"]["pattern"].as_str().unwrap();
        let re = regex::Regex::new(pattern).unwrap();
        for (name, valid) in [
            ("Bash", true),
            ("mcp__a.b-c__read_file", true),
            ("McP_a.b-c_read.file", true),
            (&limit, true),
            (&too_long, false),
            ("ordinary.name", false),
            ("ordinary-name", false),
            ("mcp__a/b__c", false),
        ] {
            assert_eq!(re.is_match(name), valid, "{module} schema: {name}");
            assert_eq!(names(&serde_json::json!([name]), false).is_ok(), valid, "{name}");
        }
    }
}
