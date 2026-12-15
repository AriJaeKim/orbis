//! Desktop guard overlays share the installed guard directory and never run shell commands.
use super::*;
use fw_core::storage::{open_verified_dir, VerifiedDir};
use regex::{Regex, RegexBuilder};
use serde::Deserialize;
use std::collections::BTreeMap;

const MAX_SAFETY_BYTES: usize = 4 * 1024;
const MAX_RULE_BYTES: usize = 256 * 1024;
const MAX_RULES: usize = 64;
const MAX_ID_BYTES: usize = 64;
const MAX_ITEMS: usize = 50;
const MAX_PATTERN_CHARS: usize = 200;
const MAX_REGEX_BYTES: usize = 1024 * 1024;
const MAX_SCAN_BYTES: usize = 16 * MAX_INPUT;

#[derive(Deserialize, Default)]
struct Safety {
    master_disable_hooks: bool,
    #[serde(default)]
    enabled_by_id: BTreeMap<String, bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rule {
    id: String,
    enabled: bool,
    action: String,
    #[serde(default)]
    fail_closed: bool,
    match_tools: Vec<String>,
    #[serde(default)]
    patterns: Vec<String>,
    #[serde(default)]
    protected_paths: Vec<String>,
}

#[derive(Default)]
pub(super) struct Overlay {
    pub enabled: Option<bool>,
    rules: Vec<Rule>,
}

fn read(dir: &VerifiedDir, file: &str, limit: usize) -> Checked<Option<Value>> {
    match dir.bounded_read(file, limit) {
        Ok(bytes) => parse(&bytes).map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Invalid),
    }
}

pub(super) fn load(cli: &GuardCli) -> Checked<Overlay> {
    let mut overlay = Overlay::default();
    if !registry::is_overlay_config(&cli.config) {
        return Ok(overlay);
    }
    let path = std::path::absolute(&cli.config).map_err(|_| Invalid)?;
    let daemon = path
        .parent()
        .ok_or(Invalid)?
        .join(registry::DAEMON_DIR_NAME);
    let dir = match open_verified_dir(&daemon) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(overlay),
        Err(_) => return Err(Invalid),
    };
    let module = cli.module.as_str();
    let safety: Safety = read(&dir, "hooks_safety.json", MAX_SAFETY_BYTES)?
        .map(|doc| {
            object(&doc)?;
            serde_json::from_value(doc).map_err(|_| Invalid)
        })
        .transpose()?
        .unwrap_or_default();
    let switches = safety.enabled_by_id;
    let pre_tool = matches!(module, COMMANDS | PATHS | BRANCHES);
    if safety.master_disable_hooks
        || pre_tool && switches.get("pre_tool_safety_guard") == Some(&false)
    {
        overlay.enabled = Some(false);
        return Ok(overlay);
    }
    if let Some(state) = read(&dir, registry::TOGGLES_FILE_NAME, MAX_CONFIG_BYTES)? {
        require(state["schema_version"].as_u64() == Some(1))?;
        overlay.enabled = object(&state["hooks"])?
            .get(module)
            .map(|v| v.as_bool().ok_or(Invalid))
            .transpose()?;
    }
    overlay.enabled = switches.get(module).copied().or(overlay.enabled);
    if !pre_tool || overlay.enabled == Some(false) {
        return Ok(overlay);
    }
    if let Some(mut doc) = read(&dir, "pretool_rules.json", MAX_RULE_BYTES)? {
        let rules = doc
            .get_mut("rules")
            .and_then(Value::as_array_mut)
            .ok_or(Invalid)?;
        require(rules.len() <= MAX_RULES)?;
        for raw in rules {
            object(raw)?;
            let rule: Rule = serde_json::from_value(raw.take()).map_err(|_| Invalid)?;
            require(
                !rule.id.is_empty()
                    && rule.id.len() <= MAX_ID_BYTES
                    && rule
                        .id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                    && matches!(rule.action.as_str(), "block" | "warn" | "advisory" | "off")
                    && [&rule.patterns, &rule.protected_paths, &rule.match_tools]
                        .iter()
                        .all(|items| {
                            items.len() <= MAX_ITEMS
                                && items.iter().all(|s| {
                                    !s.trim().is_empty() && printable(s, MAX_PATTERN_CHARS)
                                })
                        }),
            )?;
            if rule.enabled
                && switches.get(&rule.id) != Some(&false)
                && matches!(rule.action.as_str(), "block" | "warn")
            {
                overlay.rules.push(rule);
            }
        }
    }
    Ok(overlay)
}

// The desktop uses slash-separated globs. **/ includes zero directory levels.
fn glob(pattern: &str) -> String {
    let mut out = String::from(r"\A");
    if !pattern.contains('/') {
        out.push_str("(?:.*/)?");
    }
    let mut chars = pattern.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '*' if chars.next_if_eq(&'*').is_some() => {
                out.push_str(if chars.next_if_eq(&'/').is_some() {
                    "(?:.*/)?"
                } else {
                    ".*"
                });
            }
            '*' => out.push_str("[^/]*"),
            '?' => out.push_str("[^/]"),
            c => out.push_str(&regex::escape(&c.to_string())),
        }
    }
    out.push_str(r"\z");
    out
}

fn compile(pattern: &str, path_glob: bool, insensitive: bool) -> Checked<Regex> {
    require(!pattern.trim().is_empty())?;
    let source = if path_glob {
        glob(&pattern.replace('\\', "/"))
    } else {
        pattern.to_owned()
    };
    RegexBuilder::new(&source)
        .case_insensitive(insensitive)
        .size_limit(MAX_REGEX_BYTES)
        .build()
        .map_err(|_| Invalid)
}

/// Validate a saved rule with the same bounded matcher used by the shim.
pub fn valid_matcher(pattern: &str, path_glob: bool) -> bool {
    printable(pattern, MAX_PATTERN_CHARS) && compile(pattern, path_glob, false).is_ok()
}

fn matches_input(raw: &str, path: bool, values: &[&str], budget: &mut usize) -> Checked<bool> {
    if values.is_empty() {
        return Ok(false);
    }
    let raw = raw.trim();
    let (pattern, is_glob) = if let Some(re) = raw.strip_prefix("re:") {
        (re.to_owned(), false)
    } else if let Some(glob) = raw.strip_prefix("glob:") {
        (glob.to_owned(), true)
    } else if path {
        (raw.to_owned(), true)
    } else {
        (regex::escape(raw), false)
    };
    let regex = compile(&pattern, is_glob, true)?;
    for value in values {
        *budget = budget
            .checked_sub(value.len().max(1))
            .ok_or(Failure::ParserBudgetExceeded)?;
        let hit = if is_glob {
            regex.is_match(&value.replace('\\', "/"))
        } else {
            regex.is_match(value)
        };
        if hit {
            return Ok(true);
        }
    }
    Ok(false)
}

fn strings<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    match value {
        Value::String(s) => out.push(s),
        Value::Array(items) => items.iter().for_each(|v| strings(v, out)),
        Value::Object(map) => map.values().for_each(|v| strings(v, out)),
        _ => {}
    }
}

pub(super) enum Verdict<'a> {
    Allow,
    Warn(&'a str),
    Block(&'a str),
}

impl Overlay {
    pub fn evaluate(&self, event: &Value) -> Checked<Verdict<'_>> {
        if self.rules.is_empty() || event["hook_event_name"] != "PreToolUse" {
            return Ok(Verdict::Allow);
        }
        let tool = event["tool_name"].as_str().ok_or(Invalid)?.trim();
        let input = &event["tool_input"];
        object(input)?;
        let mut values = Vec::new();
        strings(input, &mut values);
        let mut paths = Vec::new();
        if let Ok(p) = tool_path(tool, input) {
            paths.push(p);
        }
        if let Some(p) = input["notebook_path"].as_str() {
            paths.push(p);
        }
        let mut budget = MAX_SCAN_BYTES;
        let mut verdict = Verdict::Allow;
        for rule in &self.rules {
            if !rule
                .match_tools
                .iter()
                .any(|s| s == "*" || s.eq_ignore_ascii_case(tool))
            {
                continue;
            }
            for (patterns, subjects, path) in [
                (&rule.patterns, &values, false),
                (&rule.protected_paths, &paths, true),
            ] {
                for pattern in patterns {
                    match matches_input(pattern, path, subjects, &mut budget) {
                        Ok(true) if rule.action == "block" => return Ok(Verdict::Block(&rule.id)),
                        Ok(true) => verdict = Verdict::Warn(&rule.id),
                        Err(_) if rule.fail_closed => return Ok(Verdict::Block(&rule.id)),
                        Err(Failure::ParserBudgetExceeded) => {
                            return Err(Failure::ParserBudgetExceeded)
                        }
                        _ => {}
                    }
                }
            }
        }
        Ok(verdict)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn fixture(name: &str) -> (GuardCli, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "fw-guards-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let daemon = root.join("daemon");
        fs::create_dir(&daemon).unwrap();
        let config = root.join(registry::CANONICAL_CONFIG_FILE);
        fs::write(
            &config,
            json!({"enabled":true,"modules":{(COMMANDS):{
                "enabled":true,"rules":[{"id":"native","pattern":"publish"}]
            }}})
            .to_string(),
        )
        .unwrap();
        (
            GuardCli {
                config,
                module: COMMANDS.into(),
            },
            daemon,
        )
    }

    fn run_event(cli: &GuardCli, tool: &str, input: Value) -> String {
        let bytes = serde_json::to_vec(&json!({"hook_event_name":"PreToolUse",
            "tool_name":tool,"tool_input":input}))
        .unwrap();
        run_with_reader(cli, bytes.as_slice())
    }

    #[test]
    fn safety_switches_override_installed_guards_and_invalid_files_ask() {
        let (cli, daemon) = fixture("safety");
        let run = || run_event(&cli, "Bash", json!({"command":"publish"}));
        assert!(run().contains("deny"));
        let path = daemon.join("hooks_safety.json");
        for (master, id, enabled, allowed) in [
            (true, COMMANDS, true, true),
            (false, COMMANDS, false, true),
            (false, "pre_tool_safety_guard", false, true),
            (false, COMMANDS, true, false),
            (false, PATHS, false, false),
        ] {
            fs::write(
                &path,
                json!({"master_disable_hooks":master,"enabled_by_id":{(id):enabled}}).to_string(),
            )
            .unwrap();
            assert_eq!(run() == ALLOW, allowed);
        }
        fs::write(
            &path,
            r#"{"master_disable_hooks":true,"master_disable_hooks":false}"#,
        )
        .unwrap();
        assert!(run().contains("ask"));
        fs::write(&path, vec![b' '; MAX_SAFETY_BYTES + 1]).unwrap();
        assert!(run().contains("ask"));
        fs::write(
            &path,
            r#"{"master_disable_hooks":false,"enabled_by_id":{"guard_commands":true}}"#,
        )
        .unwrap();
        let rules = daemon.join("pretool_rules.json");
        for bad in ["[]", r#"{"rules":[],"rules":[]}"#, r#"{"rules":[false]}"#] {
            fs::write(&rules, bad).unwrap();
            assert!(run().contains("ask"));
        }
        fs::write(&rules, vec![b' '; MAX_RULE_BYTES + 1]).unwrap();
        assert!(run().contains("ask"));
        fs::remove_dir_all(daemon.parent().unwrap()).unwrap();
    }

    #[test]
    fn pretool_matches_patterns_and_normalized_paths_without_weakening_denials() {
        let (cli, daemon) = fixture("rules");
        let run = |cmd| run_event(&cli, "Bash", json!({"command":cmd}));
        assert_eq!(run("echo demo"), ALLOW);
        fs::write(daemon.join("pretool_rules.json"), json!({"rules":[
            {"id":"warn","enabled":true,"action":"warn","matchTools":["bash"],"patterns":["DEMO"]},
            {"id":"stop","enabled":true,"action":"block","matchTools":["Bash"],"patterns":[r"re:demo\s+now"]},
            {"id":"env","enabled":true,"action":"block","matchTools":["Edit"],"protectedPaths":["glob:**/.env*"]},
            {"id":"off","enabled":false,"action":"block","matchTools":["*"],"patterns":["echo"]}
        ]}).to_string()).unwrap();
        assert!(run("echo demo").contains("additionalContext"));
        assert!(run("publish demo").contains("deny"));
        assert!(run("echo Demo now").contains("deny"));
        assert_eq!(run("echo ok"), ALLOW);
        assert_eq!(run_event(&cli, "Read", json!({"file_path":".env"})), ALLOW);
        for path in [r"C:\repo\.env.local", ".env"] {
            assert!(run_event(&cli, "Edit", json!({"file_path":path})).contains("deny"));
        }
        fs::write(
            daemon.join("hooks_safety.json"),
            json!({"master_disable_hooks":false,
            "enabled_by_id":{"stop":false}})
            .to_string(),
        )
        .unwrap();
        assert!(run("echo demo now").contains("additionalContext"));
        fs::remove_dir_all(daemon.parent().unwrap()).unwrap();
    }
}
