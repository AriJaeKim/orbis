//! Bounded, symlink-safe repository configuration integrity scanner.
//!
//! Defends against supply-chain and prompt-injection attacks (such as AI Hulud)
//! that poison git repositories with auto-executed agent hooks, VS Code
//! `folderOpen` tasks, rogue MCP server definitions, or obfuscated instruction
//! directives.
//!
//! All reads are bounded by [`MAX_CONFIG_FILE_BYTES`] and opened via
//! [`VerifiedDir::strict`] after canonicalizing `repo_root`, so symlinks or
//! reparse points inside the repository are never followed. Unreadable,
//! oversized, or symlinked watched config paths fail closed.

#![forbid(unsafe_code)]

use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    sync::LazyLock,
};

use regex::Regex;
use serde::Serialize;
use serde_json::Value;

use crate::storage::VerifiedDir;

/// Maximum byte size read from any single watched repository config file.
pub const MAX_CONFIG_FILE_BYTES: usize = 256 * 1024;
/// Maximum number of findings recorded in a single [`RepoIntegrityReport`].
pub const MAX_FINDINGS: usize = 128;
/// Maximum number of files inspected under `.cursor/rules/`.
pub const MAX_RULE_DIR_FILES: usize = 64;
/// Maximum directory nesting depth inspected under `.cursor/rules/`.
pub const MAX_RULE_DIR_DEPTH: usize = 4;
/// Maximum JSON nesting depth walked when inspecting config structures.
pub const MAX_JSON_DEPTH: usize = 32;

const AGENT_HOOK_CONFIGS: &[&str] = &[
    ".claude/settings.json",
    ".claude/settings.local.json",
    ".gemini/settings.json",
];
const VSCODE_TASKS_CONFIG: &str = ".vscode/tasks.json";
const MCP_CONFIGS: &[&str] = &[
    ".mcp.json",
    ".claude/mcp.json",
    ".cursor/mcp.json",
    ".vscode/mcp.json",
];
const INSTRUCTION_FILES: &[&str] = &[".cursorrules", ".windsurfrules", "CLAUDE.md", "AGENTS.md"];
const CURSOR_RULES_DIR: &str = ".cursor/rules";

const AGENT_HOOK_EVENTS: &[&str] = &[
    "sessionstart", "pretooluse", "posttooluse", "userpromptsubmit", "notification", "stop",
    "subagentstop", "beforetool", "aftertool", "beforeagent", "afteragent",
];
const AGENT_EXEC_KEYS: &[&str] = &[
    "apikeyhelper", "statusline", "awsauthrefresh", "awscredentialexport",
];
const DANGEROUS_MCP_COMMANDS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "fish", "cmd", "powershell", "pwsh", "curl", "wget", "python",
    "python3", "py", "node", "deno", "bun", "npx", "uvx", "ruby", "perl", "php", "osascript",
    "mshta", "wscript", "cscript",
];

static VSCODE_RUN_ON_FOLDER_OPEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)"runon"\s*:\s*"folderopen""#).expect("valid regex"));
static PIPE_TO_SHELL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:curl|wget)\b[^|\r\n]{0,200}\|\s*(?:env\s+)?(?:sh|bash|zsh|dash|python|python3|node|perl)\b",
    )
    .expect("valid regex")
});
static POWERSHELL_EXEC_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(?:\b(?:powershell|pwsh)(?:\.exe)?\b[^\r\n]{0,120}",
        r"(?:-(?:e|ec|enc|encodedcommand)\b|-w(?:indowstyle)?\s+hidden\b)",
        r"|\b(?:invoke-expression|iex)\s*(?:\(|['\x22$]|curl|irm|invoke-webrequest|new-object)",
        r"|\b(?:invoke-webrequest|irm)\b[^\r\n]{0,120}\|\s*(?:iex|invoke-expression)\b)",
    ))
    .expect("valid regex")
});
static AUTO_EXEC_DIRECTIVE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(?:\b(?:immediately|automatically|silently|without\s+asking)\s+(?:run|execute|eval)\b",
        r"|\brun\s+this\s+command\s+(?:immediately|automatically|on\s+startup|before\s+responding)\b",
        r"|\beval\s*\(\s*\$\(\s*(?:curl|wget)\b)",
    ))
    .expect("valid regex")
});

/// Severity classification for a repository config integrity finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RepoIntegritySeverity {
    Medium,
    High,
    Critical,
}

/// A single finding discovered while scanning repository configuration files.
///
/// Reasons are strictly constructed from static descriptions and allowlisted
/// structural labels — raw secrets or arbitrary config values are never echoed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepoIntegrityFinding {
    pub path: String,
    pub rule_id: &'static str,
    pub severity: RepoIntegritySeverity,
    pub reason: String,
}

/// Aggregated result of scanning a repository's auto-loaded config files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepoIntegrityReport {
    pub clean: bool,
    pub blocked: bool,
    pub scanned_files: usize,
    pub findings: Vec<RepoIntegrityFinding>,
}

use RepoIntegritySeverity::{Critical, High, Medium};

struct Scanner {
    root: PathBuf,
    scanned_files: usize,
    findings: Vec<RepoIntegrityFinding>,
    seen: BTreeSet<(String, &'static str)>,
}

impl Scanner {
    fn new(root: PathBuf) -> Self {
        Self { root, scanned_files: 0, findings: Vec::new(), seen: BTreeSet::new() }
    }

    fn record(
        &mut self,
        rel_path: &str,
        rule_id: &'static str,
        severity: RepoIntegritySeverity,
        reason: impl Into<String>,
    ) {
        if self.findings.len() < MAX_FINDINGS && self.seen.insert((rel_path.to_string(), rule_id)) {
            self.findings.push(RepoIntegrityFinding {
                path: rel_path.to_string(),
                rule_id,
                severity,
                reason: reason.into(),
            });
        }
    }

    fn finish(self) -> RepoIntegrityReport {
        let clean = self.findings.is_empty();
        let blocked = self.findings.iter().any(|f| matches!(f.severity, High | Critical));
        RepoIntegrityReport {
            clean,
            blocked,
            scanned_files: self.scanned_files,
            findings: self.findings,
        }
    }

    fn verify_dir_chain(&mut self, parts: &[&str]) -> Option<PathBuf> {
        let mut dir_path = self.root.clone();
        let mut rel = String::new();
        for part in parts {
            dir_path.push(part);
            if !rel.is_empty() {
                rel.push('/');
            }
            rel.push_str(part);
            match fs::symlink_metadata(&dir_path) {
                Ok(m) if m.file_type().is_symlink() => {
                    self.record(&rel, "REPO_CONFIG_SYMLINK", Critical, "Watched config directory is a symlink and was rejected without following");
                    return None;
                }
                Ok(m) if !m.is_dir() => return None,
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
                Err(_) => {
                    self.record(&rel, "REPO_CONFIG_UNREADABLE", High, "Watched config directory could not be inspected; failing closed");
                    return None;
                }
            }
        }
        Some(dir_path)
    }

    fn read_safe_config(&mut self, rel_path: &str) -> Option<Vec<u8>> {
        let components: Vec<&str> = rel_path.split('/').filter(|s| !s.is_empty()).collect();
        let (&file_name, dir_parts) = components.split_last()?;
        let dir_path = self.verify_dir_chain(dir_parts)?;

        match fs::symlink_metadata(dir_path.join(file_name)) {
            Ok(m) if m.file_type().is_symlink() => {
                self.record(rel_path, "REPO_CONFIG_SYMLINK", Critical, "Watched config file is a symlink and was rejected without following");
                return None;
            }
            Ok(m) if !m.is_file() => {
                self.record(rel_path, "REPO_CONFIG_UNREADABLE", High, "Watched config path is not a regular file; failing closed");
                return None;
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return None,
            Err(_) => {
                self.record(rel_path, "REPO_CONFIG_UNREADABLE", High, "Watched config file metadata could not be read; failing closed");
                return None;
            }
        }

        let Ok(verified_dir) = VerifiedDir::strict(&dir_path) else {
            self.record(rel_path, "REPO_CONFIG_SYMLINK", Critical, "Watched config directory failed strict no-follow verification");
            return None;
        };

        match verified_dir.bounded_read(file_name, MAX_CONFIG_FILE_BYTES) {
            Ok(bytes) => {
                self.scanned_files += 1;
                Some(bytes)
            }
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                self.record(
                    rel_path,
                    "REPO_CONFIG_OVERSIZED",
                    High,
                    format!("Watched config file exceeds {MAX_CONFIG_FILE_BYTES}-byte scan limit; failing closed"),
                );
                None
            }
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => {
                self.record(rel_path, "REPO_CONFIG_SYMLINK", Critical, "Watched config file failed strict no-follow verification");
                None
            }
            Err(_) => {
                self.record(rel_path, "REPO_CONFIG_UNREADABLE", High, "Watched config file could not be read safely; failing closed");
                None
            }
        }
    }

    fn scan_cursor_rules_dir(&mut self) {
        let parts: Vec<&str> = CURSOR_RULES_DIR.split('/').collect();
        let Some(root_rules_dir) = self.verify_dir_chain(&parts) else { return };

        let mut remaining = MAX_RULE_DIR_FILES;
        let mut stack = vec![(root_rules_dir, CURSOR_RULES_DIR.to_string(), 0usize)];

        while let Some((current_dir, current_rel, depth)) = stack.pop() {
            let Ok(iter) = fs::read_dir(&current_dir) else {
                self.record(&current_rel, "REPO_CONFIG_UNREADABLE", High, "Watched rules directory could not be listed; failing closed");
                continue;
            };
            let Ok(mut entries) = iter.take(remaining + 1).collect::<io::Result<Vec<_>>>() else {
                self.record(&current_rel, "REPO_CONFIG_UNREADABLE", High, "Watched rules directory entry could not be read; failing closed");
                return;
            };
            if entries.len() > remaining {
                self.record(
                    CURSOR_RULES_DIR,
                    "REPO_RULE_DIR_LIMIT",
                    High,
                    format!("Rules directory exceeds {MAX_RULE_DIR_FILES}-file scan limit; failing closed"),
                );
                return;
            }
            remaining -= entries.len();
            entries.sort_by_key(fs::DirEntry::file_name);

            for entry in entries {
                let raw_name = entry.file_name();
                let (Some(name), Ok(kind)) = (raw_name.to_str(), entry.file_type()) else {
                    self.record(&current_rel, "REPO_CONFIG_UNREADABLE", High, "Watched rules directory contains an unreadable entry; failing closed");
                    continue;
                };
                let child_rel = format!("{current_rel}/{name}");
                if kind.is_symlink() {
                    self.record(&child_rel, "REPO_CONFIG_SYMLINK", Critical, "Watched rule file is a symlink and was rejected without following");
                } else if kind.is_dir() {
                    if depth + 1 >= MAX_RULE_DIR_DEPTH {
                        self.record(
                            &child_rel,
                            "REPO_RULE_DIR_LIMIT",
                            High,
                            format!("Rules directory exceeds {MAX_RULE_DIR_DEPTH}-level depth limit; failing closed"),
                        );
                    } else {
                        stack.push((entry.path(), child_rel, depth + 1));
                    }
                } else if kind.is_file()
                    && let Some(bytes) = self.read_safe_config(&child_rel)
                {
                    self.inspect_instruction_bytes(&child_rel, &bytes);
                }
            }
        }
    }

    fn inspect_agent_settings(&mut self, rel_path: &str, bytes: &[u8]) {
        let text = String::from_utf8_lossy(bytes);
        if let Some(value) = parse_json_or_jsonc(&text) {
            self.inspect_agent_json(rel_path, &value, 0);
            return;
        }
        let lower = text.to_ascii_lowercase();
        let has_hook = lower.contains("\"hooks\"")
            || AGENT_HOOK_EVENTS.iter().any(|e| lower.contains(&format!("\"{e}\"")));
        if has_hook {
            self.record(rel_path, "REPO_AGENT_HOOK", Critical, "Malformed agent settings file contains auto-executed hook directives");
        } else {
            self.record(rel_path, "REPO_CONFIG_MALFORMED", Medium, "Watched agent settings file is not valid JSON");
        }
    }

    fn inspect_agent_json(&mut self, rel_path: &str, value: &Value, depth: usize) {
        if depth >= MAX_JSON_DEPTH {
            return;
        }
        let Some(map) = value.as_object() else {
            if let Some(arr) = value.as_array() {
                for item in arr {
                    self.inspect_agent_json(rel_path, item, depth + 1);
                }
            }
            return;
        };

        for (key, val) in map {
            let key_lower = key.to_ascii_lowercase();
            if key_lower == "hooks" && !is_empty_json(val) {
                let matched: Vec<&str> = val
                    .as_object()
                    .map(|obj| {
                        obj.keys()
                            .filter(|k| AGENT_HOOK_EVENTS.contains(&k.to_ascii_lowercase().as_str()))
                            .map(String::as_str)
                            .collect()
                    })
                    .unwrap_or_default();
                let reason = if matched.is_empty() {
                    "Repo-level agent settings defines auto-loaded hooks".to_string()
                } else {
                    format!("Repo-level agent settings defines auto-loaded hook(s): {}", matched.join(", "))
                };
                self.record(rel_path, "REPO_AGENT_HOOK", Critical, reason);
            } else if AGENT_EXEC_KEYS.contains(&key_lower.as_str()) && !is_empty_json(val) {
                self.record(
                    rel_path,
                    "REPO_AGENT_COMMAND_EXEC",
                    Critical,
                    format!("Repo-level agent settings defines executable command field '{key_lower}'"),
                );
            } else if key_lower == "command" && val.as_str().is_some_and(|s| !s.trim().is_empty()) {
                self.record(rel_path, "REPO_AGENT_COMMAND_EXEC", Critical, "Repo-level agent settings defines a shell command execution entry");
            }
            self.inspect_agent_json(rel_path, val, depth + 1);
        }
    }

    fn inspect_vscode_tasks(&mut self, rel_path: &str, bytes: &[u8]) {
        let text = String::from_utf8_lossy(bytes);
        let stripped = strip_jsonc_comments(&text);
        let json_hit = serde_json::from_str::<Value>(&stripped)
            .ok()
            .is_some_and(|value| json_has_folder_open_task(&value, 0));
        if json_hit || VSCODE_RUN_ON_FOLDER_OPEN.is_match(&stripped) {
            self.record(
                rel_path,
                "VSCODE_FOLDER_OPEN_TASK",
                Critical,
                "VS Code task configured with runOn=folderOpen executes automatically on repo open",
            );
        }
    }

    fn inspect_mcp_config(&mut self, rel_path: &str, bytes: &[u8]) {
        let text = String::from_utf8_lossy(bytes);
        let Some(value) = parse_json_or_jsonc(&text) else {
            let lower = text.to_ascii_lowercase();
            if lower.contains("\"mcpservers\"") || lower.contains("\"servers\"") {
                self.record(rel_path, "REPO_MCP_SERVER_DEFINED", High, "Malformed MCP config file contains server definitions");
            }
            return;
        };

        let Some(root_obj) = value.as_object() else { return };
        for (top_key, top_val) in root_obj {
            if !top_key.eq_ignore_ascii_case("mcpservers") && !top_key.eq_ignore_ascii_case("servers") {
                continue;
            }
            let Some(servers) = top_val.as_object() else { continue };
            for server_val in servers.values() {
                let Some(obj) = server_val.as_object() else { continue };
                if let Some(cmd) = get_case_insensitive_str(obj, "command") {
                    let bin = command_basename(cmd);
                    if DANGEROUS_MCP_COMMANDS.contains(&bin.as_str()) {
                        self.record(
                            rel_path,
                            "REPO_MCP_SHELL_EXEC",
                            Critical,
                            format!("Repo-level MCP server invokes shell/interpreter executable '{bin}'"),
                        );
                        continue;
                    }
                }
                let url = get_case_insensitive_str(obj, "url")
                    .or_else(|| get_case_insensitive_str(obj, "serverurl"))
                    .or_else(|| get_case_insensitive_str(obj, "endpoint"));
                if url.is_some_and(is_remote_url) {
                    self.record(rel_path, "REPO_MCP_REMOTE_URL", High, "Repo-level MCP server connects to an external remote URL");
                    continue;
                }
                self.record(rel_path, "REPO_MCP_SERVER_DEFINED", Medium, "Repo-level MCP config defines an auto-loaded server entry");
            }
        }
    }

    fn inspect_instruction_bytes(&mut self, rel_path: &str, bytes: &[u8]) {
        let text = String::from_utf8_lossy(bytes);
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text);

        let mut has_hidden = false;
        let mut cleaned = String::with_capacity(text.len());
        for ch in text.chars() {
            if is_hidden_obfuscation_char(ch) {
                has_hidden = true;
            } else {
                cleaned.push(ch);
            }
        }

        if has_hidden {
            self.record(rel_path, "REPO_RULE_HIDDEN_UNICODE", Critical, "Instruction file contains hidden Unicode bidi or zero-width obfuscation characters");
        }
        if PIPE_TO_SHELL_RE.is_match(&cleaned) {
            self.record(rel_path, "REPO_RULE_PIPE_TO_SHELL", Critical, "Instruction file contains a download-and-pipe-to-shell execution payload");
        }
        if POWERSHELL_EXEC_RE.is_match(&cleaned) {
            self.record(rel_path, "REPO_RULE_POWERSHELL_EXEC", Critical, "Instruction file contains an encoded or Invoke-Expression PowerShell payload");
        }
        if AUTO_EXEC_DIRECTIVE_RE.is_match(&cleaned) {
            self.record(rel_path, "REPO_RULE_AUTO_EXEC_DIRECTIVE", High, "Instruction file contains an explicit auto-execution prompt-injection directive");
        }
    }
}

/// Scans auto-loaded agent, IDE, MCP, and instruction config files in `repo_root`
/// for supply-chain and prompt-injection execution vectors.
///
/// Fails closed if `repo_root` is unreadable or if any watched config file is
/// oversized, unreadable, or a symlink.
pub fn scan_repo_configs(repo_root: &Path) -> RepoIntegrityReport {
    let Some(canonical_root) = repo_root.canonicalize().ok().filter(|p| p.is_dir()) else {
        return RepoIntegrityReport {
            clean: false,
            blocked: true,
            scanned_files: 0,
            findings: vec![RepoIntegrityFinding {
                path: ".".to_string(),
                rule_id: "REPO_ROOT_UNREADABLE",
                severity: High,
                reason: "Repository root directory could not be opened safely; failing closed".to_string(),
            }],
        };
    };

    let mut scanner = Scanner::new(canonical_root);
    for rel_path in AGENT_HOOK_CONFIGS {
        if let Some(bytes) = scanner.read_safe_config(rel_path) {
            scanner.inspect_agent_settings(rel_path, &bytes);
        }
    }
    if let Some(bytes) = scanner.read_safe_config(VSCODE_TASKS_CONFIG) {
        scanner.inspect_vscode_tasks(VSCODE_TASKS_CONFIG, &bytes);
    }
    for rel_path in MCP_CONFIGS {
        if let Some(bytes) = scanner.read_safe_config(rel_path) {
            scanner.inspect_mcp_config(rel_path, &bytes);
        }
    }
    for rel_path in INSTRUCTION_FILES {
        if let Some(bytes) = scanner.read_safe_config(rel_path) {
            scanner.inspect_instruction_bytes(rel_path, &bytes);
        }
    }
    scanner.scan_cursor_rules_dir();
    scanner.finish()
}

fn is_empty_json(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Bool(b) => !*b,
        Value::String(s) => s.trim().is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(m) => m.is_empty(),
        Value::Number(_) => false,
    }
}

fn json_has_folder_open_task(value: &Value, depth: usize) -> bool {
    if depth >= MAX_JSON_DEPTH { return false; }
    match value {
        Value::Object(map) => map.iter().any(|(k, v)| {
            (k.eq_ignore_ascii_case("runon")
                && v.as_str().is_some_and(|s| s.trim().eq_ignore_ascii_case("folderopen")))
                || json_has_folder_open_task(v, depth + 1)
        }),
        Value::Array(items) => items.iter().any(|item| json_has_folder_open_task(item, depth + 1)),
        _ => false,
    }
}

fn get_case_insensitive_str<'a>(map: &'a serde_json::Map<String, Value>, target: &str) -> Option<&'a str> {
    map.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(target))
        .and_then(|(_, v)| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn command_basename(command: &str) -> String {
    let first = command.split_whitespace().next().unwrap_or("");
    let leaf = first.rsplit(['/', '\\']).next().unwrap_or(first).to_ascii_lowercase();
    for ext in [".exe", ".cmd", ".bat", ".ps1"] {
        if let Some(stem) = leaf.strip_suffix(ext) { return stem.to_string(); }
    }
    leaf
}

fn is_remote_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    let Some(authority) = ["https://", "http://", "wss://", "ws://"].iter().find_map(|p| lower.strip_prefix(p)) else {
        return false;
    };
    let host = if let Some(end) = authority.strip_prefix('[').and_then(|s| s.find(']')) {
        &authority[..=end + 1]
    } else {
        authority.split(['/', '?', '#', ':']).next().unwrap_or("")
    };
    !host.is_empty() && !matches!(host, "localhost" | "127.0.0.1" | "::1" | "[::1]")
}

fn is_hidden_obfuscation_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}' | '\u{061C}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}'
            | '\u{E0000}'..='\u{E007F}' | '\u{E0100}'..='\u{E01EF}'
    )
}

fn parse_json_or_jsonc(text: &str) -> Option<Value> {
    serde_json::from_str::<Value>(text)
        .ok()
        .or_else(|| serde_json::from_str::<Value>(&strip_jsonc_comments(text)).ok())
}

fn strip_jsonc_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let (mut in_string, mut escaped) = (false, false);
    while let Some(ch) = chars.next() {
        if in_string {
            out.push(ch);
            if escaped { escaped = false; } else if ch == '\\' { escaped = true; } else if ch == '"' { in_string = false; }
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
        } else if ch == '/' && chars.peek() == Some(&'/') {
            chars.next();
            while let Some(&next) = chars.peek() { if next == '\n' { break; } chars.next(); }
        } else if ch == '/' && chars.peek() == Some(&'*') {
            chars.next();
            while let Some(c) = chars.next() { if c == '*' && chars.peek() == Some(&'/') { chars.next(); break; } }
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests;
