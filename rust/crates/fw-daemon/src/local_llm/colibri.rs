//! The Windows Qwen manager owns GPU admission, authentication and idle unload.
//! Only its fixed loopback profile is eligible. Custom settings use llama.cpp.
use super::*;

pub(super) const MODEL: &str = "qwen4-35b-a3b-colibri";
pub(super) const RUNTIME: &str = "Colibri";
const UNAVAILABLE: &str =
    "The Colibri installation is incomplete. Check its manager, model link and both GGUF shards.";
const MANAGER: &str = "tools/qwen4_local_warm_server.py";
const MODEL_ROOT: &str = "models/qwen4-35b-abliterated";
const FIRST: &str = "Qwen4-35B-A3B-abliterated-UD-IQ4_XS-00001-of-00002.gguf";

pub(super) struct Profile {
    manager: PathBuf,
    model: PathBuf,
}

fn validate_link(manifest: &Path, first: &Path) -> io::Result<()> {
    let data = read(manifest, MAX_CONFIG_BYTES)?;
    let link: Value = serde_json::from_slice(data.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&data))?;
    let invalid = || io::Error::from(io::ErrorKind::InvalidData);
    let shard = Path::new(link["gguf"].as_str().ok_or_else(invalid)?);
    if link["format"] != "colibri-gguf-v1"
        || link["mode"] != "link"
        || link["parts"] != 2
        || shard.components().next() != first.components().next()
    {
        return Err(invalid());
    }
    validate_regular_file_path(first)?;
    validate_regular_file_path(shard)?;
    if fs::canonicalize(shard)? != fs::canonicalize(first)? {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn profile(root: &Path, config: &Config) -> Result<Option<Profile>, ApiError> {
    if !cfg!(windows) || *config != Config::default() {
        return Ok(None);
    }
    let manager = root.join(MANAGER);
    let base = root.join(MODEL_ROOT);
    let model = base.join("UD-IQ4_XS.colibri");
    let unavailable = || ApiError(409, "colibri_unavailable", UNAVAILABLE);
    let backend = std::env::var_os("QWEN4_BACKEND");
    if let Some(backend) = &backend {
        if backend.eq_ignore_ascii_case("llama") {
            return Ok(None);
        }
        if !backend.eq_ignore_ascii_case("colibri") {
            return Err(unavailable());
        }
    }
    if !model.try_exists().map_err(|_| unavailable())? {
        if backend.is_some()
            || (manager.try_exists().map_err(|_| unavailable())?
                && root
                    .join("tools/colibri")
                    .try_exists()
                    .map_err(|_| unavailable())?)
        {
            return Err(unavailable());
        }
        return Ok(None);
    }
    let first = base.join("UD-IQ4_XS").join(FIRST);
    validate_link(&model.join("gguf.json"), &first).map_err(|_| unavailable())?;
    for file in [
        manager.clone(),
        root.join("tools/gpu_swap_lock.py"),
        root.join("tools/colibri/v2.4.0-base/coli.cmd"),
        root.join("tools/colibri/v2.4.0-base/coli"),
        model.join("config.json"),
        model.join("tokenizer.json"),
        first.with_file_name(FIRST.replace("-00001-", "-00002-")),
    ] {
        validate_regular_file_path(&file).map_err(|_| unavailable())?;
    }
    Ok(Some(Profile { manager, model }))
}

impl Profile {
    pub(super) fn files(&self) -> Files {
        Files {
            binary: Some(self.manager.clone()),
            model: Some(self.model.clone()),
        }
    }

    pub(super) fn command(&self) -> Result<Command, ApiError> {
        let home = crate::cli_paths::default_fw_dir().ok_or(ApiError(
            409,
            "colibri_unavailable",
            UNAVAILABLE,
        ))?;
        self.command_in(&home, std::env::var_os("PATH").as_deref())
    }

    fn command_in(&self, home: &Path, path: Option<&std::ffi::OsStr>) -> Result<Command, ApiError> {
        use crate::cli_paths::{ResolvedCliTarget, resolve_cli_target};
        let unavailable = || ApiError(409, "colibri_unavailable", UNAVAILABLE);
        if self.manager != home.join(MANAGER) {
            return Err(unavailable());
        }
        let target = resolve_cli_target("python", path);
        let Some(ResolvedCliTarget::Direct(python)) = target else {
            return Err(ApiError(
                409,
                "python_unavailable",
                "Colibri requires a local Python executable.",
            ));
        };
        validate_regular_file_path(&python).map_err(|_| unavailable())?;
        let mut command =
            fw_core::child_env::command(python, fw_core::child_env::Child::ModelRuntime);
        command
            .args([
                "-I",
                "-B",
                "-S",
                "-X",
                "utf8",
                "-c",
                include_str!("colibri_foreground.py"),
            ])
            .arg(MODEL)
            .env("QWEN4_BACKEND", "colibri")
            .current_dir(home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        Ok(command)
    }
}

#[cfg(windows)]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::temp_root;

    #[test]
    fn link_accepts_utf8_bom_and_windows_path_casing() {
        let root = crate::storage::tests::TempDir::new("fw-colibri-link");
        let first = root.path().join(FIRST);
        fs::write(&first, "GGUF").unwrap();
        let manifest = root.path().join("gguf.json");
        let link = json!({
            "format": "colibri-gguf-v1", "mode": "link", "parts": 2,
            "gguf": root.path().join(FIRST.to_ascii_lowercase())
        });
        fs::write(&manifest, format!("\u{feff}{link}")).unwrap();
        validate_link(&manifest, &first).unwrap();
    }

    #[test]
    fn default_card_uses_linked_colibri_profile_instead_of_shard_one() {
        let root = temp_root("fw-local-llm-colibri");
        let base = root.join("models/qwen4-35b-abliterated");
        let linked = base.join("UD-IQ4_XS.colibri");
        let first = base.join("UD-IQ4_XS/Qwen4-35B-A3B-abliterated-UD-IQ4_XS-00001-of-00002.gguf");
        let second = base.join("UD-IQ4_XS/Qwen4-35B-A3B-abliterated-UD-IQ4_XS-00002-of-00002.gguf");
        fs::create_dir_all(first.parent().unwrap()).unwrap();
        fs::create_dir_all(&linked).unwrap();
        fs::create_dir_all(root.join("tools/colibri/v2.4.0-base")).unwrap();
        for name in [
            "qwen4_local_warm_server.py",
            "gpu_swap_lock.py",
            "colibri/v2.4.0-base/coli.cmd",
            "colibri/v2.4.0-base/coli",
        ] {
            fs::write(root.join("tools").join(name), "").unwrap();
        }
        for name in ["config.json", "tokenizer.json"] {
            fs::write(linked.join(name), "{}").unwrap();
        }
        for shard in [&first, &second] {
            fs::write(shard, "GGUF").unwrap();
        }
        let manifest = linked.join("gguf.json");
        fs::write(
            &manifest,
            json!({"format":"colibri-gguf-v1","mode":"link","parts":2,"gguf":first}).to_string(),
        )
        .unwrap();
        let snapshot = |config, probe| status(&root, &State::default(), config, Some(probe), false);
        let auto = snapshot(Config::default(), Probe::Closed);
        assert_eq!(auto["model_name"], "qwen4-35b-a3b-colibri");
        assert_eq!(auto["runtime"], "Colibri");
        assert_eq!(auto["model_label"], "Qwen4 35B A3B · Colibri");
        assert_eq!(auto["status"], "stopped");
        assert_eq!(auto["can_start"], false);
        assert_eq!(auto["message"], UNAVAILABLE);
        assert_eq!(auto["port"], 8096);
        assert_eq!(auto["resolved_model_path"], json!(linked));
        assert_eq!(
            auto["resolved_binary_path"],
            json!(root.join("tools/qwen4_local_warm_server.py"))
        );
        let external = snapshot(Config::default(), Probe::Healthy);
        assert_eq!(external["external"], true);
        assert!(external["model_name"].is_null() && external["runtime"].is_null());
        for custom in [
            Config {
                model_path: Some(first.clone()),
                ..Config::default()
            },
            Config {
                alias: Some("custom".into()),
                ..Config::default()
            },
            Config {
                extra_args: vec!["--jinja".into()],
                ..Config::default()
            },
            Config {
                port: 8181,
                ..Config::default()
            },
        ] {
            let actual = snapshot(custom, Probe::Closed);
            assert_ne!(actual["runtime"], "Colibri");
            assert_eq!(
                Path::new(actual["resolved_model_path"].as_str().unwrap()),
                first
            );
        }
        fs::write(
            &manifest,
            json!({"format":"colibri-gguf-v1","mode":"link","parts":2,"gguf":second}).to_string(),
        )
        .unwrap();
        let invalid = snapshot(Config::default(), Probe::Closed);
        assert_eq!(invalid["can_start"], false);
        assert!(invalid["model_name"].is_null());
        assert!(invalid["message"].as_str().unwrap().contains("Colibri"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn launch_requires_default_manager_and_python() {
        let root = temp_root("fw-local-llm-launch");
        let profile = Profile {
            manager: root.join(MANAGER),
            model: root.join("unused"),
        };
        assert_eq!(
            profile.command_in(&root.join("other"), None).unwrap_err().1,
            "colibri_unavailable"
        );
        assert_eq!(
            profile.command_in(&root, None).unwrap_err().1,
            "python_unavailable"
        );
        assert_eq!(parse_config(b"{}").unwrap(), Config::default());
    }

    #[test]
    fn foreground_manager_keeps_its_child_in_the_orbis_job() {
        let root = temp_root("fw-local-llm-owner");
        fs::create_dir_all(root.join("tools")).unwrap();
        let profile = Profile {
            manager: root.join(MANAGER),
            model: root.join("unused"),
        };
        let ready = root.join("ready");
        // The real service uses breakaway when allowed, retrying inside a
        // non-breakaway job. Reproduce that boundary with an inert listener.
        fs::write(&profile.manager, r#"
import pathlib, subprocess, sys, types
MODEL = "qwen4-35b-a3b-colibri"
PORT = 8096
LOCK_ROOT = pathlib.Path.cwd()
swap = types.SimpleNamespace(
    qwen_owner=lambda root: {"backend":"colibri"},
    qwen_process=lambda state, rows: rows[0],
    processes=lambda: [{"ProcessId":child.pid}],
)
def start():
    global child
    code = """import socket, pathlib, time
s = socket.socket()
s.bind(('127.0.0.1', 0))
s.listen()
pathlib.Path('port').write_text(str(s.getsockname()[1]))
pathlib.Path('port').rename('ready')
time.sleep(15)"""
    cmd = [sys.executable, "-I", "-B", "-c", code]
    flags = subprocess.DETACHED_PROCESS | subprocess.CREATE_NEW_PROCESS_GROUP | subprocess.CREATE_NO_WINDOW
    try:
        child = subprocess.Popen(cmd, creationflags=flags | subprocess.CREATE_BREAKAWAY_FROM_JOB)
    except PermissionError:
        child = subprocess.Popen(cmd, creationflags=flags)
    return {"status":"started", "pid":child.pid}
"#).unwrap();
        let mut command = profile
            .command_in(&root, std::env::var_os("PATH").as_deref())
            .unwrap();
        let mut child = ChildGuard::spawn_in_tree(&mut command).unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        while !ready.exists() && Instant::now() < deadline {
            assert!(
                child.try_wait_exited().unwrap().is_none(),
                "manager exited before readiness"
            );
            thread::sleep(Duration::from_millis(STOP_POLL_INTERVAL_MS));
        }
        let port = fs::read_to_string(ready).unwrap().parse::<u16>().unwrap();
        let endpoint = Endpoint::from_config(&Config {
            port,
            ..Config::default()
        });
        let pid = child.child_mut().id();
        let mut state = State {
            managed: Some(Managed {
                pid,
                child,
                endpoint,
                started_at: Utc::now(),
                model_name: MODEL.into(),
                runtime: RUNTIME,
            }),
            ..State::default()
        };
        assert!(
            endpoint
                .connect(Instant::now() + Duration::from_secs(1))
                .unwrap()
                .is_some()
        );
        stop_managed(&mut state).unwrap();
        assert!(state.managed.is_none());
        fs::remove_dir_all(root).unwrap();
    }
}
