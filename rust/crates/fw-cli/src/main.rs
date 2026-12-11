use std::io::{self, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let outcome = fw_cli::run_os_args_streaming(std::env::args_os(), &mut io::stdout());
    if !outcome.stdout.is_empty() {
        let _ = io::stdout().write_all(outcome.stdout.as_bytes());
        let _ = io::stdout().flush();
    }
    if !outcome.stderr.is_empty() {
        let _ = io::stderr().write_all(outcome.stderr.as_bytes());
        let _ = io::stderr().flush();
    }
    ExitCode::from(outcome.exit_code.clamp(0, 255) as u8)
}
