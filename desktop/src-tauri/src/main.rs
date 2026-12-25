// No console window behind the app in release builds on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![forbid(unsafe_code)]

fn main() {
    let mut args = std::env::args_os();
    let program = args.next().unwrap_or_default();
    if args.next().as_deref() == Some(std::ffi::OsStr::new("--fw-local-query")) {
        let Some(command) = args.next() else { std::process::exit(2) };
        if !matches!(command.to_str(), Some("status" | "license" | "diagnostics" | "update")) {
            std::process::exit(2);
        }
        // A negative license or manifest verdict is a valid JSON response to the UI.
        let result = fw_cli::run_os_args([program, command].into_iter().chain(args));
        if result.stdout.is_empty() {
            std::process::exit(1);
        }
        print!("{}", result.stdout);
        return;
    }
    fleet_watch_desktop_lib::run()
}
