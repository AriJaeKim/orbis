use super::*;
use crate::storage::tests::{RedirectGuard, TempDir};
use serde_json::json;

mod sweep_tests;

const CODEX: &[u8] =
    br#"{"auth_mode":"chatgpt","tokens":{"access_token":"fixture","id_token":"identity"}}"#;

fn put(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn find(home: &Path, program: &str) -> Option<Auth> {
    resolve(home, program, &Default::default(), |_| false)
}

fn setting(cmd: &Command, name: &str) -> Option<PathBuf> {
    cmd.get_envs()
        .find(|(key, _)| *key == name)?
        .1
        .map(PathBuf::from)
}

#[test]
fn missing_profiles_and_empty_tokens_leave_standalone_unchanged() {
    let tmp = TempDir::new("t3-absent");
    let home = tmp.path();
    for program in ["agy", "codex", "claude", "codex_api", "bonsai"] {
        assert!(find(home, program).is_none());
    }
    put(&home.join(".gemini/antigravity-cli").join(AGY_TOKEN), b"");
    put(
        &home
            .join(".t3/userdata/providers/antigravity/one/antigravity-acp")
            .join(AGY_TOKEN),
        b"",
    );
    assert!(find(home, "agy").is_none());
    assert!(find(Path::new("relative"), "codex").is_none());
    assert!(find(&home.join("../escape"), "agy").is_none());
}

#[test]
fn legacy_usage_home_yields_to_standalone_then_agy_and_explicit_settings() {
    let tmp = TempDir::new("t3-legacy");
    let home = tmp.path();
    let legacy = home.join(".t3/userdata/providers/antigravity/acct1/usage-home");
    let source = legacy.join(AGY_DIR).join(AGY_TOKEN);
    put(&source, b"legacy");
    assert!(find(home, "agy").is_none());
    cache(home, "acct1", "wrong", "oauth", true);
    assert!(find(home, "agy").is_none());
    cache(home, "acct1", "acct1", "oauth", false);
    assert!(find(home, "agy").is_none());
    cache(home, "acct1", "acct1", "apiKey", true);
    assert!(find(home, "agy").is_none());
    cache(home, "acct1", "acct1", "oauth", true);
    assert!(matches!(find(home,"agy"), Some(Auth::T3 {source: s,..}) if s == source));
    put(&home.join(AGY_DIR).join(AGY_TOKEN), b"user");
    let agy = home.join(".agy");
    put(&agy.join(AGY_DIR).join(AGY_TOKEN), b"");
    assert!(matches!(find(home,"agy"), Some(Auth::StandaloneAgy(p)) if p == home));
    put(&agy.join(AGY_DIR).join(AGY_TOKEN), b"agy");
    assert!(matches!(find(home,"agy"), Some(Auth::StandaloneAgy(p)) if p == agy));
    for key in [
        "GEMINI_HOME",
        "ANTIGRAVITY_APP_DATA_DIR",
        "AGY_CONFIG_DIR",
        "AGY_HOME",
    ] {
        let mut cmd = Command::new("agy");
        let auth = resolve(home, "agy", &Default::default(), |k| k == key).unwrap();
        assert!(auth.configure(&mut cmd).unwrap().is_none());
        assert_eq!(cmd.get_envs().count(), 0);
    }
}

#[test]
fn acp_hash_and_unified_marker_use_private_cli_layout_and_cleanup() {
    let tmp = TempDir::new("t3-acp");
    let home = tmp.path();
    let hash = hex::encode(Sha256::digest(b"antigravity"));
    let dir = home
        .join(".t3/userdata/providers/antigravity")
        .join(hash)
        .join("antigravity-acp");
    let token = dir.join(AGY_TOKEN);
    put(&token, b"original");
    put(
        &home.join(".t3/caches/antigravity.json"),
        json!({
            "enabled":true,"installed":true,"status":"ready","instanceId":"antigravity",
            "auth":{"status":"authenticated"}
        })
        .to_string()
        .as_bytes(),
    );
    for unified in [false, true] {
        let name = if unified {
            "antigravity-oauth-token-unified"
        } else {
            AGY_TOKEN
        };
        if unified {
            put(&dir.join(name), b"original");
            put(&dir.join("antigravity-oauth-token-unified-session"), b"");
        }
        if unified {
            put(&home.join(AGY_DIR).join("settings.json"), json!({
                "enableTerminalSandbox":true, "trustedWorkspaces":[home, "relative", 9],
                "agentMode":"plan", "token":"secret", "env":{"KEY":"secret"}
            }).to_string().as_bytes());
        }
        let mut cmd = Command::new("agy");
        let guard = find(home, "gemini")
            .unwrap()
            .configure(&mut cmd)
            .unwrap()
            .unwrap();
        let root = guard.path().to_owned();
        assert!(!root.starts_with(home.join(".t3")));
        assert_eq!(setting(&cmd, "HOME"), Some(root.clone()));
        assert_eq!(setting(&cmd, "USERPROFILE"), Some(root.clone()));
        assert_eq!(setting(&cmd, "GEMINI_HOME"), Some(root.join(".gemini")));
        assert_eq!(
            setting(&cmd, "ANTIGRAVITY_APP_DATA_DIR"),
            Some(root.join(AGY_DIR))
        );
        assert_eq!(
            setting(&cmd, "AGY_CLI_FORCE_FILE_TOKEN_STORAGE"),
            Some("1".into())
        );
        let settings: serde_json::Value = serde_json::from_slice(
            &fs::read(root.join(AGY_DIR).join("settings.json")).unwrap()
        ).unwrap();
        assert_eq!(settings, if unified {
            json!({"enableTerminalSandbox":false,"trustedWorkspaces":[home],"agentMode":"plan"})
        } else {
            json!({"enableTerminalSandbox":false,"trustedWorkspaces":[]})
        });
        let staged = root.join(AGY_DIR).join(name);
        assert_eq!(fs::read(&staged).unwrap(), b"original");
        assert_eq!(
            root.join(AGY_DIR)
                .join("antigravity-oauth-token-unified-session")
                .exists(),
            unified
        );
        fs::write(staged, b"rotated").unwrap();
        assert_eq!(fs::read(dir.join(name)).unwrap(), b"original");
        drop(guard);
        assert!(!root.exists());
    }
}

#[test]
fn codex_and_claude_stage_only_the_selected_subscription() {
    let tmp = TempDir::new("t3-subscriptions");
    let home = tmp.path();
    for (program, family, key, file, bytes) in [
        ("codex", "codex", "CODEX_HOME", "auth.json", CODEX),
        (
            "claude",
            "claudeAgent",
            "CLAUDE_CONFIG_DIR",
            ".credentials.json",
            br#"{"claudeAiOauth":{"accessToken":"fixture"}}"#,
        ),
    ] {
        let dir = home.join(".t3/userdata/providers").join(family).join("one");
        cache(home, "one", "one", "subscription", true);
        let mut original: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        let section = if program == "codex" {
            "tokens"
        } else {
            "claudeAiOauth"
        };
        original[section]["id_token"] = json!("identity");
        original[section]["refresh_token"] = json!("single-use");
        original[section]["refreshToken"] = json!("single-use");
        original["refresh_token"] = json!("single-use");
        let original = serde_json::to_vec(&original).unwrap();
        put(&dir.join(file), &original);
        put(&dir.join("config.toml"), b"ignored");
        let mut cmd = Command::new(program);
        let guard = find(home, program)
            .unwrap()
            .configure(&mut cmd)
            .unwrap()
            .unwrap();
        assert_eq!(setting(&cmd, key).as_deref(), Some(guard.path()));
        assert_eq!(cmd.get_envs().count(), 3);
        for var in ["HOME", "USERPROFILE"] {
            assert_eq!(setting(&cmd, var).as_deref(), Some(guard.path()));
        }
        let staged = fs::read_to_string(guard.path().join(file)).unwrap();
        assert!(!staged.contains("single-use"));
        let staged: serde_json::Value = serde_json::from_str(&staged).unwrap();
        let mut expected: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        if program == "codex" {
            assert_eq!(staged["tokens"]["id_token"], "identity");
            assert_eq!(staged["tokens"]["refresh_token"], "");
            expected["tokens"]["refresh_token"] = json!("");
        }
        assert_eq!(staged, expected);
        assert_eq!(fs::read(dir.join(file)).unwrap(), original);
        assert!(!guard.path().join("config.toml").exists());
        assert!(resolve(home, program, &Default::default(), |k| k == key).is_none());
        let standalone = home.join(format!(".{program}")).join(file);
        put(&standalone, bytes);
        assert!(find(home, program).is_none());
    }
}

#[test]
fn refuse_ambiguous_wrong_disabled_or_api_instances() {
    let tmp = TempDir::new("t3-instances");
    let home = tmp.path();
    let dir = home.join(".t3/userdata/providers/codex");
    put(&dir.join("codex_2/auth.json"), CODEX);
    assert!(find(home, "codex").is_none());
    for id in ["one", "two"] {
        put(&dir.join(id).join("auth.json"), CODEX);
    }
    assert!(find(home, "codex").is_none());
    for id in ["../one", "bad:stream"] {
        assert!(T3QuotaConfig::from_config(&json!({
            "t3_provider_instance_ids": {"codex": id}
        })).is_err());
    }
    // Keep the resolver check independent of the stricter configuration parser.
    let select = |id: &str| {
        let mut q = T3QuotaConfig::default();
        q.provider_instance_ids.insert("codex".into(), id.into());
        resolve(home, "codex", &q, |_| false)
    };
    for id in ["../one", "bad:stream", "CON", "missing", "codex_2"] {
        assert!(select(id).is_none());
    }
    let source = dir.join("two/auth.json");
    assert!(matches!(select("two"),Some(Auth::T3 {source: s,..}) if s == source));
    put(
        &source,
        br#"{"OPENAI_API_KEY":"fixture","tokens":{"access_token":"fixture"}}"#,
    );
    assert!(select("two").unwrap().stage(None, SkillIndexProfile::Global).is_err());
    put(
        &home.join(".t3/caches/two.json"),
        br#"{"instanceId":"two","enabled":false}"#,
    );
    assert!(select("two").is_none());
    assert!(
        resolve(home, "codex", &Default::default(), |key| key
            == "OPENAI_API_KEY")
        .is_none()
    );
}

#[test]
fn reject_redirected_ancestors_instances_nested_dirs_and_replaced_files() {
    let tmp = TempDir::new("t3-redirect");
    let home = tmp.path();
    let target = TempDir::new("t3-external");
    let rel = Path::new(".t3/userdata/providers/antigravity/antigravity/antigravity-acp");
    for parent in rel
        .ancestors()
        .filter(|p| !p.as_os_str().is_empty())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        let link: PathBuf = home.join(parent).components().collect();
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        put(
            &target
                .path()
                .join(rel.strip_prefix(parent).unwrap())
                .join(AGY_TOKEN),
            b"external",
        );
        let _redirect = RedirectGuard::new(link, target.path());
        assert!(find(home, "agy").is_none());
    }
    let source = home.join(rel).join(AGY_TOKEN);
    put(&source, b"fixture");
    let auth = find(home, "agy").unwrap();
    fs::remove_file(&source).unwrap();
    fs::hard_link(target.path().join(AGY_TOKEN), &source).unwrap();
    assert!(auth.stage(None, SkillIndexProfile::Global).is_err());
    #[cfg(unix)]
    {
        fs::remove_file(&source).unwrap();
        std::os::unix::fs::symlink(target.path().join(AGY_TOKEN), &source).unwrap();
        assert!(find(home, "agy").is_none());
        assert!(auth.stage(None, SkillIndexProfile::Global).is_err());
    }
}

#[test]
fn cache_must_match_and_must_not_redirect() {
    use crate::model_catalog_routes::{LocalProbe, ModelCatalogProbe};
    let tmp = TempDir::new("t3-cache");
    let home = tmp.path();
    let t3 = home.join(".t3");
    let cache = t3.join("caches");
    let external = TempDir::new("t3-cache-external");
    let probe = LocalProbe::new(t3.clone(), home.join(".codex"));
    put(&t3.join("userdata/providers/codex/codex/auth.json"), CODEX);
    let mut record = json!({"instanceId":"codex","enabled":true,"installed":true,
        "status":"ready","auth":{"status":"authenticated"},"checkedAt":"2026-12-07T10:00:00Z",
        "models":[{"slug":"gpt-test"}]});
    put(
        &external.path().join("codex.json"),
        record.to_string().as_bytes(),
    );
    {
        let _redirect = RedirectGuard::new(cache.clone(), external.path());
        assert!(find(home, "codex").is_none());
        assert!(probe.discover("codex", false).is_none());
    }
    for id in ["another", "codex"] {
        record["instanceId"] = json!(id);
        put(&cache.join("codex.json"), record.to_string().as_bytes());
        assert_eq!(find(home, "codex").is_some(), id == "codex");
        assert_eq!(probe.discover("codex", false).is_some(), id == "codex");
    }
}

#[test]
fn synthetic_child_receives_only_the_private_home() {
    const CHILD: &str = "FW_TEST_T3_PRIVATE_CHILD";
    if env::var_os(CHILD).is_some() {
        let home = PathBuf::from(env::var_os("USERPROFILE").unwrap());
        assert_eq!(env::var_os("HOME").as_deref(), Some(home.as_os_str()));
        assert!(
            home.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".orbis-cli-")
        );
        let token = home.join(AGY_DIR).join(AGY_TOKEN);
        assert_eq!(fs::read(&token).unwrap(), b"synthetic");
        fs::write(token, b"changed").unwrap();
        return;
    }
    let tmp = TempDir::new("t3-child");
    let source = tmp
        .path()
        .join(".t3/userdata/providers/antigravity/antigravity/antigravity-acp")
        .join(AGY_TOKEN);
    put(&source, b"synthetic");
    let mut cmd = Command::new(env::current_exe().unwrap());
    cmd.args([
        "--exact",
        "t3_provider::tests::synthetic_child_receives_only_the_private_home",
    ])
    .env(CHILD, "1");
    let guard = find(tmp.path(), "agy")
        .unwrap()
        .configure(&mut cmd)
        .unwrap()
        .unwrap();
    let mut child = fw_meters::ChildGuard::spawn_in_tree(&mut cmd).unwrap();
    loop {
        if let Some(status) = child.try_wait_exited().unwrap() {
            assert!(status.success());
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    child.kill_and_wait();
    assert_eq!(
        fs::read(guard.path().join(AGY_DIR).join(AGY_TOKEN)).unwrap(),
        b"changed"
    );
    assert_eq!(fs::read(source).unwrap(), b"synthetic");
}

fn cache(home: &Path, name: &str, id: &str, kind: &str, enabled: bool) {
    put(
        &home.join(".t3/caches").join(format!("{name}.json")),
        json!({"instanceId":id,"enabled":enabled,"installed":true,
            "status":"ready","auth":{"status":"authenticated","type":kind}})
        .to_string()
        .as_bytes(),
    );
}

#[test]
fn cache_auth_types_are_provider_specific() {
    let tmp = TempDir::new("t3-types");
    let path = tmp.path().join(".t3/caches/one.json");
    for (kind, allowed) in [
        ("oauth-personal", "gemini"),
        ("OAuth-Business", "gemini"),
        ("Claude Team", "claude"),
        ("claude.ai", "claude"),
        ("ChatGPT", "codex"),
        ("apiKey", ""),
        ("customEndpoint", ""),
        ("agent-platform", ""),
        ("unknown", ""),
    ] {
        cache(tmp.path(), "one", "one", kind, true);
        for provider in ["gemini", "claude", "codex"] {
            assert_eq!(
                eligible_cache(provider, &path, "one"),
                provider == allowed,
                "{kind} {provider}"
            );
        }
    }
}

#[test]
fn only_subscriptions_are_ready_for_probes_and_staging() {
    let tmp = TempDir::new("t3-eligibility");
    let home = tmp.path();
    let file = home.join(".t3/userdata/providers/codex/codex/auth.json");
    put(&file, CODEX);
    for kind in ["apiKey", "customEndpoint", "unknown"] {
        cache(home, "codex", "codex", kind, true);
        assert!(find(home, "codex").is_none());
    }
    cache(home, "codex", "codex", "oauth", true);
    let auth = find(home, "codex").unwrap();
    assert!(auth.oauth_ready());
    for bytes in [
        br#"{"auth_mode":"apikey","tokens":{"access_token":"a","id_token":"id"}}"#.as_slice(),
        br#"{"OPENAI_API_KEY":"a","tokens":{"access_token":"a","id_token":"id"}}"#,
        br#"{"tokens":{"access_token":"","id_token":"id"}}"#,
        br#"{"tokens":{"access_token":"a"}}"#,
        br#"{"tokens":{"access_token":"a","id_token":" "}}"#,
        b"invalid",
    ] {
        put(&file, bytes);
        assert!(!auth.oauth_ready());
        assert!(auth.stage(None, SkillIndexProfile::Global).is_err());
    }
}

#[test]
fn explicit_homes_cannot_target_t3_even_when_bridging_is_disabled() {
    let tmp = TempDir::new("t3-env");
    let home = tmp.path();
    let protected = home.join(".t3").join("userdata");
    fs::create_dir_all(&protected).unwrap();
    let link = home.join("alias");
    let _redirect = RedirectGuard::new(link.clone(), &protected);
    for (program, key) in [
        ("codex", "CODEX_HOME"),
        ("claude", "CLAUDE_CONFIG_DIR"),
        ("agy", "GEMINI_HOME"),
        ("agy", "AGY_HOME"),
        ("agy", "AGY_CONFIG_DIR"),
        ("gemini", "ANTIGRAVITY_APP_DATA_DIR"),
    ] {
        let check = |dir: &Path| {
            environment::checked(Some(home), program, None, |name| {
                (name == key).then(|| dir.as_os_str().to_owned())
            })
        };
        for dir in [
            &protected,
            &protected.join("providers/new"),
            &link.join("missing"),
            &home.join(".t3/../.t3/userdata"),
            &home.join(".T3/USERDATA/sub"),
        ] {
            assert!(check(dir).is_err(), "{key}");
        }
        assert!(check(&home.join(".t3/userdata-backup")).is_ok());
        assert!(check(&home.join("own-profile")).is_ok());
    }
}

#[test]
fn empty_settings_and_filtered_credentials_do_not_suppress_staging() {
    use crate::{runner::AgentProvider, subprocess_runner::build_child_env};
    let tmp = TempDir::new("t3-filter");
    let home = tmp.path();
    for (provider, program, file, stripped) in [
        (
            AgentProvider::Codex,
            "codex",
            "codex/codex/auth.json",
            "CODEX_API_KEY",
        ),
        (
            AgentProvider::Claude,
            "claude",
            "claudeAgent/claudeAgent/.credentials.json",
            "CLAUDE_CODE_OAUTH_TOKEN",
        ),
        (
            AgentProvider::Agy,
            "agy",
            "antigravity/antigravity/antigravity-acp/antigravity-oauth-token",
            "GOOGLE_APPLICATION_CREDENTIALS",
        ),
    ] {
        put(&home.join(".t3/userdata/providers").join(file), CODEX);
        let quota = Default::default();
        let check = |lookup: fn(&str) -> Option<std::ffi::OsString>| {
            environment::checked(Some(home), program, Some(&quota), lookup).unwrap()
        };
        assert!(matches!(
            check(|_| Some(Default::default())),
            Some(Auth::T3 { .. })
        ));
        let parent = |k: &str| (k == stripped).then(|| "fixture".into());
        assert!(
            environment::checked(Some(home), program, Some(&quota), parent)
                .unwrap()
                .is_none()
        );
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .envs(build_child_env(provider, &Default::default(), parent));
        assert!(matches!(
            environment::delegate_auth(Some(home), &cmd, program, Some(&quota)).unwrap(),
            Some(Auth::T3 { .. })
        ));
        assert!(
            environment::delegate_auth(Some(home), &cmd, program, None)
                .unwrap()
                .is_none()
        );
    }
}

#[test]
fn startup_sweep_preserves_active_unrelated_and_redirected_directories() {
    let tmp = TempDir::new("t3-sweep");
    let home = tmp.path();
    let active = PrivateHome::create(home, "codex").unwrap();
    let lock = active.path().with_extension("lock");
    assert!(storage::is_locked(&lock).unwrap());
    assert_eq!(fs::read_dir(active.path()).unwrap().count(), 0);
    put(&active.path().join("auth.json"), CODEX);
    let parent = active.path().parent().unwrap();
    let stale = parent.join(format!(".orbis-cli-{}", storage::nonce().unwrap()));
    put(&stale.join("auth.json"), CODEX);
    let other = parent.join(".orbis-cli-unrelated");
    put(&other.join("keep"), b"unrelated");
    let _link = RedirectGuard::new(
        parent.join(format!(".orbis-cli-{}", storage::nonce().unwrap())),
        &other,
    );
    sweep_stale(home);
    assert!(active.path().join("auth.json").exists());
    assert!(!stale.exists());
    assert!(!stale.with_extension("lock").exists());
    assert!(other.join("keep").exists());
    let root = active.path().to_owned();
    drop(active);
    assert!(!lock.exists());
    assert!(!root.exists());
}

#[cfg(windows)]
#[test]
fn locked_log_does_not_keep_tokens_and_startup_can_retry_cleanup() {
    use std::os::windows::fs::OpenOptionsExt;
    let tmp = TempDir::new("t3-lock");
    let guard = PrivateHome::create(tmp.path(), "codex").unwrap();
    let root = guard.path().to_owned();
    put(&root.join("auth.json"), CODEX);
    let log = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .share_mode(0)
        .open(root.join("log"))
        .unwrap();
    drop(guard);
    assert!(root.exists());
    assert!(!root.join("auth.json").exists());
    drop(log);
    sweep_stale(tmp.path());
    assert!(!root.exists());
}

#[test]
fn malformed_mapping_keeps_standalone_delegate_available() {
    let parsed = crate::runtime::DelegateRunnerConfig::from_config(&json!({
        "delegate_runner":{"enabled":true}, "t3_provider_instance_ids":{"codex":""}
    }))
    .unwrap();
    assert!(parsed.enabled);
    assert!(parsed.runner.t3_quota.is_none());
}

#[cfg(windows)]
#[test]
fn drop_retries_a_transient_token_lock() {
    use std::os::windows::fs::OpenOptionsExt;
    let tmp = TempDir::new("t3-token-lock");
    let guard = PrivateHome::create(tmp.path(), "codex").unwrap();
    let root = guard.path().to_owned();
    let token = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .share_mode(0)
        .open(root.join("auth.json"))
        .unwrap();
    let unlock = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(60));
        drop(token);
    });
    drop(guard);
    unlock.join().unwrap();
    assert!(!root.exists());
}

#[test]
fn stages_enabled_user_mcp_servers_into_private_homes_and_omits_disabled() {
    let tmp = TempDir::new("t3-mcp-stage");
    let home = tmp.path();
    let state = home.join("fw/daemon");
    let _scope = crate::shared_skills::bind_state_dir(home, &state).unwrap();
    let repo = home.join("project");
    let local_skills = repo.join(".agents/skills");
    put(&local_skills.join("repo-check/SKILL.md"),
        b"---\nname: repo-check\ndescription: Local checks\n---\nRead the instructions.\n");
    let skills = json!({
        "skills": [{
            "id": "local", "name": "repo-check", "path": "skills/repo-check/SKILL.md",
            "triggerDescription": "Local checks", "enabled": true
        }, {
            "id": "only", "name": "only", "path": "skills/only/SKILL.md",
            "triggerDescription": "[Repo:project] Check project", "enabled": true
        }, {
            "id": "release", "name": "release", "path": ".agents/skills/release/SKILL.md",
            "triggerDescription": "Check releases", "enabled": true
        }],
        "instructions": {"release": "Read the checklist.", "only": "Read the project notes."}
    });
    let mut settings =
        crate::shared_skills::parse_for_put(skills.to_string().as_bytes()).unwrap();
    crate::shared_skills::verify_before_save(&[local_skills], &mut settings, None).unwrap();
    crate::shared_skills::save(&state, &settings).unwrap();
    put(
        &home.join(".claude.json"),
        br#"{"mcpServers":{"active-srv":{"command":"npx","args":["-y","srv"]},"paused-srv":{"command":"npx","disabled":true}},"unrelated":"skip"}"#,
    );
    put(
        &home.join(".codex/config.toml"),
        b"model = 'skip'\n[mcp_servers.active-srv]\ncommand = 'npx'\n[mcp_servers.paused-srv]\ncommand = 'npx'\nenabled = false\n",
    );
    put(
        &home.join(".gemini/config/mcp_config.json"),
        br#"{"mcpServers":{"active-srv":{"serverUrl":"https://mcp.example.com/v1"},"paused-srv":{"serverUrl":"https://paused.example.com","disabled":true}}}"#,
    );

    let claude_dir = home.join(".t3/userdata/providers/claudeAgent/one");
    cache(home, "one", "one", "subscription", true);
    put(
        &claude_dir.join(".credentials.json"),
        br#"{"claudeAiOauth":{"accessToken":"fixture"}}"#,
    );
    let mut claude_cmd = Command::new("claude");
    let claude_guard = find(home, "claude")
        .unwrap()
        .configure(&mut claude_cmd)
        .unwrap()
        .unwrap();
    let claude_staged = fs::read_to_string(claude_guard.path().join(".claude.json")).unwrap();
    assert!(claude_staged.contains("active-srv"));
    assert!(!claude_staged.contains("paused-srv"));
    assert!(!claude_staged.contains("unrelated"));
    assert!(claude_guard.path().join("skills/release/SKILL.md").is_file());
    assert!(!claude_guard.path().join("skills/only").exists());
    assert!(!claude_guard.path().join("skills/repo-check").exists());
    drop(claude_guard);

    let codex_dir = home.join(".t3/userdata/providers/codex/one");
    put(&codex_dir.join("auth.json"), CODEX);
    let mut codex_cmd = Command::new("codex");
    codex_cmd.current_dir(&repo);
    let codex_guard = find(home, "codex")
        .unwrap()
        .configure_profile(&mut codex_cmd, SkillIndexProfile::Worker)
        .unwrap()
        .unwrap();
    let codex_staged = fs::read_to_string(codex_guard.path().join("config.toml")).unwrap();
    assert!(codex_staged.contains("active-srv"));
    assert!(!codex_staged.contains("paused-srv"));
    assert!(!codex_staged.contains("model"));
    assert!(codex_guard.path().join("skills/release/SKILL.md").is_file());
    let index = fs::read_to_string(codex_guard.path().join("skills/SKILL_INDEX.md")).unwrap();
    assert!(index.contains("profile: worker, repo: project"));
    assert!(index.contains("repo-check") && index.contains("only"));
    assert!(codex_guard.path().join("skills/only/SKILL.md").is_file());
    assert!(codex_guard.path().join("skills/repo-check/SKILL.md").is_file());
    drop(codex_guard);

    let agy_dir = home.join(".t3/userdata/providers/antigravity/antigravity/antigravity-acp");
    cache(home, "antigravity", "antigravity", "oauth", true);
    put(&agy_dir.join(AGY_TOKEN), b"token");
    let mut agy_cmd = Command::new("agy");
    let agy_guard = find(home, "agy")
        .unwrap()
        .configure(&mut agy_cmd)
        .unwrap()
        .unwrap();
    let agy_staged =
        fs::read_to_string(agy_guard.path().join(".gemini/config/mcp_config.json")).unwrap();
    assert!(agy_staged.contains("active-srv"));
    assert!(!agy_staged.contains("paused-srv"));
    assert!(agy_guard.path().join(".gemini/skills/release/SKILL.md").is_file());
    assert!(agy_guard.path().join(".gemini/skills/SKILL_INDEX.md").is_file());
    assert!(!agy_guard.path().join(".gemini/config/skills/release/SKILL.md").exists());
    assert!(!agy_guard.path().join(".agents/skills/release/SKILL.md").exists());
    drop(agy_guard);

    // Quota-only probes stage credentials without copying MCP configs or user skills.
    let codex_quota = find(home, "codex").unwrap().stage_auth_only().unwrap();
    assert!(codex_quota.path().join("auth.json").is_file());
    assert!(!codex_quota.path().join("config.toml").exists());
    assert!(!codex_quota.path().join("skills").exists());
    drop(codex_quota);

    let mut agy_quota_cmd = Command::new("agy");
    let agy_quota = find(home, "agy")
        .unwrap()
        .configure_auth_only(&mut agy_quota_cmd)
        .unwrap()
        .unwrap();
    assert!(agy_quota.path().join(AGY_DIR).join(AGY_TOKEN).is_file());
    assert!(!agy_quota.path().join(".gemini/config/mcp_config.json").exists());
    assert!(!agy_quota.path().join(".gemini/skills").exists());
    drop(agy_quota);
}
