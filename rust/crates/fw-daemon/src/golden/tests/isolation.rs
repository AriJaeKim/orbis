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
