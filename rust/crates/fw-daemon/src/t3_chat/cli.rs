//! Local T3 CLI transport. Bound both the receipt and the child lifetime.
use super::{CLI_POLL, CLI_TIMEOUT, MAX_BODY, Path};
use std::{
    io::Write,
    process::{Command, Stdio},
    time::Instant,
};

pub(super) fn client(dir: &Path) -> std::io::Result<Command> {
    let home = dir
        .parent()
        .ok_or_else(|| std::io::Error::other("missing home"))?;
    #[cfg(windows)]
    // Invoke the desktop CLI entry point directly. A .cmd shim can expand
    // percent escapes in imported thread IDs and outlive a timed-out child.
    let mut cmd = {
        let install = std::env::var_os("LOCALAPPDATA")
            .map(std::path::PathBuf::from)
            .ok_or_else(|| std::io::Error::other("missing local app data"))?
            .join("Programs/t3code");
        let exe = ["T3 Code (Nightly).exe", "T3 Code.exe"]
            .map(|name| install.join(name))
            .into_iter()
            .find(|path| path.is_file())
            .ok_or_else(|| std::io::Error::other("missing T3 client"))?;
        let mut client = fw_core::child_env::command(exe, fw_core::child_env::Child::Tool);
        client
            .env("ELECTRON_RUN_AS_NODE", "1")
            .env("T3CODE_DESKTOP_CLI_LAUNCHER", "1")
            .env("T3CODE_CLI_PATH", home.join("bin/t3.cmd"))
            .arg(install.join("resources/server.asar/apps/server/dist/bin.mjs"));
        client
    };
    #[cfg(not(windows))]
    let mut cmd = fw_core::child_env::command("t3", fw_core::child_env::Child::Tool);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.current_dir(home).env("T3CODE_HOME", home);
    Ok(cmd)
}
pub(super) fn run(cmd: &mut Command, input: Vec<u8>, recheck: Option<&dyn Fn(bool) -> bool>) -> Result<Vec<u8>, super::DeliveryError> {
    use std::io::Read;
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| super::DeliveryError::Unavailable)?;
    let stdout = child.stdout.take().expect("piped stdout");
    let (tx, rx) = std::sync::mpsc::channel();
    let start = Instant::now();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout.take((MAX_BODY + 1) as u64).read_to_end(&mut bytes);
        let _ = tx.send(result.map(|_| bytes));
    });
    let mut pipe = child.stdin.take().expect("piped stdin");
    if recheck.is_some_and(|check| !check(true)) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(super::DeliveryError::NotSendable);
    }
    let writer = std::thread::spawn(move || pipe.write_all(&input));
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                writer
                    .join()
                    .map_err(|_| std::io::Error::other("stdin failed"))??;
                let bytes = rx
                    .recv_timeout(CLI_TIMEOUT.saturating_sub(start.elapsed()))
                    .map_err(std::io::Error::other)??;
                if bytes.len() > MAX_BODY {
                    break;
                }
                return Ok(bytes);
            }
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < CLI_TIMEOUT => std::thread::sleep(CLI_POLL),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    Err(super::DeliveryError::Unconfirmed)
}
