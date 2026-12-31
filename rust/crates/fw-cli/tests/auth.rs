#![cfg(feature = "host-auth")]
use std::{
    io::Write,
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

#[test]
fn local_owner_lifecycle() {
    let dir = std::env::temp_dir().join(format!(
        "fw-owner-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let run = |args: &[&str], password: &str| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_fleet-watch"))
            .arg("auth")
            .args(args)
            .arg("--state-dir")
            .arg(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if !password.is_empty() {
            writeln!(child.stdin.take().unwrap(), "{password}").unwrap();
        }
        let result = child.wait_with_output().unwrap();
        assert!(result.status.success());
        // Only a password set here leaves an owner the operating system did not confirm.
        let unconfirmed = String::from_utf8_lossy(&result.stderr).contains("not confirmed");
        assert_eq!(unconfirmed, !password.is_empty(), "{args:?}");
        String::from_utf8(result.stdout).unwrap()
    };
    assert_eq!(run(&["status"], "").trim(), "disabled");
    let codes = run(&["init", "--username", "owner"], "test password");
    assert_eq!(codes.lines().skip(1).count(), 10);
    assert!(!codes.contains("test password"));
    assert_eq!(run(&["status"], "").trim(), "enabled");
    let fresh = run(&["reset-password"], "different password");
    assert_eq!(fresh.lines().skip(1).count(), 10);
    assert_ne!(fresh, codes);
    assert_eq!(run(&["disable"], "").trim(), "disabled");
    assert!(!dir.join("auth/auth.enc").exists());
}
