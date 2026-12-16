//! User-authorized, explicit-only CLI targets. No shell or batch shim fallback.
use crate::{
    http::{Response, error, json_response, parse_json_body_with_limit},
    provider_ingest::CustomProviderStore,
    storage::{
        atomic, ensure_dir_no_reparse, read, regular_exists_no_follow, verify_dir_no_reparse,
    },
    threads::validate_model,
    web_host_routes::{
        CLI_PROMPT_TIMEOUT, MAX_CLI_PROMPT_OUTPUT_BYTES, PromptError, PromptExecutionOutput,
        PromptExecutor, ResolvedPromptRequest, is_forbidden_model,
    },
};
use fw_core::harness_adapter::is_user_harness_id;
use fw_meters::ChildGuard;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    env,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

const FILE: &str = "custom-harnesses.json";
const MAX_HARNESSES: usize = 32;
const MAX_ARGS: usize = 32;
const MAX_ARG_BYTES: usize = 2048;
const MAX_NAME_BYTES: usize = 96;
const MAX_COMMAND_BYTES: usize = 1024;
const MAX_PROMPT_ARG_BYTES: usize = 8192;
pub(crate) const MAX_BODY_BYTES: usize = 16 * 1024;
const MAX_FILE_BYTES: usize = MAX_HARNESSES * MAX_BODY_BYTES;
const POLL: Duration = Duration::from_millis(20);
static STORE: Mutex<()> = Mutex::new(());

#[derive(Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Mode {
    #[default]
    Stdin,
    Arg,
}

fn enabled() -> bool {
    true
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Harness {
    id: String,
    name: String,
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    prompt_mode: Mode,
    default_model: Option<String>,
    #[serde(default = "enabled")]
    enabled: bool,
    supports_tools: bool,
}

fn valid_command(raw: &str) -> bool {
    let path = Path::new(raw);
    let Some(file) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let lower = file.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    raw.len() <= MAX_COMMAND_BYTES
        && !raw.chars().any(char::is_control)
        && !raw.contains(['|', '&', ';', '<', '>', '"', '\x60', '$', '%', '*', '?'])
        && !raw.starts_with(r"\\")
        && !raw.starts_with("//")
        && (path.is_absolute()
            || raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b)))
        && !file.ends_with([' ', '.'])
        && !file.starts_with('-')
        && !lower.ends_with(".bat")
        && !lower.ends_with(".cmd")
        && !matches!(
            stem,
            "cmd"
                | "powershell"
                | "pwsh"
                | "sh"
                | "bash"
                | "dash"
                | "zsh"
                | "fish"
                | "ksh"
                | "wscript"
                | "cscript"
        )
}

fn executable(path: PathBuf) -> Option<PathBuf> {
    let meta = path.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return None;
        }
    }
    let resolved = path.canonicalize().ok()?;
    valid_command(resolved.file_name()?.to_str()?).then_some(resolved)
}

fn resolve(command: &str) -> Option<PathBuf> {
    let mut path = PathBuf::from(command);
    if cfg!(windows) && !command.to_ascii_lowercase().ends_with(".exe") {
        path.as_mut_os_string().push(".exe");
    }
    if path.is_absolute() {
        return executable(path);
    }
    env::split_paths(&env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .find_map(|dir| executable(dir.join(&path)))
}

fn model_ok(model: &str) -> bool {
    validate_model(model).is_ok() && !is_forbidden_model(model)
}

impl Harness {
    fn valid(&self) -> bool {
        is_user_harness_id(&self.id)
            && !self.name.trim().is_empty()
            && self.name.len() <= MAX_NAME_BYTES
            && !self.name.chars().any(char::is_control)
            && valid_command(&self.command)
            && self.args.len() <= MAX_ARGS
            && self
                .args
                .iter()
                .all(|a| a.len() <= MAX_ARG_BYTES && !a.chars().any(char::is_control))
            && self
                .args
                .iter()
                .map(|a| a.matches("{prompt}").count())
                .sum::<usize>()
                == usize::from(self.prompt_mode == Mode::Arg)
            && self.default_model.as_deref().is_none_or(model_ok)
    }
}

fn unavailable() -> Response {
    error(503, "harness_store_unavailable")
}
fn load(dir: &Path) -> Result<Vec<Harness>, Response> {
    verify_dir_no_reparse(dir).map_err(|_| unavailable())?;
    let path = dir.join(FILE);
    if !regular_exists_no_follow(&path).map_err(|_| unavailable())? {
        return Ok(vec![]);
    }
    let bytes = read(&path, MAX_FILE_BYTES).map_err(|_| unavailable())?;
    let list: Vec<Harness> = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    if list.len() > MAX_HARNESSES
        || list
            .iter()
            .enumerate()
            .any(|(i, h)| !h.valid() || list[..i].iter().any(|x| x.id == h.id))
    {
        return Err(unavailable());
    }
    Ok(list)
}

pub(crate) fn respond(
    store: Option<&CustomProviderStore>,
    method: &str,
    query: Option<&str>,
    body: &[u8],
) -> Response {
    let Some(store) = store else {
        return unavailable();
    };
    let dir = store.state_dir();
    let Ok(lock) = STORE.lock() else {
        return unavailable();
    };
    if ensure_dir_no_reparse(dir).is_err() {
        return unavailable();
    }
    let mut list = match load(dir) {
        Ok(v) => v,
        Err(e) => return e,
    };
    match method {
        "GET" => {}
        "POST" => {
            let h: Harness = match parse_json_body_with_limit(body, MAX_BODY_BYTES) {
                Ok(h) => h,
                Err(e) => return e,
            };
            if !h.valid() {
                return error(400, "invalid_harness");
            }
            if let Some(old) = list.iter_mut().find(|x| x.id == h.id) {
                *old = h
            } else if list.len() >= MAX_HARNESSES {
                return error(409, "harness_limit");
            } else {
                list.push(h)
            }
        }
        "DELETE" => {
            let Some(id) = query
                .and_then(|q| q.strip_prefix("id="))
                .filter(|id| is_user_harness_id(id))
            else {
                return error(400, "invalid_harness_id");
            };
            let Some(i) = list.iter().position(|h| h.id == id) else {
                return error(404, "unknown_harness");
            };
            list.remove(i);
        }
        _ => return error(405, "method_not_allowed"),
    }
    if method != "GET" {
        let Ok(bytes) = serde_json::to_vec(&list) else {
            return unavailable();
        };
        if bytes.len() > MAX_FILE_BYTES {
            return error(413, "harness_store_full");
        }
        if atomic(&dir.join(FILE), &bytes, None).is_err() {
            return unavailable();
        }
    }
    drop(lock);
    let rows: Vec<_> = list
        .into_iter()
        .map(|h| json!({"harness":h,"installed":resolve(&h.command).is_some()}))
        .collect();
    json_response(200, &json!({"harnesses":rows}))
}

pub(crate) fn lookup(
    dir: Option<&Path>,
    provider: Option<&str>,
) -> Result<Option<Harness>, Response> {
    let Some(raw) = provider else { return Ok(None) };
    let explicit = raw.strip_prefix("harness:");
    let id = explicit.unwrap_or(raw);
    if !is_user_harness_id(id) {
        return if explicit.is_some() {
            Err(error(400, "invalid_harness_id"))
        } else {
            Ok(None)
        };
    }
    let Some(dir) = dir else {
        return if explicit.is_some() {
            Err(error(401, "unauthorized"))
        } else {
            Ok(None)
        };
    };
    match load(dir)?.into_iter().find(|h| h.id == id) {
        Some(h) if !h.enabled => Err(error(403, "harness_disabled")),
        None if explicit.is_some() => Err(error(404, "unknown_harness")),
        h => Ok(h),
    }
}

fn failed() -> PromptError {
    PromptError::Backend("harness execution failed".into())
}

impl Harness {
    fn run(
        &self,
        prompt: &str,
        model: Option<&str>,
        timeout: Duration,
        handoff: &mut dyn FnMut(),
    ) -> Result<String, PromptError> {
        if !self.enabled
            || !self.valid()
            || model.is_some_and(|m| !model_ok(m))
            || prompt.contains('\0')
            || (self.prompt_mode == Mode::Arg && prompt.len() > MAX_PROMPT_ARG_BYTES)
            || (model.is_none() && self.args.iter().any(|a| a.contains("{model}")))
        {
            return Err(PromptError::InvalidInput("invalid harness input".into()));
        }
        let program = resolve(&self.command)
            .ok_or_else(|| PromptError::Unavailable("harness not installed".into()))?;
        let mut cmd = Command::new(program);
        cmd.args(self.args.iter().map(|a| {
            a.replace("{model}", model.unwrap_or_default())
                .replace("{prompt}", prompt)
        }))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .stdin(if self.prompt_mode == Mode::Stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(crate::web_host_routes::CREATE_NO_WINDOW);
        }
        let mut child = ChildGuard::spawn_in_tree(&mut cmd).map_err(|_| failed())?;
        handoff();
        let start = Instant::now();
        let out = child.child_mut().stdout.take().ok_or_else(failed)?;
        // Drain concurrently so a full pipe in either direction cannot defeat the deadline.
        let reader = thread::Builder::new()
            .spawn(move || {
                let mut bytes = Vec::new();
                out.take(MAX_CLI_PROMPT_OUTPUT_BYTES as u64 + 1)
                    .read_to_end(&mut bytes)?;
                Ok::<_, std::io::Error>(bytes)
            })
            .map_err(|_| failed())?;
        let writer = if let Some(mut input) = child.child_mut().stdin.take() {
            let bytes = prompt.as_bytes().to_vec();
            Some(
                thread::Builder::new()
                    .spawn(move || input.write_all(&bytes))
                    .map_err(|_| failed())?,
            )
        } else {
            None
        };
        loop {
            if start.elapsed() >= timeout {
                return Err(PromptError::Timeout("harness timed out".into()));
            }
            if let Some(status) = child.try_wait_exited().map_err(|_| failed())? {
                if !status.success() {
                    return Err(PromptError::Backend(format!(
                        "harness exit {}",
                        status.code().unwrap_or(-1)
                    )));
                }
                if reader.is_finished()
                    && writer.as_ref().is_none_or(thread::JoinHandle::is_finished)
                {
                    break;
                }
            }
            thread::sleep(POLL);
        }
        if let Some(writer) = writer {
            writer.join().map_err(|_| failed())?.map_err(|_| failed())?
        }
        let bytes = reader.join().map_err(|_| failed())?.map_err(|_| failed())?;
        if bytes.len() > MAX_CLI_PROMPT_OUTPUT_BYTES {
            return Err(failed());
        }
        let reply = String::from_utf8(bytes).map_err(|_| failed())?;
        if reply.trim().is_empty() {
            return Err(failed());
        }
        Ok(reply)
    }
}

impl PromptExecutor for Harness {
    fn execute(&self, r: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
        self.execute_with_handoff(r, None, None, &mut || {})
    }

    fn execute_with_handoff(
        &self,
        r: &ResolvedPromptRequest,
        _trace: Option<&crate::web_host_routes::PromptTraceStore>,
        _policy: Option<&crate::auto_router::AutoRoutePolicy>,
        handoff: &mut dyn FnMut(),
    ) -> Result<PromptExecutionOutput, PromptError> {
        let model = r.model.as_deref().or(self.default_model.as_deref());
        let reply = self.run(&r.prompt, model, CLI_PROMPT_TIMEOUT, handoff)?;
        Ok(PromptExecutionOutput {
            reply,
            provider: format!("harness:{}", self.id),
            model: model.unwrap_or("default").into(),
            latency_ms: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        http::Snapshot,
        storage::tests::temp_root,
        web_host_routes::{WebHostConfig, respond_api_prompt},
    };
    use serde_json::Value;

    fn fixture() -> Value {
        json!({"id":"my-aider","name":"My CLI","command":if cfg!(windows){"python"}else{"python3"},
 "args":["-I","-c","import sys; print('echo=' + sys.stdin.read())"],"supports_tools":false})
    }

    #[test]
    fn rejects_reserved_ids_and_unsafe_commands() {
        let mut value = fixture();
        for id in [
            "auto",
            "claude",
            "codex",
            "codex_api",
            "gemini",
            "agy",
            "local",
            "qwen4",
            "bad--slug",
            "Upper",
        ] {
            value["id"] = json!(id);
            assert!(
                !serde_json::from_value::<Harness>(value.clone())
                    .unwrap()
                    .valid(),
                "{id}"
            );
        }
        let mut value = fixture();
        for command in [
            "cmd.exe",
            "sh",
            "/bin/bash",
            "../tool",
            "agent.cmd",
            "tool;echo",
            "tool\n",
            "tool\0",
            "tool | echo",
        ] {
            value["command"] = json!(command);
            assert!(
                !serde_json::from_value::<Harness>(value.clone())
                    .unwrap()
                    .valid(),
                "{command}"
            );
        }
    }

    #[test]
    fn persist_toggle_test_and_delete() {
        let dir = temp_root("orbis-harness-crud");
        let store = CustomProviderStore::new(&dir);
        let mut value = fixture();
        value["command"] = json!("orbis-no-such-program-9184");
        let save = |v: &Value| respond(Some(&store), "POST", None, &serde_json::to_vec(v).unwrap());
        assert_eq!(save(&value).status, 200);
        let response = respond(Some(&store), "GET", None, &[]);
        let data: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(data["harnesses"][0]["installed"], false);
        assert_eq!(data["harnesses"][0]["harness"]["enabled"], true);
        value["name"] = json!("Edited");
        value["enabled"] = json!(false);
        assert_eq!(save(&value).status, 200);
        let list = load(&dir).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "Edited");
        assert!(matches!(lookup(Some(&dir),Some("my-aider")),Err(r) if r.status==403));
        assert_eq!(
            respond(Some(&store), "DELETE", Some("id=my-aider"), &[]).status,
            200
        );
        assert!(load(&dir).unwrap().is_empty());
    }

    #[test]
    fn prompt_round_trip() {
        let dir = temp_root("orbis-harness-prompt");
        let store = CustomProviderStore::new(&dir);
        assert_eq!(
            respond(
                Some(&store),
                "POST",
                None,
                &serde_json::to_vec(&fixture()).unwrap()
            )
            .status,
            200
        );
        let mut cfg = WebHostConfig::new();
        let snap = Snapshot {
            status: &json!({}),
            providers: &json!({}),
        };
        for provider in ["harness:my-aider", "my-aider"] {
            let body = serde_json::to_vec(&json!({"provider":provider,"prompt":"hello & goodbye"}))
                .unwrap();
            if provider.starts_with("harness:") {
                assert_eq!(
                    respond_api_prompt(None, &body, &snap, Some(&cfg), chrono::Utc::now()).status,
                    401
                );
                cfg.harness_dir = Some(dir.clone());
            }
            let r = respond_api_prompt(None, &body, &snap, Some(&cfg), chrono::Utc::now());
            let data: Value = serde_json::from_slice(&r.body).unwrap();
            assert_eq!(r.status, 200, "{data}");
            assert!(
                data["reply"]
                    .as_str()
                    .is_some_and(|s| s.contains("echo=hello & goodbye")),
                "{data}"
            );
        }
    }

    #[test]
    fn bounded_execution_and_literal_args() {
        let mut h: Harness = serde_json::from_value(fixture()).unwrap();
        h.args[2] = "import time; time.sleep(30)".into();
        assert!(matches!(
            h.run("x", None, Duration::from_millis(100), &mut || {}),
            Err(PromptError::Timeout(_))
        ));
        h.args[2] = "import sys; sys.exit(7)".into();
        assert!(
            matches!(h.run("x",None,CLI_PROMPT_TIMEOUT,&mut || {}),Err(PromptError::Backend(e)) if e=="harness exit 7")
        );
        h.args[2] = "import sys; print(sys.argv[1:])".into();
        h.args.extend(["{model}".into(), "{prompt}".into()]);
        h.prompt_mode = Mode::Arg;
        assert_eq!(
            h.run("a & b {model}", Some("test-1"), CLI_PROMPT_TIMEOUT, &mut || {})
                .unwrap()
                .trim(),
            "['test-1', 'a & b {model}']"
        );
    }
}
