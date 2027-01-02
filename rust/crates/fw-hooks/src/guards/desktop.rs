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

/// The daemon folder beside an installed guard config, when there is one.
fn daemon_dir(cli: &GuardCli) -> Checked<Option<VerifiedDir>> {
    if !registry::is_overlay_config(&cli.config) {
        return Ok(None);
    }
    let path = std::path::absolute(&cli.config).map_err(|_| Invalid)?;
    let daemon = path
        .parent()
        .ok_or(Invalid)?
        .join(registry::DAEMON_DIR_NAME);
    match open_verified_dir(&daemon) {
        Ok(dir) => Ok(Some(dir)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Invalid),
    }
}

/// Saved write-scan waivers. A bad store waives nothing and is reported with the findings.
pub(super) fn waivers(cli: &GuardCli) -> write_security_scan::Waivers {
    let stored = daemon_dir(cli).and_then(|dir| match dir {
        Some(dir) => read(
            &dir,
            write_security_scan::STORE_FILE_NAME,
            write_security_scan::MAX_STORE_BYTES,
        ),
        None => Ok(None),
    });
    let entries = match stored {
        Ok(None) => Some(Vec::new()),
        Ok(Some(doc)) => write_security_scan::parse_store(doc),
        Err(_) => None,
    };
    write_security_scan::Waivers {
        unavailable: entries.is_none(),
        entries: entries.unwrap_or_default(),
    }
}

pub(super) fn load(cli: &GuardCli) -> Checked<Overlay> {
    let mut overlay = Overlay::default();
    let Some(dir) = daemon_dir(cli)? else {
        return Ok(overlay);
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

// The only non-ASCII characters that ignore-case matching pairs with ASCII
// letters: long s (`s`) and the Kelvin sign (`k`).
const FOLDS_TO_ASCII: [char; 2] = ['\u{17f}', '\u{212a}'];

// Charge the scan budget for each value read, in order, until one matches.
fn any_value(
    values: &[&str],
    budget: &mut usize,
    mut hit: impl FnMut(&str) -> bool,
) -> Checked<bool> {
    for value in values {
        *budget = budget
            .checked_sub(value.len().max(1))
            .ok_or(Failure::ParserBudgetExceeded)?;
        if hit(value) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn matches_input(raw: &str, path: bool, values: &[&str], budget: &mut usize) -> Checked<bool> {
    if values.is_empty() {
        return Ok(false);
    }
    let raw = raw.trim();
    // Plain text needs no compiled regex: a substring read gives the same answer
    // unless a budgeted value contains `ſ` or `K` (the only characters outside
    // ASCII that Unicode case-folding maps onto ASCII letters).
    let literal = !path
        && !raw.is_empty()
        && raw.is_ascii()
        && !raw.starts_with("re:")
        && !raw.starts_with("glob:");
    if literal {
        let needle = raw.to_ascii_lowercase();
        let mut regex: Option<Regex> = None;
        for value in values {
            *budget = budget
                .checked_sub(value.len().max(1))
                .ok_or(Failure::ParserBudgetExceeded)?;
            let matched = if value.contains(FOLDS_TO_ASCII) {
                let re = match &regex {
                    Some(re) => re,
                    None => regex.insert(compile(&regex::escape(raw), false, true)?),
                };
                re.is_match(value)
            } else {
                value.to_ascii_lowercase().contains(&needle)
            };
            if matched {
                return Ok(true);
            }
        }
        return Ok(false);
    }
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
    any_value(values, budget, |value| {
        if is_glob {
            regex.is_match(&value.replace('\\', "/"))
        } else {
            regex.is_match(value)
        }
    })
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
        let mut tool = ToolName::from_event(event).ok_or(Invalid)?;
        tool.name = tool.name.trim();
        let input = &event["tool_input"];
        object(input)?;
        let mut values = Vec::new();
        strings(input, &mut values);
        let mut paths = Vec::new();
        if let Ok(p) = tool_path(tool.name, input) {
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
                .any(|s| {
                    s == "*" || s.eq_ignore_ascii_case(tool.name)
                        || s.eq_ignore_ascii_case(crate::event::tool_alias(tool.name))
                        || tool.matches(s)
                })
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

/// Run the configured rules, then the check of a module, so that a panic in the check keeps what a
/// rule decided. Gives a warning with the result of the check, or the final response.
pub(super) fn decide<'a>(
    module: &str,
    advisory_only: bool,
    custom: impl FnOnce() -> Checked<Verdict<'a>>,
    check: impl FnOnce() -> Checked<String>,
) -> Result<(Option<String>, Checked<String>), String> {
    let stopped = || {
        if advisory_only {
            ALLOW.to_owned()
        } else {
            ask(module)
        }
    };
    let warning = match unwinding(custom).ok_or_else(stopped)? {
        Ok(Verdict::Block(id)) => return Err(envelope(module, "deny", id, "")),
        Ok(Verdict::Warn(id)) => Some(format!("Guard warning: {id}")),
        Ok(Verdict::Allow) => None,
        Err(_) => return Err(ask(module)),
    };
    let verdict = unwinding(check).ok_or_else(stopped)?;
    Ok((warning, verdict))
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
    fn literal_reads_match_the_ignore_case_regex() {
        let values = [
            "PUBLISH now",
            "re-Publish",
            "pub lish",
            "caf\u{e9} publish",
            "a.b (x) [y]",
            "ma\u{df} \u{17f}\u{212a}",
            "\u{130}",
            "",
        ];
        for pattern in ["publish", "  Publish  ", "a.b (x)", "sk", "ss", "i", "zzz"] {
            let regex = compile(&regex::escape(pattern.trim()), false, true).unwrap();
            for value in values {
                let mut budget = MAX_SCAN_BYTES;
                assert_eq!(
                    matches_input(pattern, false, &[value], &mut budget),
                    Ok(regex.is_match(value)),
                    "{pattern:?} in {value:?}"
                );
                assert_eq!(MAX_SCAN_BYTES - budget, value.len().max(1));
            }
        }
    }

    #[test]
    fn only_long_s_and_kelvin_fold_into_ascii_letters() {
        let others: String = ('\u{80}'..=char::MAX).collect();
        let letters = compile("[a-z]", false, true).unwrap();
        let folded: Vec<_> = letters
            .find_iter(&others)
            .flat_map(|found| found.as_str().chars())
            .collect();
        assert_eq!(folded, FOLDS_TO_ASCII);
    }

    #[test]
    fn literal_reads_stop_when_the_scan_budget_ends() {
        let mut budget = 8;
        assert_eq!(
            matches_input("zzz", false, &["12345678", "9"], &mut budget),
            Err(Failure::ParserBudgetExceeded)
        );
    }

    #[test]
    fn early_literal_match_does_not_scan_remaining_values_outside_budget() {
        let tail = "x".repeat(MAX_SCAN_BYTES * 2);
        let values = ["demo", tail.as_str(), "\u{212a}"];
        let mut budget = 8;
        assert_eq!(matches_input("DEMO", false, &values, &mut budget), Ok(true));
        assert_eq!(budget, 4);
    }

    #[test]
    fn a_panic_in_the_check_keeps_what_a_rule_decided() {
        let panics = || -> Checked<String> { panic!("expected in this test") };
        let denied = decide(COMMANDS, false, || Ok(Verdict::Block("local")), panics).unwrap_err();
        assert!(denied.contains("deny") && denied.contains("local"));
        let asked = Err(ask(COMMANDS));
        assert_eq!(
            decide(COMMANDS, false, || Ok(Verdict::Allow), panics),
            asked
        );
        assert_eq!(
            decide(COMMANDS, false, || panic!("expected in this test"), panics),
            asked
        );
        let allowed = Err(ALLOW.to_owned());
        assert_eq!(
            decide(COMMANDS, true, || Ok(Verdict::Allow), panics),
            allowed
        );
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

    #[test]
    fn a_safety_warning_is_kept_beside_the_guard_decision() {
        let (cli, daemon) = fixture("merge");
        fs::write(daemon.join("pretool_rules.json"), json!({"rules":[
            {"id":"heads-up","enabled":true,"action":"warn","matchTools":["Bash"],"patterns":["demo"]}
        ]}).to_string()).unwrap();
        let output: Value =
            serde_json::from_str(&run_event(&cli, "Bash", json!({"command":"publish demo"})))
                .unwrap();
        let result = &output["hookSpecificOutput"];
        assert_eq!(result["permissionDecision"], "deny");
        assert_eq!(result["additionalContext"], "Guard warning: heads-up");
        let both = with_warning(advisory("PreToolUse", "own"), Some("safety".into()));
        let both: Value = serde_json::from_str(&both).unwrap();
        assert_eq!(both["hookSpecificOutput"]["additionalContext"], "safety\nown");
        fs::remove_dir_all(daemon.parent().unwrap()).unwrap();
    }

    #[test]
    fn write_scan_reads_waivers_and_says_when_it_did_not_scan() {
        let (mut cli, daemon) = fixture("write-scan");
        cli.module = write_security_scan::MODULE_NAME.into();
        let path = if cfg!(windows) { "C:/work/a.py" } else { "/work/a.py" };
        let write = json!({"file_path":path,"content":"eval(x)"});
        let run = |cli: &GuardCli| run_event(cli, "Write", write.clone());
        assert_eq!(run(&cli), ALLOW);
        let set = |extra: &str| {
            let doc = format!(r#"{{"enabled":true,"modules":{{"write_security_scan":{{"enabled":true{extra}}}}}}}"#);
            fs::write(&cli.config, doc).unwrap();
        };
        set("");
        assert!(run(&cli).contains("eval_injection"));
        let store = daemon.join(write_security_scan::STORE_FILE_NAME);
        fs::write(&store, json!({"schema_version":1,"waivers":[{"rule_id":"eval_injection",
            "path":path,"line":1,"line_sha256":write_security_scan::line_sha256("eval(x)"),
            "reason":"Constant input"}]}).to_string()).unwrap();
        assert_eq!(run(&cli), ALLOW);
        fs::write(&store, "{").unwrap();
        assert!(run(&cli).contains("waivers could not be read"));

        let big = vec![b' '; 2 * 1024 * 1024];
        for data in [big.as_slice(), b"{", br#"{"hook_event_name":"PreToolUse"}"#] {
            assert!(run_with_reader(&cli, data).contains("not scanned"));
        }
        set(r#","on_error":"ask""#);
        assert!(run_with_reader(&cli, b"{".as_slice()).contains("\"ask\""));
        set(r#","action":"block""#);
        assert!(run(&cli).contains("not scanned"));
        fs::remove_dir_all(daemon.parent().unwrap()).unwrap();
    }
}
