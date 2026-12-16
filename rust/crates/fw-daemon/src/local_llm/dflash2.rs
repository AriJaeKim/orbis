//! DFlash2 is a managed llama-server launch option, never a chat request field.
use super::*;
use crate::native_harness::{DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL, DEFAULT_QWEN4_LOCAL_MODEL};
use std::io::Read;

const HELP_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_HELP_BYTES: u64 = 256 * 1024;
const DRAFT_FLAG: &str = "--spec-draft-model";
const TYPE_FLAG: &str = "--spec-type";
const DRAFT_TYPE: &str = "draft-dflash2";

#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Settings {
    enabled: bool,
    pub(super) draft_model_path: Option<PathBuf>,
}

fn is_qwen4_35b(model: &str) -> bool {
    model
        .strip_prefix(DEFAULT_QWEN4_LOCAL_MODEL)
        .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with(['-', '.', '_', ' ']))
}

fn name(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

pub(super) fn allowed_target(path: &Path) -> bool {
    !name(path).contains("dflash")
}

pub(super) fn validate(config: &Config) -> Result<(), &'static str> {
    if config
        .model_path
        .as_deref()
        .is_some_and(|path| !allowed_target(path))
    {
        return Err("Put draft weights in the DFlash2 field.");
    }
    let Some(settings) = &config.dflash2 else {
        return Ok(());
    };
    if let Some(path) = settings.draft_model_path.as_deref() {
        let draft = name(path);
        if !FileKind::Model.valid_path_shape(path)
            || !is_qwen4_35b(&draft)
            || !draft.contains("dflash2")
        {
            return Err("Choose a local Qwen4-35B-A3B DFlash2 draft GGUF.");
        }
    }
    if settings.enabled
        && (settings.draft_model_path.is_none()
            || !config.model_path.as_deref().is_some_and(|p| {
                let model = name(p);
                is_qwen4_35b(&model) || model == DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL
            }))
    {
        return Err("DFlash2 requires an explicit Qwen4-35B-A3B target and matching draft.");
    }
    Ok(())
}

/// A generic draft switch alone says nothing about support for this draft type.
fn supports(help: &str) -> bool {
    let mut draft = false;
    let mut kind = false;
    for line in help.lines() {
        // Only consume the leading option list, never examples in the description.
        let mut rest = line.trim_start();
        let mut type_option = false;
        while rest.starts_with('-') {
            let end = rest.find([',', ' ', '\t']).unwrap_or(rest.len());
            let (flag, tail) = rest.split_at(end);
            draft |= flag == DRAFT_FLAG;
            type_option |= flag == TYPE_FLAG;
            rest = tail.trim_start();
            let Some(aliases) = rest.strip_prefix(',') else {
                break;
            };
            rest = aliases.trim_start();
        }
        if type_option {
            let types = if let Some(list) = rest.strip_prefix('[') {
                list.split_once(']').map(|(values, _)| values)
            } else {
                rest.split_ascii_whitespace().next()
            };
            kind |= types.is_some_and(|values| values.split(',').any(|t| t.trim() == DRAFT_TYPE));
        }
    }
    draft && kind
}

pub(super) fn probe(binary: &Path) -> bool {
    let mut cmd = server_command(binary);
    cmd.arg("--help")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    capture_help(cmd).is_some_and(|help| supports(&help))
}

fn capture_help(mut command: Command) -> Option<String> {
    let deadline = Instant::now() + HELP_TIMEOUT;
    let mut child = ChildGuard::spawn_in_tree(&mut command).ok()?;
    let stdout = child.child_mut().stdout.take()?;
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    thread::Builder::new()
        .name("llama-help".into())
        .spawn(move || {
            let mut bytes = Vec::new();
            let result = stdout.take(MAX_HELP_BYTES + 1).read_to_end(&mut bytes);
            let _ = tx.send(result.map(|_| bytes));
        })
        .ok()?;
    let bytes = rx
        .recv_timeout(deadline.checked_duration_since(Instant::now())?)
        .ok()?
        .ok()?;
    if bytes.len() as u64 > MAX_HELP_BYTES {
        return None;
    }
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait_exited().ok()? {
            return status
                .success()
                .then(|| String::from_utf8(bytes).ok())
                .flatten();
        }
        thread::sleep(Duration::from_millis(STOP_POLL_INTERVAL_MS));
    }
    None
}

pub(super) fn configure(
    command: &mut Command,
    config: &Config,
    supported: impl FnOnce() -> bool,
) -> Result<(), ApiError> {
    let Some(settings) = config.dflash2.as_ref().filter(|s| s.enabled) else {
        return Ok(());
    };
    let draft = settings
        .draft_model_path
        .as_deref()
        .filter(|path| FileKind::Model.valid_path(path))
        .ok_or(ApiError(
            409,
            "dflash2_draft_missing",
            "Check the DFlash2 draft GGUF path.",
        ))?;
    if !supported() {
        return Err(ApiError(
            409,
            "dflash2_unsupported",
            "This llama-server did not advertise DFlash2 support. Disable DFlash2 or choose a compatible build.",
        ));
    }
    command
        .arg(DRAFT_FLAG)
        .arg(draft)
        .args([TYPE_FLAG, DRAFT_TYPE]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::temp_root;

    const HELP: &str = "--spec-draft-model, -md, --model-draft FNAME\n--spec-type none,draft-dflash,draft-dflash2,ngram";

    #[test]
    fn help_fixture() {
        match std::env::var("ORBIS_TEST_DFLASH_HELP").as_deref() {
            Ok("supported") => println!("\n{HELP}"),
            Ok("oversize") => println!("\n{HELP}\n{}", "x".repeat(MAX_HELP_BYTES as usize)),
            _ => {}
        }
    }

    #[test]
    fn capability_capture_is_bounded_and_requires_a_successful_exit() {
        let fixture = |mode: &str| {
            let mut cmd = Command::new(std::env::current_exe().unwrap());
            cmd.args([
                "--exact",
                "local_llm::dflash2::tests::help_fixture",
                "--nocapture",
            ])
            .env("ORBIS_TEST_DFLASH_HELP", mode)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
            cmd
        };
        assert!(capture_help(fixture("supported")).is_some_and(|help| supports(&help)));
        assert!(capture_help(fixture("oversize")).is_none());
        let mut failure = fixture("supported");
        failure.arg("--invalid-test-argument");
        assert!(capture_help(failure).is_none());
    }

    #[test]
    fn capability_accepts_option_aliases_and_bracketed_types() {
        for help in [
            "-md, --model-draft, --spec-draft-model FNAME\n--spec-type none,draft-dflash2",
            "--spec-draft-model FNAME\n--spec-type [none,draft-dflash2,ngram]",
            "-md,--spec-draft-model FNAME\n-st, --spec-type [none, draft-dflash2] info",
        ] {
            assert!(supports(help), "{help}");
        }
    }

    #[test]
    fn capability_requires_the_specific_type_and_both_options() {
        assert!(supports(HELP));
        for help in [
            "",
            "--spec-draft-model FNAME",
            "--spec-type draft-dflash2",
            "--spec-draft-model FNAME\n--spec-type draft-dflash",
            "--spec-draft-model-url URL\n--spec-type draft-dflash2",
            "--spec-draft-model FNAME\n--spec-type draft-dflash20",
            "--other FNAME use --spec-draft-model\n--spec-type [draft-dflash2]",
            "--spec-draft-model FNAME\n--spec-type [none] see draft-dflash2",
            "--spec-draft-model FNAME\n--spec-type [none,draft-dflash2",
            "--spec-draft-model FNAME\n--spec-type none (no draft-dflash2 support)",
            "--spec-draft-model FNAME\n--spec-type none\nunrelated draft-dflash2",
        ] {
            assert!(!supports(help));
        }
    }

    #[test]
    fn opt_in_requires_explicit_matching_ggufs_and_preserves_argument_boundaries() {
        let root = temp_root("fw-dflash");
        let target = root.join("Qwen4-35B-A3B-Q4_K_M.gguf");
        let draft = root.join("Qwen4-35B-A3B-DFlash2 Q8_0.gguf");
        let make = |enabled: bool| {
            json!({
                "model_path": target,
                "dflash2": {"enabled": enabled, "draft_model_path": draft}
            })
        };
        let parse = |value: Value| parse_config(&serde_json::to_vec(&value).unwrap());
        let local = root.join(format!("{DEFAULT_QWEN4_ABLITERATED_LOCAL_MODEL}.gguf"));
        assert!(allowed_target(&local));
        parse(json!({"model_path":local,"alias":"qwen4-uncensored"})).unwrap();
        let mut cmd = Command::new("fixture");
        for config in [parse(json!({})).unwrap(), parse(make(false)).unwrap()] {
            configure(&mut cmd, &config, || panic!("must not probe")).unwrap();
            assert_eq!(cmd.get_args().count(), 0);
        }
        let config = parse(make(true)).unwrap();
        assert_eq!(parse(json!(config)).unwrap(), config);
        assert_eq!(
            configure(&mut cmd, &config, || panic!("missing file"))
                .unwrap_err()
                .1,
            "dflash2_draft_missing"
        );
        fs::write(&draft, b"fixture").unwrap();
        assert!(discover(root.clone(), FileKind::Model).is_none());
        fs::write(&target, b"fixture").unwrap();
        assert_eq!(
            discover(root.clone(), FileKind::Model).as_ref(),
            Some(&target)
        );
        assert_eq!(
            configure(&mut cmd, &config, || false).unwrap_err().1,
            "dflash2_unsupported"
        );
        assert_eq!(cmd.get_args().count(), 0);
        configure(&mut cmd, &config, || supports(HELP)).unwrap();
        assert_eq!(
            cmd.get_args().collect::<Vec<_>>(),
            [DRAFT_FLAG, draft.to_str().unwrap(), TYPE_FLAG, DRAFT_TYPE]
        );
        for invalid in [
            json!({"extra_args":[TYPE_FLAG, DRAFT_TYPE]}),
            json!({"extra_args":[DRAFT_FLAG, draft]}),
            json!({"model_path":draft}),
            json!({"dflash2":{"enabled":true}}),
            json!({"dflash2":{"enabled":true,"draft_model_path":draft}}),
            json!({"model_path":target,"dflash2":{"enabled":true,"draft_model_path":target}}),
            json!({"model_path":target,"dflash2":{"enabled":true,"draft_model_path":"../draft.gguf"}}),
            json!({"model_path":target,"dflash2":{"enabled":true,"supported":true,"draft_model_path":draft}}),
            json!({"model_path":root.join("other.gguf"),"dflash2":{"enabled":true,"draft_model_path":draft}}),
        ] {
            assert!(parse(invalid).is_err());
        }
        fs::remove_dir_all(root).unwrap();
    }
}
