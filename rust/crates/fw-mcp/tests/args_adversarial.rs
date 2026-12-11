use std::fs;
use std::path::PathBuf;
use std::process::{self, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("fw-mcp-args-{}-{nonce}-{seq}", process::id()));
        fs::create_dir(&path).expect("create isolated CLI directory");
        Self(path)
    }

    fn check(
        &self,
        label: &str,
        args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
        expected_code: i32,
        diagnostic: &str,
        secret: Option<&str>,
    ) {
        let output = Command::new(env!("CARGO_BIN_EXE_fw-mcp"))
            .current_dir(&self.0)
            .args(args)
            .env("RUST_BACKTRACE", "1")
            .stdin(Stdio::null())
            .output()
            .expect("run fw-mcp");

        for (stream, bytes) in [("stdout", &output.stdout), ("stderr", &output.stderr)] {
            let captured = String::from_utf8_lossy(bytes);
            if let Some(secret) = secret {
                assert!(
                    !captured.contains(secret),
                    "{label}: {stream} echoed synthetic secret"
                );
            }
            assert!(
                !captured.contains("panicked at"),
                "{label}: panic in {stream}"
            );
            assert!(
                !captured.contains("stack backtrace"),
                "{label}: backtrace in {stream}"
            );
        }

        assert_eq!(
            output.status.code(),
            Some(expected_code),
            "{label}: exit code"
        );
        assert!(output.stdout.is_empty(), "{label}: unexpected stdout");
        assert!(
            String::from_utf8_lossy(&output.stderr).trim_end_matches(['\r', '\n']) == diagnostic,
            "{label}: unexpected stderr diagnostic"
        );
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const UNKNOWN: &str = "fw-mcp: unknown argument";

#[test]
fn rejects_unknown_and_malformed_arguments() {
    let cli = Sandbox::new();
    let long_arg = "x".repeat(16 * 1024);
    for (label, arg) in [
        ("unknown flag", "--does-not-exist"),
        ("positional", "unexpected.txt"),
        ("empty argument", ""),
        ("16 KiB argument", long_arg.as_str()),
        ("control characters", "--bad\t\n\r\x1bflag"),
    ] {
        cli.check(label, [arg], 2, UNKNOWN, None);
    }
}

#[test]
fn does_not_echo_secret_like_arguments() {
    let cli = Sandbox::new();
    let secret = format!("{}-{}-{:032x}", "synthetic", "token", process::id());
    for (label, flag) in [
        ("secret flag name", format!("--{secret}")),
        ("secret inline value", format!("--token={secret}")),
        ("secret positional", secret.clone()),
    ] {
        cli.check(label, [flag], 2, UNKNOWN, Some(&secret));
    }

    for (flag, message) in [
        (
            "--server-name",
            "fw-mcp: --server-name must be \"fw\" or \"cuw\"",
        ),
        (
            "--max-line-bytes",
            "fw-mcp: --max-line-bytes must be a positive integer",
        ),
        (
            "--max-output-bytes",
            "fw-mcp: --max-output-bytes must be a positive integer",
        ),
        (
            "--max-tool-text-bytes",
            "fw-mcp: --max-tool-text-bytes must be a positive integer",
        ),
        (
            "--sources-config",
            "fw-mcp: absolute sources-config path required",
        ),
    ] {
        cli.check(flag, [flag, &secret], 2, message, Some(&secret));
    }
    for flag in ["--skill-dir", "--queue-file", "--collab-file"] {
        cli.check(flag, [flag, &secret], 0, "", Some(&secret));
    }
}

#[test]
fn handles_missing_duplicate_and_conflicting_options() {
    let cli = Sandbox::new();
    for flag in [
        "--skill-dir",
        "--queue-file",
        "--collab-file",
        "--sources-config",
        "--server-name",
        "--max-line-bytes",
        "--max-output-bytes",
        "--max-tool-text-bytes",
    ] {
        cli.check(
            flag,
            [flag],
            2,
            &format!("fw-mcp: {flag} requires a value"),
            None,
        );
    }

    cli.check("no arguments", [] as [&str; 0], 0, "", None);
    cli.check("empty path value", ["--skill-dir", ""], 0, "", None);
    cli.check(
        "empty numeric value",
        ["--max-line-bytes", ""],
        2,
        "fw-mcp: --max-line-bytes must be a positive integer",
        None,
    );
    cli.check(
        "duplicate option",
        ["--skill-dir", ".", "--skill-dir", "."],
        0,
        "",
        None,
    );
    cli.check(
        "metadata overrides",
        ["--omit-empty-metadata", "--keep-empty-metadata"],
        0,
        "",
        None,
    );
    for args in [
        [
            "--queue-file",
            "queue.md",
            "--sources-config",
            "sources.json",
        ],
        [
            "--sources-config",
            "sources.json",
            "--queue-file",
            "queue.md",
        ],
    ] {
        cli.check(
            "conflicting queue options",
            args,
            2,
            "fw-mcp: --queue-file and --sources-config are mutually exclusive",
            None,
        );
    }
}
