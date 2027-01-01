use super::*;
use std::ffi::OsStr;

const PROMPT: &str = "--model=\"other\" & echo $HOME\n--help | %PATH% 🪴";

fn assert_worker_packet(packet: &str, task: &str) {
    assert!(packet.starts_with("Worker only."));
    assert!(packet.contains(task));
    assert!(packet.contains("Read only."));
    assert!(packet.contains("Return a receipt"));
}

#[test]
fn claude_and_codex_keep_the_prompt_on_stdin() {
    for (provider, expected) in [
        (
            Provider::Claude,
            vec![
                "-p",
                "--output-format",
                "json",
                "--permission-mode",
                "plan",
                "--tools",
                "",
                "--strict-mcp-config",
                "--no-session-persistence",
                "--model",
                "test",
                "--effort",
                "high",
            ],
        ),
        (
            Provider::Codex,
            vec![
                "exec",
                "--json",
                "--skip-git-repo-check",
                "--ephemeral",
                "--sandbox",
                "read-only",
                "--model",
                "test",
                "-c",
                "model_reasoning_effort=\"high\"",
                "-",
            ],
        ),
    ] {
        let DirectRequest::Cli {
            command,
            directory,
            stdin_prompt,
            timeout,
        } = build_request(provider, "test", Some("high"), PROMPT).unwrap()
        else {
            panic!("expected CLI")
        };
        assert_eq!(command.get_args().collect::<Vec<_>>(), expected);
        let expected_program = if provider == Provider::Claude {
            "claude"
        } else {
            "codex"
        };
        assert_eq!(
            Path::new(command.get_program()).file_stem(),
            Some(OsStr::new(expected_program))
        );
        assert_worker_packet(stdin_prompt.as_deref().unwrap(), PROMPT);
        assert_eq!(command.get_current_dir(), Some(directory.path()));
        assert_eq!(timeout, CLI_TIMEOUT);
        let unrelated_key = if provider == Provider::Claude {
            "OPENAI_API_KEY"
        } else {
            "ANTHROPIC_API_KEY"
        };
        assert!(command.get_envs().all(|(key, _)| key != unrelated_key));
    }
}

#[test]
fn long_agy_input_uses_print_mode_with_piped_text() {
    let prompt = "z".repeat(crate::family_adapter::MAX_AGY_ARGV_PROMPT_BYTES + 1);
    let DirectRequest::Cli { command, stdin_prompt, .. } =
        build_request(Provider::Agy, "gemini-4-neon", Some("low"), &prompt).unwrap()
    else { panic!("expected CLI") };
    assert_eq!(command.get_args().last().unwrap(), "--print");
    assert_worker_packet(stdin_prompt.as_deref().unwrap(), &prompt);
}

#[test]
fn helium_thought_levels() {
    assert_eq!(agy_effort("gemini-helium", None), Some("high"));
    for level in ["low", "medium", "high", "xhigh"] {
        assert_eq!(agy_effort("gemini-helium", Some(level)), Some(level));
    }
}

#[test]
fn carbon_thought_levels() {
    for (model, expected_base, expected_effort) in [
        ("gemini-4-carbon-xhigh", "gemini-4-carbon", "high"),
        ("GEMINI-4-CARBON-XHIGH", "GEMINI-4-CARBON", "high"),
        ("gemini-4-carbon-low", "gemini-4-carbon", "low"),
        ("gemini-4-carbon-medium", "gemini-4-carbon", "medium"),
    ] {
        let DirectRequest::Cli { command, .. } =
            build_request(Provider::Agy, model, None, PROMPT).unwrap()
        else {
            panic!("expected CLI")
        };
        assert_eq!(command.get_args().skip(5).take(3).collect::<Vec<_>>(),
            [expected_base, "--effort", expected_effort]);
    }
    for level in CARBON_EFFORTS {
        assert_eq!(agy_effort("gemini-4-carbon", Some(level)), Some(level));
    }
    assert_eq!(agy_effort("gemini-4-carbon", None), Some("high"));
    assert_eq!(agy_effort("gemini-4-carbon-low", None), Some("low"));
    assert_eq!(agy_effort("gemini-4-carbon-medium", None), Some("medium"));
    assert_eq!(agy_effort("GEMINI-4-CARBON-XHIGH", None), Some("high"));
    assert_eq!(agy_effort("antigravity/GEMINI-4-CARBON", Some("xhigh")), Some("high"));
    assert_eq!(agy_effort("gemini-4-carbon-xhigh", Some("xhigh")), Some("high"));
    assert_eq!(agy_effort("gemini-4-carbon-xhigh", None), Some("high"));
    assert!(is_carbon("google/GEMINI-4-CARBON-XHIGH:latest"));
    assert_eq!(agy_effort("gemini-pro-orchestrator", Some("xhigh")), Some("xhigh"));
}

#[test]
fn agy_binds_prompt_and_normalizes_effort() {
    for (model, effort, expected) in [
        ("gemini-4-neon-medium", Some("max"), "xhigh"),
        ("gemini-4-neon-max", None, "xhigh"),
        ("gemini-4-neon-low", None, "low"),
        ("gemini-4-neon", Some("high"), "high"),
    ] {
        let DirectRequest::Cli {
            command,
            stdin_prompt,
            ..
        } = build_request(Provider::Agy, model, effort, PROMPT).unwrap()
        else {
            panic!("expected CLI")
        };
        assert_eq!(
            command.get_args().take(8).collect::<Vec<_>>(),
            [
                "--output-format",
                "json",
                "--mode",
                "plan",
                "--model",
                "gemini-4-neon",
                "--effort",
                expected,
            ]
        );
        let print = command.get_args().last().unwrap().to_str().unwrap();
        assert_worker_packet(print.strip_prefix("--print=").unwrap(), PROMPT);
        assert!(stdin_prompt.is_none());
    }
}

#[test]
fn each_cli_owns_an_empty_working_directory() {
    let first = RunDirectory::create().unwrap();
    fs::write(first.path().join("from-first"), "test").unwrap();
    let second = RunDirectory::create().unwrap();
    assert_ne!(first.path(), second.path());
    assert_eq!(second.path().read_dir().unwrap().count(), 0);
    let old = first.path().to_path_buf();
    drop(first);
    assert!(!old.exists());
    assert!(second.path().exists());
}

#[test]
fn rejects_invalid_inputs_before_building() {
    for provider in [
        Provider::Claude,
        Provider::Codex,
        Provider::Agy,
        Provider::Bonsai,
    ] {
        for model in [
            "--effort",
            "",
        ] {
            assert!(build_request(provider, model, None, "hello").is_err());
        }
        for prompt in [" ", "embedded\0nul"] {
            assert!(build_request(provider, "model", None, prompt).is_err());
        }
        assert!(build_request(provider, "model", Some("bad\"=true"), "hello").is_err());
    }
}

#[test]
fn accepts_extended_effort_levels() {
    for (provider, model, effort) in [
        (Provider::Codex, "gpt-6.3-astra", "ultra"),
        (Provider::Codex, "gpt-6.3-astra", "persistent"),
        (Provider::Claude, "claude-opus-5-5", "ultrathink"),
    ] {
        let authorization = (provider == Provider::Codex)
            .then_some(crate::quant_risk::EffortAuthorization::FounderOverride);
        let DirectRequest::Cli { command, .. } =
            build_authorized_request(provider, model, Some(effort), &[], PROMPT, authorization).unwrap()
        else {
            panic!("expected CLI")
        };
        let args: Vec<_> = command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(
            args.iter().any(|arg| arg.contains(effort)),
            "expected effort {effort} in args {args:?}"
        );
    }
}

#[test]
fn parses_terminal_json_and_provider_specific_usage_fields() {
    for (provider, body) in [
        (
            Provider::Claude,
            r#"{"type":"result","subtype":"success","is_error":false,"result":"hello","usage":{"input_tokens":11,"output_tokens":2,"cache_read_input_tokens":0}}"#,
        ),
        (
            Provider::Agy,
            r#"{"status":"SUCCESS","response":"hello","usage":{"input_tokens":11,"output_tokens":2,"cache_read_tokens":0}}"#,
        ),
        (
            Provider::Bonsai,
            r#"{"choices":[{"message":{"content":"hello"}}],"usage":{"prompt_tokens":11,"completion_tokens":2,"prompt_tokens_details":{"cached_tokens":0}}}"#,
        ),
        (
            Provider::Codex,
            r#"{"type":"thread.started","thread_id":"test"}
{"type":"turn.started"}
{"type":"item.completed","item":{"type":"agent_message","text":"working"}}
{"type":"item.completed","item":{"type":"command_execution","text":"untrusted tool text"}}
{"type":"item.completed","item":{"type":"agent_message","text":"hello"}}
{"type":"turn.completed","usage":{"input_tokens":11,"output_tokens":2,"cached_input_tokens":0}}"#,
        ),
    ] {
        let reply = parse_reply(provider, body.as_bytes()).unwrap();
        assert_eq!(reply.text, "hello");
        assert_eq!(
            reply.usage,
            TokenUsage {
                input: Some(11),
                output: Some(2),
                cache_read: Some(0)
            }
        );
    }
    let reply = parse_reply(
        Provider::Agy,
        br#"{"status":"SUCCESS","response":"no counters"}"#,
    )
    .unwrap();
    assert_eq!(reply.usage, TokenUsage::default());
}

#[test]
fn refuses_errors_malformed_usage_and_partial_streams() {
    for (provider, body) in [
        (
            Provider::Agy,
            r#"{"status":"ERROR","response":"error detail"}"#,
        ),
        (
            Provider::Claude,
            r#"{"type":"result","subtype":"success","is_error":true,"result":"detail"}"#,
        ),
        (
            Provider::Bonsai,
            r#"{"error":{"message":"server unavailable"}}"#,
        ),
        (
            Provider::Codex,
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"partial"}}"#,
        ),
        (
            Provider::Codex,
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"partial"}}
{"type":"turn.failed"}"#,
        ),
        (
            Provider::Agy,
            r#"{"status":"SUCCESS","response":"ok","usage":{"input_tokens":-1}}"#,
        ),
        (
            Provider::Agy,
            r#"{"response":"old","status":"SUCCESS","response":"new"}"#,
        ),
    ] {
        assert_eq!(
            parse_reply(provider, body.as_bytes()).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}

fn command_env(command: &Command, key: &str) -> Option<OsString> {
    command
        .get_envs()
        .find_map(|(k, v)| (k == OsStr::new(key)).then(|| v.map(OsStr::to_os_string))?)
}

#[test]
fn claude_mcp_output_limit_defaults_and_overrides() {
    let key = CLAUDE_MAX_MCP_OUTPUT_TOKENS_ENV;
    for (value, expected) in [("", "12000"), ("   ", "12000"), ("4000", "4000")] {
        let request = build_request_with_env(Provider::Claude, "claude-opus-4-6", None,
            "hello", |k| (k == key).then(|| OsString::from(value))).unwrap();
        let DirectRequest::Cli { command, .. } = request else { panic!("expected CLI") };
        assert_eq!(command_env(&command, key), Some(OsString::from(expected)));
    }
}

#[test]
fn claude_sets_enable_tool_search_true_by_default_and_honors_override() {
    let DirectRequest::Cli { command, .. } =
        build_request_with_env(Provider::Claude, "claude-opus-4-6", None, "hello", |_| None)
            .unwrap()
    else {
        panic!("expected CLI")
    };
    assert_eq!(
        command_env(&command, CLAUDE_ENABLE_TOOL_SEARCH_ENV),
        Some(OsString::from(CLAUDE_ENABLE_TOOL_SEARCH_DEFAULT))
    );

    // Blank override falls back to true.
    let DirectRequest::Cli { command, .. } =
        build_request_with_env(Provider::Claude, "claude-opus-4-6", None, "hello", |key| {
            (key == CLAUDE_ENABLE_TOOL_SEARCH_ENV).then(|| OsString::from("   "))
        })
        .unwrap()
    else {
        panic!("expected CLI")
    };
    assert_eq!(
        command_env(&command, CLAUDE_ENABLE_TOOL_SEARCH_ENV),
        Some(OsString::from(CLAUDE_ENABLE_TOOL_SEARCH_DEFAULT))
    );

    // Explicit caller override is preserved verbatim.
    for override_val in ["false", "auto:0", "auto:5"] {
        let DirectRequest::Cli { command, .. } =
            build_request_with_env(Provider::Claude, "claude-opus-4-6", None, "hello", |key| {
                (key == CLAUDE_ENABLE_TOOL_SEARCH_ENV).then(|| OsString::from(override_val))
            })
            .unwrap()
        else {
            panic!("expected CLI")
        };
        assert_eq!(
            command_env(&command, CLAUDE_ENABLE_TOOL_SEARCH_ENV),
            Some(OsString::from(override_val))
        );
    }

    // Non-Claude providers never receive ENABLE_TOOL_SEARCH.
    for provider in [Provider::Codex, Provider::Agy] {
        let DirectRequest::Cli { command, .. } =
            build_request_with_env(provider, "test-model", None, "hello", |key| {
                (key == CLAUDE_ENABLE_TOOL_SEARCH_ENV).then(|| OsString::from("true"))
            })
            .unwrap()
        else {
            panic!("expected CLI")
        };
        assert_eq!(command_env(&command, CLAUDE_ENABLE_TOOL_SEARCH_ENV), None);
        assert_eq!(command_env(&command, CLAUDE_MAX_MCP_OUTPUT_TOKENS_ENV), None);
    }
}

#[test]
fn claude_resume_and_continue_supply_non_empty_prompt_and_tool_search() {
    for blank_prompt in [None, Some(""), Some("   \t\n  ")] {
        let DirectRequest::Cli {
            command,
            stdin_prompt,
            ..
        } = build_claude_resume_request_with_env(
            "claude-opus-4-6",
            Some("high"),
            Some("sess_123"),
            blank_prompt,
            |_| None,
        )
        .unwrap()
        else {
            panic!("expected CLI")
        };
        let args: Vec<_> = command.get_args().collect();
        assert!(args.windows(2).any(|w| w == ["--resume", "sess_123"]));
        assert!(!args.contains(&OsStr::new("--no-session-persistence")));
        assert_worker_packet(stdin_prompt.as_deref().unwrap(), DEFAULT_CLAUDE_RESUME_PROMPT);
        assert_eq!(command_env(&command, CLAUDE_MAX_MCP_OUTPUT_TOKENS_ENV),
            Some(OsString::from("12000")));
        assert_eq!(
            command_env(&command, CLAUDE_ENABLE_TOOL_SEARCH_ENV),
            Some(OsString::from(CLAUDE_ENABLE_TOOL_SEARCH_DEFAULT))
        );
    }

    let DirectRequest::Cli {
        command,
        stdin_prompt,
        ..
    } = build_claude_resume_request_with_env(
        "claude-opus-4-6",
        None,
        None,
        Some("Check the build status"),
        |key| (key == CLAUDE_ENABLE_TOOL_SEARCH_ENV).then(|| OsString::from("false")),
    )
    .unwrap()
    else {
        panic!("expected CLI")
    };
    assert!(command.get_args().any(|a| a == OsStr::new("--continue")));
    assert_worker_packet(stdin_prompt.as_deref().unwrap(), "Check the build status");
    assert_eq!(
        command_env(&command, CLAUDE_ENABLE_TOOL_SEARCH_ENV),
        Some(OsString::from("false"))
    );

    for bad_session in ["", "--flag", "bad/id", "has space"] {
        assert!(
            build_claude_resume_request("claude-opus-4-6", None, Some(bad_session), None)
                .is_err()
        );
    }
    assert!(
        build_claude_resume_request("claude-opus-4-6", None, None, Some("bad\0nul")).is_err()
    );
}

#[test]
fn claude_resume_args_detector_recognizes_flags_and_stops_at_double_dash() {
    assert!(is_claude_resume_args(&["-p", "--resume", "abc"]));
    assert!(is_claude_resume_args(&["-p", "-r", "abc"]));
    assert!(is_claude_resume_args(&["-p", "--resume=abc"]));
    assert!(is_claude_resume_args(&["-p", "--continue"]));
    assert!(is_claude_resume_args(&["-p", "-c"]));
    assert!(!is_claude_resume_args(&["-p", "--model", "opus"]));
    assert!(!is_claude_resume_args(&["-p", "--", "--resume", "abc"]));
}

#[test]
fn validate_model_and_effort_enforces_per_model_extended_tiers() {
    for model in [
        "gpt-6.3-astra",
        "GPT-6.3-ASTRA",
        "gpt-6.2-astra",
        "gpt-6.2-sol",
        "gpt-6.1-terra",
    ] {
        assert!(
            validate_model_and_effort(model, Some("ultra")).is_ok(),
            "{model} ultra"
        );
    }
    assert!(validate_model_and_effort("gpt-6-luna", Some("ultra")).is_err());
    assert!(validate_model_and_effort("gemini-4-neon", Some("ultra")).is_err());

    assert!(validate_model_and_effort("gpt-6.3-astra", Some("persistent")).is_ok());
    assert!(validate_model_and_effort("GPT-6.3-ASTRA", Some("persistent")).is_ok());
    assert!(validate_model_and_effort("gpt-6.2-astra", Some("persistent")).is_err());
    assert!(validate_model_and_effort("gpt-6-luna", Some("persistent")).is_err());

    for model in [
        "claude-opus-5-5",
        "CLAUDE-OPUS-5-5",
        "claude-sonnet-5-5",
        "claude-haiku-5-5",
        "claude-fable-5-2",
    ] {
        assert!(
            validate_model_and_effort(model, Some("ultrathink")).is_ok(),
            "{model} ultrathink"
        );
    }
    assert!(validate_model_and_effort("gemini-4-neon", Some("ultrathink")).is_err());
    assert!(validate_model_and_effort("gpt-6.3-astra", Some("ultrathink")).is_err());
    assert!(
        build_request_with_env(Provider::Codex, "gpt-6-luna", Some("ultra"), "hi", |_| None)
            .is_err()
    );
    assert!(
        build_request_with_env(
            Provider::Agy,
            "gemini-4-neon",
            Some("ultrathink"),
            "hi",
            |_| None
        )
        .is_err()
    );
}
