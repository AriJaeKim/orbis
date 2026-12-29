//! Advisory PostToolUse. A build result never depends on cleanup or the daemon.
use crate::{
    core_compat::storage::{atomic_write_bytes, lock_sidecar},
    event, rag_inject, registry,
};
use serde_json::Value;
use std::{
    io::{self, Read},
    path::Path,
    time::{Duration, Instant},
};

pub const MODULE_NAME: &str = "post_build_hygiene";
const COOLDOWN: Duration = Duration::from_secs(60);
const BUDGET: Duration = Duration::from_millis(300);

fn build(command: &str) -> bool {
    // Only real command separators start another invocation. Preserve the
    // original spelling for executable paths and never evaluate shell text.
    let mut quote = None;
    let mut escaped = false;
    let mut start = 0;
    for (i, ch) in command.char_indices() {
        if escaped {
            escaped = false;
        } else if quote != Some('\'') && matches!(ch, '\\' | '`') {
            escaped = true;
        } else if quote == Some(ch) {
            quote = None;
        } else if quote.is_none() {
            match ch {
                '\'' | '"' => quote = Some(ch),
                '#' if command[..i].ends_with(char::is_whitespace) || i == start => {
                    return invocation(&command[start..i]);
                }
                ';' | '&' | '|' | '\n' => {
                    if invocation(&command[start..i]) {
                        return true;
                    }
                    start = i + 1;
                }
                _ => (),
            }
        }
    }
    quote.is_none() && invocation(&command[start..])
}

fn invocation(part: &str) -> bool {
    let mut words = part.split_ascii_whitespace().skip_while(|word| {
        word.split_once('=').is_some_and(|(key, _)| {
            !key.is_empty() && key.bytes().all(|b| b == b'_' || b.is_ascii_alphanumeric())
        })
    });
    let Some(exe) = words.next() else {
        return false;
    };
    // A quoted executable must be a complete token. In particular, the
    // first word of a quoted command string is not itself an executable.
    let exe = match exe.as_bytes().first() {
        Some(b'\'' | b'"') if exe.len() >= 2 && exe.as_bytes().last() == exe.as_bytes().first() => {
            &exe[1..exe.len() - 1]
        }
        Some(b'\'' | b'"') => return false,
        _ => exe,
    };
    let exe = exe
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut args = words.skip_while(|arg| arg.starts_with('+'));
    match (exe.trim_end_matches(".exe"), args.next()) {
        ("tauri", Some("build")) => true,
        ("cargo", Some("tauri")) => args.next() == Some("build"),
        ("cargo", Some("build" | "test" | "check" | "clippy" | "run")) => true,
        _ => false,
    }
}

fn matches_event(event: &Value) -> bool {
    if event["hook_event_name"] != registry::POST_TOOL_USE {
        return false;
    }
    let Some(name) = event["tool_name"].as_str() else {
        return false;
    };
    if !matches!(
        event::tool_alias(name).to_ascii_lowercase().as_str(),
        "shell" | "bash" | "powershell" | "pwsh" | "shell_command" | "exec_command"
    ) {
        return false;
    }
    let input = &event["tool_input"];
    input["command"]
        .as_str()
        .or_else(|| input["cmd"].as_str())
        .is_some_and(build)
}

fn claim(dir: &Path) -> Option<()> {
    let _lock = lock_sidecar(
        &dir.join("build_hygiene_hook.lock"),
        Duration::ZERO,
        Duration::ZERO,
    )
    .ok()?;
    let path = dir.join("build_hygiene_hook.stamp");
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() && meta.modified().ok()?.elapsed().ok()? >= COOLDOWN => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        _ => return None,
    }
    atomic_write_bytes(&path, b"1", true, 1, 0).ok()
}

const HOOKS_CONFIG_FILE: &str = "hooks-config.json";
fn load_config(config_path: Option<&Path>, skill_dir: Option<&Path>) -> Option<std::path::PathBuf> {
    let dir = skill_dir.or_else(|| config_path?.parent())?;
    let path = config_path
        .map(Path::to_path_buf)
        .unwrap_or_else(|| dir.join(HOOKS_CONFIG_FILE));
    let config = rag_inject::read_json_file(&path, Some(dir), rag_inject::MAX_CONFIG_BYTES)?;
    if config["enabled"] != true || config["modules"][MODULE_NAME]["enabled"] != true {
        return None;
    }
    Some(dir.to_owned())
}
fn run_io(
    config_path: Option<&Path>,
    skill_dir: Option<&Path>,
    input: impl Read,
    deadline: Instant,
) -> Option<()> {
    let dir = load_config(config_path, skill_dir)?;
    let mut bytes = Vec::new();
    input.take(1_048_577).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 1_048_576 {
        return None;
    }
    let event = event::normalize(fw_core::json::parse_strict(&bytes, Default::default()).ok()?)?;
    if !matches_event(&event) {
        return None;
    }
    let endpoint = rag_inject::load_local_api(&dir)?;
    deadline.checked_duration_since(Instant::now())?;
    claim(&dir.join("daemon"))?;
    rag_inject::loopback_request(
        &endpoint,
        "POST",
        fw_contract::HYGIENE_RUN,
        r#"{"dry_run":false,"scope":"all","reason":"post_build"}"#,
        deadline,
    )?;
    Some(())
}

pub fn run(config_path: Option<&Path>, skill_dir: Option<&Path>) {
    let deadline = Instant::now() + BUDGET;
    let config = config_path.map(Path::to_owned);
    let skill = skill_dir.map(Path::to_owned);
    // A synchronous file or pipe read may never return. The standalone shim
    // exits successfully at the deadline even if that worker is still blocked.
    let (tx, rx) = std::sync::mpsc::channel();
    if std::thread::Builder::new()
        .spawn(move || {
            let _ = run_io(
                config.as_deref(),
                skill.as_deref(),
                io::stdin().lock(),
                deadline,
            );
            let _ = tx.send(());
        })
        .is_ok()
    {
        let _ = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    #[test]
    fn command_detection() {
        for cmd in [
            "cargo build",
            "cargo test --locked",
            "cargo +nightly check",
            r#"echo "a;b" && cargo test"#,
            "cargo clippy",
            "cargo run",
            "tauri build",
            "cargo tauri build",
            "cd rust && CARGO_BUILD_JOBS=2 cargo.exe test",
        ] {
            assert!(build(cmd), "{cmd}");
        }
        for cmd in [
            "echo cargo test",
            r#"echo "cargo build""#,
            r#"echo "hello; cargo test && cargo build | cargo run""#,
            "printf 'line one\ncargo check --locked\n'",
            "echo x # example; cargo build",
            r#"echo "test \"quoted\"; cargo build --locked""#,
            r#"echo foo\; cargo build"#,
            r#""cargo build --locked""#,
            "'cargo test -p example'",
            "cargo clean",
            "cargo runner",
            "git status",
            "tauri dev",
        ] {
            assert!(!build(cmd), "{cmd}");
        }
        for tool in ["Bash", "Shell", "PowerShell", "Read"] {
            let event = json!({"hook_event_name":"PostToolUse","tool_name":tool,"tool_input":{"command":"cargo check"}});
            assert_eq!(matches_event(&event), tool != "Read");
        }
    }

    #[test]
    fn sends_authenticated_fixed_request_once() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let dir = std::env::temp_dir().join(format!("orbis-hook-{}-{port}", std::process::id()));
        fs::create_dir_all(dir.join("daemon")).unwrap();
        fs::write(
            dir.join(HOOKS_CONFIG_FILE),
            br#"{"enabled":true,"modules":{"post_build_hygiene":{"enabled":true}}}"#,
        )
        .unwrap();
        let token = "a".repeat(64);
        fs::write(
            dir.join("daemon/local-api.json"),
            json!({"http_port":port,"token":token}).to_string(),
        )
        .unwrap();
        let input = br#"{"hook_event_name":"PostToolUse","tool_name":"Bash","tool_input":{"command":"cargo check --private-argument"}}"#;
        // Leave the listener unanswered. The first invocation must time out
        // cleanly, and the cooldown must prevent a second connection.
        assert!(run_io(None, Some(&dir), &input[..], Instant::now() - BUDGET).is_none());
        assert!(!dir.join("daemon/build_hygiene_hook.stamp").exists());
        let start = Instant::now();
        assert!(run_io(None, Some(&dir), &input[..], Instant::now() + BUDGET).is_none());
        assert!(start.elapsed() < Duration::from_secs(5));
        assert!(run_io(None, Some(&dir), &input[..], Instant::now() + BUDGET).is_none());
        listener.set_nonblocking(true).unwrap();
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let mut request = String::new();
        socket.read_to_string(&mut request).unwrap();
        assert!(request.starts_with("POST /v1/hygiene/run HTTP/1.1\r\n"));
        assert!(request.contains(&format!("Authorization: Bearer {token}\r\n")));
        assert!(!request.contains("private-argument"));
        let body: Value = serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(
            body,
            json!({"scope":"all","dry_run":false,"reason":"post_build"})
        );
        assert!(listener.accept().is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn offline_and_malformed_fail_open_and_debounce() {
        let dir = std::env::temp_dir().join(format!(
            "orbis-build-hook-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&dir).unwrap();
        fs::write(
            dir.join(registry::CANONICAL_CONFIG_FILE),
            br#"{"enabled":true,"modules":{"post_build_hygiene":{"enabled":true}}}"#,
        )
        .unwrap();
        assert!(run_io(None, Some(&dir), &b"invalid"[..], Instant::now() + BUDGET).is_none());
        let input=br#"{"hook_event_name":"PostToolUse","tool_name":"Bash","tool_input":{"command":"cargo test"}}"#;
        assert!(run_io(None, Some(&dir), &input[..], Instant::now() + BUDGET).is_none());
        assert!(claim(&dir).is_some());
        assert!(claim(&dir).is_none());
        fs::remove_dir_all(dir).unwrap();
    }
}
