#[path = "../auth.rs"]
mod auth;

#[path = "../backlog.rs"]
mod backlog;

#[path = "../check_ready.rs"]
mod check_ready;

#[path = "../check_ready_contract.rs"]
mod check_ready_contract;

#[path = "../cli_integration.rs"]
mod cli_integration;

#[path = "../command_wiring.rs"]
mod command_wiring;

#[path = "../compact_output.rs"]
mod compact_output;

#[path = "../compact_output_cmd.rs"]
mod compact_output_cmd;

#[path = "../doctor.rs"]
mod doctor;

#[path = "../doctor_context_precedence.rs"]
mod doctor_context_precedence;

#[path = "../harness.rs"]
mod harness;

#[path = "../onboard.rs"]
mod onboard;

#[path = "../update.rs"]
mod update;

#[path = "../watch.rs"]
mod watch;

#[cfg(windows)]
#[path = "../windows_hook_command.rs"]
mod windows_hook_command;
