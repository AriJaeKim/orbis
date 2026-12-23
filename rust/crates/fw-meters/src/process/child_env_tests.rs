use super::*;

#[test]
fn meter_children_keep_only_their_own_credentials() {
    const SEEDED: &str = "FW_TEST_METER_ENV_CHILD";
    let name = "meter_children_keep_only_their_own_credentials";
    let secrets = ["OPENAI_API_KEY", "GEMINI_API_KEY", "GH_TOKEN", "ORBIS_API_TOKEN"];
    if std::env::var_os(SEEDED).is_none() {
        // Rerun with secrets in the parent environment, without touching this process.
        let status = Command::new(std::env::current_exe().unwrap())
            .args([name, "--nocapture"])
            .envs(secrets.map(|key| (key, "seeded")))
            .env(SEEDED, "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    #[cfg(windows)]
    let (dump, args) = (
        Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32\\cmd.exe"),
        ["/d", "/c", "set"].as_slice(),
    );
    #[cfg(unix)]
    let (dump, args) = (std::path::PathBuf::from("/usr/bin/env"), [].as_slice());
    use fw_core::child_env::Child as Policy;
    for (policy, kept) in [
        (Policy::Codex, Some("OPENAI_API_KEY")),
        (Policy::Agy, Some("GEMINI_API_KEY")),
        (Policy::Tool, None),
    ] {
        let mut guard = spawn(&dump, args, Stdio::null(), policy, None).unwrap();
        let mut out = String::new();
        std::io::Read::read_to_string(&mut guard.child_mut().stdout.take().unwrap(), &mut out).unwrap();
        let keys: Vec<_> = out
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(key, _)| key.to_ascii_uppercase())
            .collect();
        assert!(keys.iter().any(|key| key == "PATH"), "{policy:?}: {keys:?}");
        for secret in secrets {
            assert_eq!(keys.iter().any(|key| key == secret), kept == Some(secret), "{policy:?} {secret}");
        }
    }
}
