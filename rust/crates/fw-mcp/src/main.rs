//! CLI binary for the Fleet Watch native Rust stdio JSON-RPC 2.0 MCP server (`fw-mcp`).

use fw_mcp::compact::{
    env_flag_on, CompactOptions, COMPACT_ENV, DEFAULT_MAX_TOOL_TEXT_BYTES, DUAL_OUTPUT_ENV,
    MIN_MAX_TOOL_TEXT_BYTES,
};
use fw_mcp::tool_exposure::ToolExposureMode;
use fw_mcp::tool_profile::{ToolProfile, TOOL_PROFILE_ENV};
use fw_mcp::{
    load_sources_config, serve_stdio, ServerConfig, DEFAULT_MAX_LINE_BYTES, DEFAULT_SERVER_NAME,
    SERVER_VERSION,
};
use std::env;
use std::io::{self, BufReader};
use std::path::PathBuf;
use std::process::ExitCode;

fn print_help() {
    eprintln!(
        "fw-mcp {SERVER_VERSION} — Fleet Watch read-only stdio JSON-RPC 2.0 MCP server\n\
         \n\
         USAGE:\n\
           fw-mcp [--skill-dir DIR] [--queue-file FILE | --sources-config PATH]\n\
                  [--collab-file FILE] [--agent PREFIX] [--server-name fw|cuw] [--max-line-bytes N]\n\
                  [--max-output-bytes N] [--compact-default] [--max-tool-text-bytes N]\n\
                  [--keep-delivery-receipts] [--omit-empty-metadata | --keep-empty-metadata]\n\
         \n\
         OPTIONS:\n\
           --skill-dir DIR        Fleet Watch data/skill directory (default: FW_SKILL_DIR, FLEET_WATCH_SKILL_DIR, then ~/.claude/skills/usage-ledger)\n\
           --queue-file FILE      Markdown work queue file for queue_status\n\
           --collab-file FILE     Agent-collab channel: adds collab_read, collab_post, collab_status,\n\
                                  roster_status, collab_headers and collab_fetch (off unless given)\n\
           --agent PREFIX         Pin this server to one Roster prefix for Coach lesson_propose/lesson_verify\n\
           --sources-config PATH  Absolute path to startup-only JSON source config\n\
           --server-name NAME     Name advertised in initialize (fw or deprecated cuw; default: fw)\n\
           --max-line-bytes N     Maximum bytes per JSON-RPC input line (default: {DEFAULT_MAX_LINE_BYTES})\n\
           --max-output-bytes N   Maximum bytes per JSON-RPC output line (default: 4194304)\n\
           --eager-tools          List all enabled tools instead of just tool_search and tool_call\n\
           --defer-tools          Use legacy list_changed tool discovery instead of DeferredProxy\n\
           --tool-profile NAME    Catalog scope: implementation (all tools), research or review\n\
                                  (read-only tools only; the stricter of this and\n\
                                  {TOOL_PROFILE_ENV} applies)\n\
           --compact-default      Prefer compact answers (default, disable with {COMPACT_ENV}=0)\n\
           --max-tool-text-bytes N  Cap one tool answer; a cut answer ends in [truncated] (default: {DEFAULT_MAX_TOOL_TEXT_BYTES})\n\
           --keep-delivery-receipts  Keep collab delivery receipt lines (default: stripped)\n\
           --omit-empty-metadata  Omit null/empty optional keys in compact answers (default)\n\
           --keep-empty-metadata  Keep null/empty optional keys in compact answers\n\
           {DUAL_OUTPUT_ENV}=1   Also return structuredContent for tools without outputSchema\n\
           -V, --version          Print version and exit\n\
           -h, --help             Print this help and exit"
    );
}

/// An explicit `--skill-dir` (made absolute against the working directory), else the
/// default shared with `fw-daemon` and `fleet-watch` (`FW_SKILL_DIR`,
/// `FLEET_WATCH_SKILL_DIR`, then the Claude `skills/usage-ledger` folder), else the
/// working directory.
fn resolve_skill_dir(
    explicit: Option<PathBuf>,
    shared_default: Option<PathBuf>,
) -> Result<PathBuf, String> {
    let cwd = || {
        env::current_dir().map_err(|_| "could not determine current working directory".to_owned())
    };
    match explicit.or(shared_default) {
        Some(p) if p.is_absolute() => Ok(p),
        Some(p) => Ok(cwd()?.join(p)),
        None => cwd(),
    }
}

fn parse_args() -> Result<Option<ServerConfig>, String> {
    let mut args = env::args().skip(1);
    let mut skill_dir: Option<PathBuf> = None;
    let mut queue_file: Option<PathBuf> = None;
    let mut sources_config: Option<PathBuf> = None;
    let mut collab_file: Option<PathBuf> = None;
    let mut pinned_agent: Option<String> = None;
    let mut server_name = DEFAULT_SERVER_NAME.to_owned();
    let mut max_line_bytes = DEFAULT_MAX_LINE_BYTES;
    let mut max_output_bytes = fw_mcp::strict_json::MAX_OUTPUT_FRAME_BYTES;
    let mut exposure_mode = ToolExposureMode::default();
    let mut tool_profile: Option<ToolProfile> = None;
    let mut compact = CompactOptions {
        dual_output: env_flag_on(env::var(DUAL_OUTPUT_ENV).ok().as_deref()),
        ..CompactOptions::default()
    };
    if let Some(enabled) = env::var(COMPACT_ENV).ok().as_deref().and_then(fw_core::env_bool::parse) {
        compact.compact_default = enabled;
    }

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                return Ok(None);
            }
            "-V" | "--version" => {
                eprintln!("fw-mcp {SERVER_VERSION}");
                return Ok(None);
            }
            "--skill-dir" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--skill-dir requires a value".to_owned())?;
                skill_dir = Some(PathBuf::from(val));
            }
            "--queue-file" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--queue-file requires a value".to_owned())?;
                queue_file = Some(PathBuf::from(val));
            }
            "--collab-file" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--collab-file requires a value".to_owned())?;
                collab_file = Some(PathBuf::from(val));
            }
            "--agent" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--agent requires a value".to_owned())?;
                let validated = fw_mcp::tools::lesson_tools::validate_agent_prefix(&val)
                    .map_err(|e| format!("--agent: {}", e.0))?;
                pinned_agent = Some(validated);
            }
            "--sources-config" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--sources-config requires a value".to_owned())?;
                sources_config = Some(PathBuf::from(val));
            }
            "--server-name" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--server-name requires a value".to_owned())?;
                if val != "fw" && val != "cuw" {
                    return Err("--server-name must be \"fw\" or \"cuw\"".to_owned());
                }
                server_name = val;
            }
            "--max-line-bytes" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--max-line-bytes requires a value".to_owned())?;
                max_line_bytes = val
                    .parse::<usize>()
                    .map_err(|_| "--max-line-bytes must be a positive integer".to_owned())?;
                if max_line_bytes < 128 {
                    return Err("--max-line-bytes must be at least 128".to_owned());
                }
            }
            "--max-output-bytes" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--max-output-bytes requires a value".to_owned())?;
                max_output_bytes = val
                    .parse::<usize>()
                    .map_err(|_| "--max-output-bytes must be a positive integer".to_owned())?;
                if max_output_bytes < 256 {
                    return Err("--max-output-bytes must be at least 256".to_owned());
                }
            }
            "--eager-tools" => exposure_mode = ToolExposureMode::Eager,
            "--defer-tools" => exposure_mode = ToolExposureMode::Deferred,
            "--tool-profile" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--tool-profile requires a value".to_owned())?;
                tool_profile = Some(ToolProfile::parse(&val).ok_or_else(|| {
                    format!("--tool-profile must be one of {}", ToolProfile::NAMES.join(", "))
                })?);
            }
            "--compact-default" => compact.compact_default = true,
            "--keep-delivery-receipts" => compact.strip_delivery_receipts = false,
            "--omit-empty-metadata" => compact.omit_empty_metadata = true,
            "--keep-empty-metadata" => compact.omit_empty_metadata = false,
            "--max-tool-text-bytes" => {
                let val = args
                    .next()
                    .ok_or_else(|| "--max-tool-text-bytes requires a value".to_owned())?;
                let cap = val
                    .parse::<usize>()
                    .map_err(|_| "--max-tool-text-bytes must be a positive integer".to_owned())?;
                if cap < MIN_MAX_TOOL_TEXT_BYTES {
                    return Err(format!(
                        "--max-tool-text-bytes must be at least {MIN_MAX_TOOL_TEXT_BYTES}"
                    ));
                }
                compact.max_tool_text_bytes = cap;
            }
            _ => {
                return Err("unknown argument".to_owned());
            }
        }
    }

    if queue_file.is_some() && sources_config.is_some() {
        return Err("--queue-file and --sources-config are mutually exclusive".to_owned());
    }

    let resolved_skill = resolve_skill_dir(skill_dir, fw_core::skill_dir::default_skill_dir())?;

    let resolved_queue = if let Some(cfg_path) = sources_config {
        load_sources_config(&cfg_path)?
    } else if let Some(qf) = queue_file {
        if qf.is_absolute() {
            Some(qf)
        } else {
            Some(
                env::current_dir()
                    .map_err(|_| "could not determine current working directory".to_owned())?
                    .join(qf),
            )
        }
    } else {
        None
    };

    let resolved_collab = match collab_file {
        Some(p) if p.is_absolute() => Some(p),
        Some(p) => Some(
            env::current_dir()
                .map_err(|_| "could not determine current working directory".to_owned())?
                .join(p),
        ),
        None => None,
    };

    let mut cfg = ServerConfig::new(resolved_skill);
    cfg.collab_file = resolved_collab;
    cfg.pinned_agent = pinned_agent;
    cfg.queue_file = resolved_queue;
    cfg.server_name = server_name;
    cfg.max_line_bytes = max_line_bytes;
    cfg.max_output_bytes = max_output_bytes;
    cfg.compact = compact;
    cfg.exposure_mode = exposure_mode;
    // Lossy: a value that is not Unicode counts as unrecognized, not as unset.
    let env_profile = env::var_os(TOOL_PROFILE_ENV);
    let (profile, warning) = ToolProfile::resolve(
        tool_profile,
        env_profile.as_deref().map(|raw| raw.to_string_lossy()).as_deref(),
        cfg.permission_mode.as_deref(),
    );
    if let Some(warning) = warning {
        eprintln!("fw-mcp: {warning}");
    }
    cfg.tool_profile = profile;
    Ok(Some(cfg))
}

fn main() -> ExitCode {
    std::hint::black_box(env!("ORBIS_GOLDEN_FRAME"));
    let config = match parse_args() {
        Ok(Some(c)) => c,
        Ok(None) => return ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("fw-mcp: {msg}");
            return ExitCode::from(2);
        }
    };

    let stdin = io::stdin();
    let stdout = io::stdout();
    let reader = BufReader::new(stdin.lock());
    let writer = stdout.lock();

    match serve_stdio(config, reader, writer) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("fw-mcp: io error: {}", e.kind());
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_skill_dir_beats_the_shared_default() {
        let explicit = env::temp_dir().join("explicit-skill");
        let shared = env::temp_dir().join("shared-skill");
        let got = resolve_skill_dir(Some(explicit.clone()), Some(shared)).unwrap();
        assert_eq!(got, explicit);
    }

    #[test]
    fn missing_flag_uses_the_shared_default_instead_of_the_working_directory() {
        let shared = env::temp_dir().join("shared-skill");
        let got = resolve_skill_dir(None, Some(shared.clone())).unwrap();
        assert_eq!(got, shared);
        assert_ne!(got, env::current_dir().unwrap());
    }

    #[test]
    fn relative_values_resolve_against_the_working_directory_and_none_falls_back_to_it() {
        let cwd = env::current_dir().unwrap();
        assert_eq!(resolve_skill_dir(Some(PathBuf::from("rel")), None).unwrap(), cwd.join("rel"));
        assert_eq!(resolve_skill_dir(None, None).unwrap(), cwd);
    }
}
