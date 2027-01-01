use super::*;

#[test]
fn caught_denial_and_control_loss_are_terminal() {
    let ready = b"identity";
    let mut pipe = ready.to_vec();
    let _caught = worker::deny_effect(&mut pipe);
    assert_eq!(worker::monitor(ready, &pipe, false), Err(HELD));
    pipe.push(worker::DONE);
    assert_eq!(worker::monitor(ready, &pipe, true), Err(HELD));
    assert_eq!(worker::monitor(ready, ready, true), Err(HELD));
    assert_eq!(worker::monitor(ready, b"id", false), Ok(false));
    assert_eq!(worker::monitor(ready, ready, false), Ok(true));
    assert_eq!(worker::monitor(ready, b"identityD", true), Ok(true));
    assert_eq!(worker::monitor(ready, b"identityDD", true), Err(HELD));
    assert_eq!(worker::monitor(ready, b"different", false), Err(HELD));
}

#[test]
fn standalone_cannot_submit_import_or_select_a_worker() {
    for arg in [
        "import-blind",
        "submit",
        "record",
        "--worker",
        "--eval-command",
        "--experiment",
    ] {
        let args = ["replay", "--bundle", ".", arg];
        assert_eq!(cli::execute(args.into_iter().map(Into::into)), Err(INVALID));
    }
}

#[cfg(windows)]
#[test]
fn no_unconfined_windows_fallback() {
    let install = provenance::Install {
        build: provenance::Build {
            trust: "local_unverified",
            commit: None,
            worker: "a".repeat(64),
            cli: "b".repeat(64),
            manifest: None,
        },
    };
    assert_eq!(
        worker::probe(&install, runner::deadline()),
        Err(UNAVAILABLE)
    );
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod confinement {
    use super::*;
    use std::{
        os::unix::process::ExitStatusExt,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    #[test]
    fn real_worker_probes_denials_and_ranks_a_case() {
        // Workspace tests build the binaries for integration tests. A targeted
        // --lib run in a fresh target directory may need to build the worker.
        let exe = std::env::current_exe().unwrap();
        let path = exe
            .ancestors()
            .find(|dir| dir.ends_with("debug") || dir.ends_with("release"))
            .expect("Cargo profile directory")
            .join("fw-golden-worker");
        if !path.exists() {
            assert!(
                Command::new(env!("CARGO"))
                    .args([
                        "build",
                        "--offline",
                        "--locked",
                        "--bin",
                        "fw-golden-worker"
                    ])
                    .args(if cfg!(debug_assertions) {
                        &[][..]
                    } else {
                        &["--release"][..]
                    })
                    .current_dir(env!("CARGO_MANIFEST_DIR"))
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let image = std::fs::read(path).unwrap();
        let install = provenance::Install {
            build: provenance::Build {
                trust: "local_unverified",
                commit: None,
                manifest: None,
                cli: String::new(),
                worker: hash(&image),
            },
            image,
        };
        let deadline = || Instant::now() + Duration::from_millis(limits::WORKER_DEADLINE_MS);
        worker::probe(&install, deadline()).unwrap();
        let request = runner::Request {
            inputs: &serde_json::from_value(vector()["inputs"].take()).unwrap(),
            params: &Params::default(),
            virtual_start_ms: 1,
            seed: 42,
        };
        assert_eq!(
            worker::run(&install, &request, deadline()).unwrap(),
            rank::run(request.inputs, request.params)
        );
    }

    #[test]
    #[allow(unsafe_code, reason = "makes the forbidden syscall the filter must kill")]
    fn case_filter_kills_forbidden_file_access() {
        const CHILD: &str = "GOLDEN_TEST_CASE_FILTER";
        if std::env::var_os(CHILD).is_some() {
            assert!(linux::filter::install(false));
            // SAFETY: use a disposable process. Even a failed open must kill it.
            unsafe {
                libc::syscall(
                    libc::SYS_openat,
                    libc::AT_FDCWD,
                    c"/dev/null".as_ptr(),
                    libc::O_RDONLY,
                );
                libc::_exit(1);
            }
        }
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap()])
            .env(CHILD, "1")
            .status()
            .unwrap();
        assert_eq!(status.signal(), Some(libc::SIGSYS));
    }

    #[test]
    fn deadline_kills_and_reaps_worker_stalled_before_handshake() {
        let (monitor, _writer) = std::io::pipe().unwrap();
        let mut child = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stop = Instant::now() + Duration::from_millis(100);
        assert_eq!(
            linux::supervise(&mut child, monitor, false, b"{}", stop),
            Err(HELD)
        );
        assert!(Instant::now() >= stop);
        assert_eq!(
            child.try_wait().unwrap().unwrap().signal(),
            Some(libc::SIGKILL)
        );
    }
}
