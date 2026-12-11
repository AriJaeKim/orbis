//! Authenticated management of user-level MCP registrations in local CLI configs.

use crate::{
    http::{Head, Response, SCHEMA_VERSION, error, json_response},
    storage,
};
use fw_core::json::{Limits, parse_strict};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::Permissions,
    io,
    path::{Path, PathBuf},
    sync::Mutex,
};
use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, value};

pub(crate) const COLLECTION: &str = "/v1/mcp";
pub(crate) const SERVERS: &str = "/v1/mcp/servers";
pub(crate) const SERVER_PREFIX: &str = "/v1/mcp/servers/";
pub(crate) const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_CONFIG_BYTES: usize = 4 * 1024 * 1024;
static CONFIG_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
enum Target {
    Claude,
    ClaudeSettings,
    Codex,
    Antigravity,
}

impl Target {
    const ALL: [Self; 4] = [
        Self::Claude,
        Self::ClaudeSettings,
        Self::Codex,
        Self::Antigravity,
    ];

    fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::ClaudeSettings => "claude-settings",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
        }
    }

    fn path(self, home: &Path) -> PathBuf {
        home.join(match self {
            Self::Claude => ".claude.json",
            Self::ClaudeSettings => ".claude/settings.json",
            Self::Codex => ".codex/config.toml",
            Self::Antigravity => ".gemini/config/mcp_config.json",
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Upsert {
    name: String,
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    targets: Vec<Target>,
}

#[derive(Debug, PartialEq, Eq)]
enum ConfigError {
    InvalidConfig,
    Io,
    Conflict,
    RollbackFailed,
}

impl From<io::Error> for ConfigError {
    fn from(_: io::Error) -> Self {
        Self::Io
    }
}

impl ConfigError {
    fn code(&self) -> &'static str {
        match self {
            Self::InvalidConfig => "invalid_provider_config",
            Self::Io => "provider_config_unavailable",
            Self::Conflict => "provider_config_changed",
            Self::RollbackFailed => "provider_config_rollback_failed",
        }
    }

    fn response(self) -> Response {
        error(if self == Self::Conflict { 409 } else { 503 }, self.code())
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !matches!(name, "." | "..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn distinct_targets(targets: &[Target]) -> bool {
    !targets.is_empty() && targets.iter().collect::<BTreeSet<_>>().len() == targets.len()
}

fn parse_upsert(bytes: &[u8]) -> Option<Upsert> {
    let request = parse_strict(
        bytes,
        Limits {
            max_bytes: MAX_BODY_BYTES,
            ..Limits::default()
        },
    )
    .ok()?;
    let input: Upsert = serde_json::from_value(request).ok()?;
    (valid_name(&input.name)
        && distinct_targets(&input.targets)
        && !input.command.trim().is_empty()
        && !input.command.chars().any(char::is_control)
        && input.args.iter().all(|arg| !arg.contains('\0'))
        && input.env.iter().all(|(key, value)| {
            !key.is_empty()
                && !key.contains('=')
                && !key.chars().any(char::is_control)
                && !value.contains('\0')
        }))
    .then_some(input)
}

// DELETE uses the same optional filter as GET because the daemon's DELETE requests are bodyless.
fn query_targets(query: Option<&str>) -> Option<Vec<Target>> {
    let Some(query) = query.filter(|q| !q.is_empty()) else {
        return Some(Target::ALL.to_vec());
    };
    let targets: Vec<_> = query
        .strip_prefix("targets=")?
        .split(',')
        .map(|id| Target::ALL.into_iter().find(|target| target.id() == id))
        .collect::<Option<_>>()?;
    distinct_targets(&targets).then_some(targets)
}

struct Original {
    bytes: Vec<u8>,
    permissions: Permissions,
}

fn read_config(path: &Path) -> Result<Option<Original>, ConfigError> {
    storage::verify_parent_no_reparse(path)?;
    if !storage::regular_exists_no_follow(path)? {
        return Ok(None);
    }
    let (bytes, permissions) = storage::read_with_permissions(path, MAX_CONFIG_BYTES)?;
    Ok(Some(Original { bytes, permissions }))
}

enum Config {
    Json(Map<String, Value>),
    Toml(DocumentMut),
}

impl Config {
    fn parse(target: Target, bytes: Option<&[u8]>) -> Result<Self, ConfigError> {
        if bytes.is_some_and(|bytes| bytes.starts_with(b"\xef\xbb\xbf")) {
            return Err(ConfigError::InvalidConfig);
        }
        if target == Target::Codex {
            let text = std::str::from_utf8(bytes.unwrap_or_default())
                .map_err(|_| ConfigError::InvalidConfig)?;
            return text
                .parse()
                .map(Self::Toml)
                .map_err(|_| ConfigError::InvalidConfig);
        }
        match parse_strict(bytes.unwrap_or(b"{}"), Limits::default()) {
            Ok(Value::Object(root)) => Ok(Self::Json(root)),
            _ => Err(ConfigError::InvalidConfig),
        }
    }

    fn list(&self, target: Target) -> Result<Vec<Value>, ConfigError> {
        let mut result = Vec::new();
        match self {
            Self::Json(root) => {
                if let Some(servers) = root.get("mcpServers") {
                    for (name, entry) in servers.as_object().ok_or(ConfigError::InvalidConfig)? {
                        let server = entry.as_object().ok_or(ConfigError::InvalidConfig)?;
                        let env = redact_env(
                            server
                                .get("env")
                                .and_then(Value::as_object)
                                .into_iter()
                                .flat_map(|table| table.keys().map(String::as_str)),
                        );
                        result.push(summary(target, name, server.contains_key("command"), env));
                    }
                }
            }
            Self::Toml(doc) => {
                if let Some(servers) = doc.get("mcp_servers") {
                    for (name, entry) in servers
                        .as_table_like()
                        .ok_or(ConfigError::InvalidConfig)?
                        .iter()
                    {
                        let server = entry.as_table_like().ok_or(ConfigError::InvalidConfig)?;
                        let env = redact_env(
                            server
                                .get("env")
                                .and_then(Item::as_table_like)
                                .into_iter()
                                .flat_map(|table| table.iter().map(|(key, _)| key)),
                        );
                        result.push(summary(target, name, server.get("command").is_some(), env));
                    }
                }
            }
        }
        Ok(result)
    }

    fn edit(&mut self, name: &str, upsert: Option<&Upsert>) -> Result<bool, ConfigError> {
        match self {
            Self::Json(root) => {
                if upsert.is_none() && !root.contains_key("mcpServers") {
                    return Ok(false);
                }
                let servers = root
                    .entry("mcpServers")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .ok_or(ConfigError::InvalidConfig)?;
                if let Some(input) = upsert {
                    let entry =
                        json!({"command": input.command, "args": input.args, "env": input.env});
                    if servers.get(name) == Some(&entry) {
                        return Ok(false);
                    }
                    servers.insert(name.to_owned(), entry);
                    Ok(true)
                } else {
                    Ok(servers.remove(name).is_some())
                }
            }
            Self::Toml(doc) => {
                if upsert.is_none() && doc.get("mcp_servers").is_none() {
                    return Ok(false);
                }
                let servers = doc
                    .as_table_mut()
                    .entry("mcp_servers")
                    .or_insert_with(|| Item::Table(Table::new()))
                    .as_table_like_mut()
                    .ok_or(ConfigError::InvalidConfig)?;
                if let Some(input) = upsert {
                    let mut server = InlineTable::new();
                    let args: Array = input.args.iter().map(String::as_str).collect();
                    let env: InlineTable = input
                        .env
                        .iter()
                        .map(|(key, val)| (key.as_str(), val.as_str()))
                        .collect();
                    server.insert("command", input.command.as_str().into());
                    server.insert("args", args.into());
                    server.insert("env", env.into());
                    servers.insert(name, value(server));
                    Ok(true)
                } else {
                    Ok(servers.remove(name).is_some())
                }
            }
        }
    }

    fn encode(&self) -> Result<Vec<u8>, ConfigError> {
        let mut bytes = match self {
            Self::Json(root) => {
                serde_json::to_vec_pretty(root).map_err(|_| ConfigError::InvalidConfig)?
            }
            Self::Toml(doc) => doc.to_string().into_bytes(),
        };
        if !bytes.ends_with(b"\n") {
            bytes.push(b'\n');
        }
        if bytes.len() > MAX_CONFIG_BYTES {
            return Err(ConfigError::InvalidConfig);
        }
        Ok(bytes)
    }
}

fn redact_env<'a>(keys: impl Iterator<Item = &'a str>) -> Map<String, Value> {
    keys.map(|key| (key.to_owned(), Value::from("***")))
        .collect()
}

// Commands, URLs and headers can also embed credentials. Only return inventory metadata.
fn summary(target: Target, name: &str, stdio: bool, env: Map<String, Value>) -> Value {
    json!({
        "target": target.id(),
        "name": name,
        "transport": if stdio { "stdio" } else { "remote" },
        "env": env,
    })
}

fn list(home: &Path, targets: Vec<Target>) -> Value {
    let mut servers = Vec::new();
    let mut errors = Vec::new();
    for target in targets {
        let entries = read_config(&target.path(home)).and_then(|file| {
            Config::parse(target, file.as_ref().map(|f| f.bytes.as_slice()))?.list(target)
        });
        match entries {
            Ok(entries) => servers.extend(entries),
            Err(err) => errors.push(json!({"target": target.id(), "code": err.code()})),
        }
    }
    json!({"schema_version": SCHEMA_VERSION, "servers": servers, "errors": errors})
}

struct Change {
    target: Target,
    path: PathBuf,
    before: Option<Original>,
    after: Vec<u8>,
}

impl Change {
    fn backup(&self) -> Result<(), ConfigError> {
        let parent = self.path.parent().ok_or(ConfigError::Io)?;
        storage::ensure_dir_no_reparse(parent)?;
        if let Some(original) = &self.before {
            let mut filename = self.path.file_name().ok_or(ConfigError::Io)?.to_os_string();
            filename.push(".orbis.bak");
            let backup = parent.join(filename);
            storage::regular_exists_no_follow(&backup)?;
            storage::atomic(&backup, &original.bytes, None)?;
        }
        Ok(())
    }

    fn apply(&self) -> Result<(), ConfigError> {
        let current = read_config(&self.path)?;
        if current.as_ref().map(|file| &file.bytes) != self.before.as_ref().map(|file| &file.bytes)
        {
            return Err(ConfigError::Conflict);
        }
        // If the filesystem reports a late durability error, the batch will also
        // check this file during rollback: replacement may have already occurred.
        let perms = current.map(|file| file.permissions);
        storage::atomic(&self.path, &self.after, perms)?;
        Ok(())
    }

    fn rollback(&self) -> Result<(), ConfigError> {
        let current = read_config(&self.path)?;
        if current.as_ref().map(|file| &file.bytes) != Some(&self.after) {
            // A concurrent editor owns any newer state.
            return Err(ConfigError::Conflict);
        }
        if let Some(original) = &self.before {
            storage::atomic(
                &self.path,
                &original.bytes,
                Some(original.permissions.clone()),
            )?;
        } else {
            storage::remove_if_present(&self.path)?;
            #[cfg(unix)]
            storage::sync_dir(self.path.parent().ok_or(ConfigError::Io)?)?;
        }
        Ok(())
    }
}

fn update(
    home: &Path,
    targets: &[Target],
    name: &str,
    upsert: Option<&Upsert>,
) -> Result<Value, ConfigError> {
    let mut changes = Vec::new();
    for &target in targets {
        let path = target.path(home);
        let before = read_config(&path)?;
        let mut config = Config::parse(target, before.as_ref().map(|file| file.bytes.as_slice()))?;
        if config.edit(name, upsert)? {
            let after = config.encode()?;
            if before.as_ref().is_some_and(|file| file.bytes == after) {
                continue;
            }
            changes.push(Change {
                target,
                path,
                before,
                after,
            });
        }
    }
    for change in &changes {
        change.backup()?;
    }
    apply_changes(&changes)?;
    let changed: Vec<_> = changes.iter().map(|change| change.target.id()).collect();
    Ok(json!({"schema_version": SCHEMA_VERSION, "ok": true, "name": name, "changed": changed}))
}

fn apply_changes(changes: &[Change]) -> Result<(), ConfigError> {
    for (index, change) in changes.iter().enumerate() {
        if let Err(err) = change.apply() {
            let mut rollback_failed = false;
            if err == ConfigError::Io {
                match read_config(&change.path) {
                    Ok(file) if file.as_ref().map(|file| &file.bytes) == Some(&change.after) => {
                        rollback_failed = change.rollback().is_err();
                    }
                    Ok(file) => {
                        rollback_failed = file.as_ref().map(|file| &file.bytes)
                            != change.before.as_ref().map(|file| &file.bytes);
                    }
                    Err(_) => rollback_failed = true,
                }
            }
            for applied in changes[..index].iter().rev() {
                rollback_failed |= applied.rollback().is_err();
            }
            return Err(if rollback_failed {
                ConfigError::RollbackFailed
            } else {
                err
            });
        }
    }
    Ok(())
}

pub(crate) fn respond(head: &Head<'_>, name: Option<&str>) -> Response {
    let Some(home) = std::env::home_dir().filter(|path| path.is_absolute()) else {
        return error(503, "provider_config_unavailable");
    };
    respond_in(&home, head, name)
}

fn respond_in(home: &Path, head: &Head<'_>, name: Option<&str>) -> Response {
    let _guard = CONFIG_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let result = match head.method {
        "GET" => {
            let Some(targets) = query_targets(head.query) else {
                return error(400, "invalid_mcp_targets");
            };
            return json_response(200, &list(home, targets));
        }
        "POST" => {
            if head.query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unknown_query_parameter");
            }
            let Some(input) = parse_upsert(head.body) else {
                return error(400, "invalid_mcp_server");
            };
            update(home, &input.targets, &input.name, Some(&input))
        }
        "DELETE" => {
            let Some(name) = name.filter(|name| valid_name(name)) else {
                return error(400, "invalid_mcp_server_name");
            };
            let Some(targets) = query_targets(head.query) else {
                return error(400, "invalid_mcp_targets");
            };
            update(home, &targets, name, None)
        }
        _ => unreachable!("MCP route methods are checked during preflight"),
    };
    match result {
        Ok(body) => json_response(200, &body),
        Err(err) => err.response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Home(PathBuf);

    impl Home {
        fn new() -> Self {
            Self(storage::tests::temp_root("fw-mcp-manager"))
        }

        fn write(&self, target: Target, content: &[u8]) -> PathBuf {
            let path = target.path(&self.0);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, content).unwrap();
            path
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn upsert(targets: &[Target]) -> Upsert {
        Upsert {
            name: "sample.v2".into(),
            command: "sample tool".into(),
            args: vec!["say \"hello\"".into(), "雪".into()],
            env: BTreeMap::from([("PRIVATE_VALUE".into(), "fixture-value".into())]),
            targets: targets.to_vec(),
        }
    }

    #[test]
    fn inventories_each_cli_and_omits_credentials() {
        let home = Home::new();
        home.write(Target::Claude, br#"{"mcpServers":{"sample":{"command":"fixture-value","env":{"KEY":"fixture-value"}}}}"#);
        home.write(Target::ClaudeSettings, br#"{"mcpServers":{"settings":{"url":"https://example.com/fixture-value","headers":{"Authorization":"fixture-value"}}}}"#);
        home.write(Target::Codex, b"[mcp_servers.demo]\ncommand = 'tool'\n[mcp_servers.demo.env]\nKEY = 'fixture-value'\n");
        home.write(Target::Antigravity, br#"{"mcpServers":{"remote":{"serverUrl":"https://example.com/fixture-value","env":{"KEY":"fixture-value"}}}}"#);

        let response = list(&home.0, Target::ALL.to_vec());
        assert_eq!(response["errors"], json!([]));
        assert_eq!(
            response["servers"],
            json!([
                {"target":"claude","name":"sample","transport":"stdio","env":{"KEY":"***"}},
                {"target":"claude-settings","name":"settings","transport":"remote","env":{}},
                {"target":"codex","name":"demo","transport":"stdio","env":{"KEY":"***"}},
                {"target":"antigravity","name":"remote","transport":"remote","env":{"KEY":"***"}}
            ])
        );
        assert!(!response.to_string().contains("fixture-value"));
    }

    #[test]
    fn upserts_and_removes_selected_targets_with_exact_backups() {
        let home = Home::new();
        let claude = br#"{"projects":{"example":{"mcpServers":{"nested":{"command":"keep"}}}},"mcpServers":{"other":{"command":"keep"}}}"#;
        let codex = b"# keep comment\nmodel = 'example'\nmcp_servers = { untouched = { command = 'keep' } }\n";
        let agy = br#"{"mcpServers":{"other":{"serverUrl":"https://example.com"}}}"#;
        let claude_path = home.write(Target::Claude, claude);
        let codex_path = home.write(Target::Codex, codex);
        let agy_path = home.write(Target::Antigravity, agy);

        let input = upsert(&[Target::Claude, Target::Codex, Target::Antigravity]);
        let result = update(&home.0, &input.targets, &input.name, Some(&input)).unwrap();
        assert_eq!(result["changed"], json!(["claude", "codex", "antigravity"]));
        for (file, original) in [
            (claude_path, claude.as_slice()),
            (codex_path, codex),
            (agy_path, agy),
        ] {
            let backup = file.with_file_name(format!(
                "{}.orbis.bak",
                file.file_name().unwrap().to_str().unwrap()
            ));
            assert_eq!(fs::read(backup).unwrap(), original);
            let text = fs::read_to_string(&file).unwrap();
            assert!(!text.starts_with('\u{feff}'));
            assert!(text.contains("fixture-value"));
            assert!(text.contains("雪"));
        }
        let claude_json: Value =
            serde_json::from_slice(&fs::read(Target::Claude.path(&home.0)).unwrap()).unwrap();
        assert_eq!(
            claude_json["projects"]["example"]["mcpServers"]["nested"]["command"],
            "keep"
        );
        assert_eq!(
            claude_json["mcpServers"]["sample.v2"]["args"],
            json!(input.args)
        );
        let saved_codex = fs::read_to_string(Target::Codex.path(&home.0)).unwrap();
        assert!(saved_codex.starts_with("# keep comment\nmodel = 'example'"));
        let parsed: DocumentMut = saved_codex.parse().unwrap();
        let server = &parsed["mcp_servers"]["sample.v2"];
        assert_eq!(
            server["env"]["PRIVATE_VALUE"].as_str(),
            Some("fixture-value")
        );
        assert_eq!(
            parsed["mcp_servers"]["untouched"]["command"].as_str(),
            Some("keep")
        );
        assert_eq!(
            list(&home.0, Target::ALL.to_vec())["servers"]
                .as_array()
                .unwrap()
                .len(),
            6
        );

        let selected = [Target::Codex];
        let result = update(&home.0, &selected, &input.name, None).unwrap();
        assert_eq!(result["changed"], json!(["codex"]));
        assert_eq!(
            fs::read_to_string(
                Target::Codex
                    .path(&home.0)
                    .with_file_name("config.toml.orbis.bak")
            )
            .unwrap(),
            saved_codex
        );
        assert_eq!(
            list(&home.0, selected.to_vec())["servers"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            update(&home.0, &selected, &input.name, None).unwrap()["changed"],
            json!([])
        );
    }

    #[test]
    fn creates_missing_selected_configs_only_for_upsert() {
        let home = Home::new();
        let input = upsert(&[Target::ClaudeSettings, Target::Codex]);
        assert_eq!(
            update(&home.0, &Target::ALL, &input.name, None).unwrap()["changed"],
            json!([])
        );
        assert!(!home.0.join(".codex").exists());
        update(&home.0, &input.targets, &input.name, Some(&input)).unwrap();
        assert!(Target::ClaudeSettings.path(&home.0).is_file());
        assert!(Target::Codex.path(&home.0).is_file());
        assert!(!Target::Claude.path(&home.0).exists());
        assert!(
            !Target::Codex
                .path(&home.0)
                .with_file_name("config.toml.orbis.bak")
                .exists()
        );
        assert_eq!(
            update(&home.0, &input.targets, &input.name, Some(&input)).unwrap()["changed"],
            json!([])
        );
    }

    #[test]
    fn invalid_selected_config_aborts_batch_before_writing() {
        let home = Home::new();
        let claude = home.write(Target::Claude, b"{}");
        let input = upsert(&[Target::Claude, Target::Codex]);
        for bad in [
            b"\xef\xbb\xbfmcp_servers = {}".as_slice(),
            b"\xff",
            b"[mcp_servers",
            b"mcp_servers = 0",
        ] {
            let codex = home.write(Target::Codex, bad);
            assert_eq!(
                update(&home.0, &input.targets, &input.name, Some(&input)).unwrap_err(),
                ConfigError::InvalidConfig
            );
            assert_eq!(fs::read(codex).unwrap(), bad);
            assert_eq!(fs::read(&claude).unwrap(), b"{}");
            assert!(!home.0.join(".claude.json.orbis.bak").exists());
        }
        let agy = home.write(
            Target::Antigravity,
            br#"{"mcpServers": {}, "mcpServers": {"x": {}}}"#,
        );
        assert_eq!(
            list(&home.0, vec![Target::Antigravity])["errors"][0]["code"],
            "invalid_provider_config"
        );
        assert!(agy.is_file());
    }

    #[test]
    fn rolls_back_an_earlier_write_if_a_later_config_changed() {
        let home = Home::new();
        let claude = home.write(Target::Claude, b"{}");
        let codex = home.write(Target::Codex, b"# original");
        let changes = [
            Change {
                target: Target::Claude,
                before: read_config(&claude).unwrap(),
                path: claude.clone(),
                after: b"{\"mcpServers\":{}}".to_vec(),
            },
            Change {
                target: Target::Codex,
                before: read_config(&codex).unwrap(),
                path: codex.clone(),
                after: b"mcp_servers = {}".to_vec(),
            },
        ];
        fs::write(&codex, b"# external edit").unwrap();
        assert_eq!(apply_changes(&changes), Err(ConfigError::Conflict));
        assert_eq!(fs::read(claude).unwrap(), b"{}");
        assert_eq!(fs::read(codex).unwrap(), b"# external edit");
    }

    #[test]
    fn refuses_redirected_provider_directory() {
        let fixture = storage::tests::RedirectFixture::new("fw-mcp-manager-redirect");
        let link = fixture.root.join(".codex");
        storage::tests::create_dir_redirect(&link, &fixture.target).unwrap();
        let input = upsert(&[Target::Codex]);
        let result = update(&fixture.root, &input.targets, &input.name, Some(&input));
        storage::tests::remove_dir_redirect(&link);
        assert_eq!(result.unwrap_err(), ConfigError::Io);
        assert!(!fixture.target.join("config.toml").exists());
    }

    #[test]
    fn rejects_unsafe_names_duplicate_fields_and_invalid_targets() {
        for name in [
            ".",
            "..",
            "../sample",
            r"..\sample",
            "x y",
            "á",
            "%2e%2e",
            "sample\n",
        ] {
            let input = json!({"name":name,"command":"test","targets":["claude"]});
            assert!(parse_upsert(input.to_string().as_bytes()).is_none());
        }
        assert!(valid_name(&"a".repeat(64)));
        assert!(!valid_name(&"a".repeat(65)));
        assert!(
            parse_upsert(br#"{"name":"a","name":"b","command":"test","targets":["claude"]}"#)
                .is_none()
        );
        assert!(
            parse_upsert(br#"{"name":"a","command":"test","targets":["claude","claude"]}"#)
                .is_none()
        );
        assert!(
            parse_upsert(
                br#"{"name":"a","command":"test","targets":["claude"],"env":{"A=B":"fixture"}}"#
            )
            .is_none()
        );
        assert!(parse_upsert(br#"{"name":"a","command":"test","targets":["../codex"]}"#).is_none());
        assert_eq!(query_targets(None).unwrap().len(), 4);
        assert!(query_targets(Some("targets=codex,antigravity")).is_some());
        assert!(query_targets(Some("targets=codex&all=true")).is_none());
    }
}
