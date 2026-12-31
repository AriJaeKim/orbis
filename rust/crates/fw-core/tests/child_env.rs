//! Real children, started from a parent whose environment holds credentials.
use fw_core::child_env::{self, BASELINE_ENV_VARS, Child};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const ROLE: &str = "CHILD_ENV_TEST_ROLE";
const MARK: &str = "child-env:";

fn rerun(mut cmd: Command, test: &str, role: &str) -> String {
    let out = cmd
        .args(["--exact", &format!("child_env::{test}"), "--nocapture", "--test-threads=1"])
        .env(ROLE, role)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("test result: ok. 1 passed"), "missing child test: {stdout}");
    stdout
}

/// Seeded parent -> scrubbed child -> the child's environment by upper-case name.
fn inherited_by(child: &str) -> BTreeMap<String, String> {
    let mut parent = Command::new(std::env::current_exe().unwrap());
    parent.envs([
        ("FW_DAEMON_TOKEN", "daemon"),
        ("FW_DELEGATION_PEER_TOKEN_LAPTOP", "daemon"),
        ("SESSION_SECRET", "session"),
        ("ANTHROPIC_API_KEY", "anthropic"),
        ("OPENAI_API_KEY", "openai"),
        ("GEMINI_API_KEY", "gemini"),
        ("GH_TOKEN", "github"),
        ("DATABASE_URL", "postgres://user:hunter2@db.example/app"),
        ("FW_DAEMON_DIR", "state"),
        ("NOTIFY_SOCKET", "/run/systemd/notify"),
        ("WATCHDOG_USEC", "30000000"),
        ("WATCHDOG_PID", "1234"),
    ]);
    rerun(parent, "scrubbed_children_lose_credentials_and_keep_the_runtime", child)
        .lines()
        .filter_map(|line| line.split_once(MARK)?.1.split_once('='))
        .map(|(k, v)| (k.to_ascii_uppercase(), v.to_owned()))
        .collect()
}

#[test]
fn scrubbed_children_lose_credentials_and_keep_the_runtime() {
    const NAME: &str = "scrubbed_children_lose_credentials_and_keep_the_runtime";
    match std::env::var(ROLE).as_deref() {
        Ok("dump") => {
            for (k, v) in std::env::vars_os() {
                println!("\n{MARK}{}={}", k.to_string_lossy(), v.to_string_lossy());
            }
            return;
        }
        Ok(role) => {
            let child = match role {
                "git" => Child::Tool,
                "gh" => Child::Github,
                program => Child::for_program(program),
            };
            let exe = std::env::current_exe().unwrap();
            print!("{}", rerun(child_env::command(exe, child), NAME, "dump"));
            return;
        }
        Err(_) => {}
    }
    for (program, own) in [
        ("claude", Some("ANTHROPIC_API_KEY")),
        ("codex", Some("OPENAI_API_KEY")),
        ("agy", Some("GEMINI_API_KEY")),
        ("gh", Some("GH_TOKEN")),
        ("custom-harness", None),
        ("git", None),
    ] {
        let env = inherited_by(program);
        for name in [
            "FW_DAEMON_TOKEN",
            "FW_DELEGATION_PEER_TOKEN_LAPTOP",
            "SESSION_SECRET",
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "GEMINI_API_KEY",
            "GH_TOKEN",
            "DATABASE_URL",
            "NOTIFY_SOCKET",
            "WATCHDOG_USEC",
            "WATCHDOG_PID",
        ] {
            assert_eq!(env.contains_key(name), own == Some(name), "{program}: {name}");
        }
        assert_eq!(env.get("FW_DAEMON_DIR").map(String::as_str), Some("state"));
        for name in BASELINE_ENV_VARS.iter().chain(&["COMSPEC", "PATHEXT"]) {
            if let Some(value) = std::env::var_os(name) {
                let kept = env.get(*name).map(String::as_str);
                assert_eq!(kept, Some(&*value.to_string_lossy()), "{program}: {name}");
            }
        }
    }
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.is_dir() {
            if name != "tests" {
                rust_files(&path, out);
            }
        } else if name.ends_with(".rs") && !name.ends_with("tests.rs") {
            out.push(path);
        }
    }
}

/// Drops top-level inline test modules, which may start fixtures however they like.
fn without_test_modules(text: &str) -> String {
    let mut kept = String::new();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        if (line == "#[cfg(test)]" || line.starts_with("#[cfg(all(test,"))
            && lines.peek().is_some_and(|next| next.contains("mod ") && next.ends_with('{'))
        {
            // The module ends at its unindented closing brace.
            lines.by_ref().find(|line| *line == "}");
            continue;
        }
        kept.push_str(line);
        kept.push('\n');
    }
    kept
}

/// A new spawner that inherits everything would undo this policy without failing any
/// other test. Files listed here start a child from `env_clear()` or start the daemon.
#[test]
fn production_spawners_use_the_shared_policy() {
    // (file, why it may call `Command::new`, how many times it does)
    const REVIEWED: &[(&str, &str, usize)] = &[
        ("fw-core/src/child_env.rs", "defines the policy", 1),
        ("fw-core/src/direct_cli_runner.rs", "env_clear", 1),
        ("fw-daemon/src/custom_scripts.rs", "env_clear", 5),
        ("fw-daemon/src/golden/linux.rs", "env_clear", 1),
        ("fw-daemon/src/hook_timers/bounded_command.rs", "env_clear", 1),
        ("fw-daemon/src/subprocess_runner.rs", "env_clear", 1),
        ("fw-daemon/src/workspace_routes.rs", "env_clear", 1),
        ("fw-daemon/src/worktrees.rs", "env_clear", 1),
        ("fw-daemon/src/service.rs", "starts the daemon itself", 1),
        ("fw-daemon/src/service/supervisor.rs", "daemon inherits systemd notifications", 1),
    ];
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    for entry in fs::read_dir(crates).unwrap() {
        let src = entry.unwrap().path().join("src");
        if src.is_dir() {
            rust_files(&src, &mut files);
        }
    }
    assert!(files.len() > 100, "found only {} source files", files.len());
    let mut unreviewed = Vec::new();
    let mut seen = Vec::new();
    for file in files {
        let text = fs::read_to_string(&file).unwrap();
        let code = without_test_modules(&text);
        let spawns: usize = code
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .map(|line| line.matches("Command::new(").count())
            .sum();
        if spawns == 0 {
            continue;
        }
        let name = file.strip_prefix(crates).unwrap().to_string_lossy().replace('\\', "/");
        let Some((_, why, expected)) = REVIEWED.iter().find(|(path, ..)| *path == name) else {
            unreviewed.push(name);
            continue;
        };
        seen.push(name.clone());
        assert_eq!(spawns, *expected, "{name}: review the changed spawners, then update the count");
        if *why == "env_clear" {
            assert!(code.contains("env_clear()"), "{name}");
        }
    }
    assert!(unreviewed.is_empty(), "start children with child_env::command: {unreviewed:?}");
    let stale: Vec<_> = REVIEWED.iter().filter(|(path, ..)| !seen.iter().any(|s| s == path)).collect();
    assert!(stale.is_empty(), "REVIEWED lists files that no longer spawn: {stale:?}");
}
