#![allow(dead_code, reason = "each integration test binary uses a different subset")]
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
};

pub(crate) struct Temp(pub(crate) PathBuf);
impl Temp {
    pub(crate) fn new() -> Self {
        let mut token = [0; 16];
        getrandom::fill(&mut token).unwrap();
        let path =
            std::env::temp_dir().join(format!("fw-core-test-{:x}", u128::from_le_bytes(token)));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap()
    }
}
pub(crate) fn python(script: &str) -> Command {
    let cwd = std::env::current_dir().unwrap();
    let scripts = cwd
        .ancestors()
        .map(|p| p.join("tests/support"))
        .find(|p| p.join("usage_lock.py").is_file())
        .expect("run tests inside Fleet Watch checkout");
    let mut cmd = Command::new(if cfg!(windows) { "python" } else { "python3" });
    cmd.args(["-I", "-B", "-X", "utf8", "-c"])
        .arg(format!(
            "import sys\nsys.path.insert(0,sys.argv.pop(1))\n{script}"
        ))
        .arg(scripts);
    cmd
}
pub(crate) fn oracle(script: &str, input: &[u8]) -> Vec<u8> {
    let mut child = python(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}
