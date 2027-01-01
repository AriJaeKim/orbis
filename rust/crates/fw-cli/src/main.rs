use std::io::{self, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    std::hint::black_box(env!("ORBIS_GOLDEN_FRAME"));
    let outcome = fw_cli::run_os_args_streaming(std::env::args_os(), &mut io::stdout());
    if !outcome.stdout.is_empty() {
        let mut stdout = io::stdout().lock();
        if let Err(error) = stdout
            .write_all(outcome.stdout.as_bytes())
            .and_then(|_| stdout.flush())
        {
            return ExitCode::from(fw_cli::io_exit(&error) as u8);
        }
    }
    if !outcome.stderr.is_empty() {
        let _ = io::stderr().write_all(outcome.stderr.as_bytes());
        let _ = io::stderr().flush();
    }
    ExitCode::from(outcome.exit_code.clamp(0, 255) as u8)
}
