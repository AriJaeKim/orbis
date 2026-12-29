use crate::{default_skill_dir, invalid_args, json_strict, ok_out, path_safety, CliOutput};
use fw_hooks::registry::{self, Client, HookMode, ShimArg, SHIM_BINARY, STATUS_LINE};
use serde_json::{json, Value};
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
};

const HELP: &str = concat!(
    "Usage: fleet-watch hooks install --client claude|codex|antigravity ",
    "[--dry-run] [--module NAME] [--skill-dir DIR] [--host-home DIR]\n",
    "       fleet-watch hooks doctor [OPTIONS]\n",
    "       fleet-watch hooks repair [--dry-run | --apply] [OPTIONS]\n",
    "Options: --skill-dir DIR, --host-home DIR, --t3-providers-dir DIR\n",
    "Install defaults to usage_hook and registers supported events.\n",
    "Guards use hooks-config.json and migrate legacy hooks.json entries.\n",
    "Use a durable skill directory outside ephemeral worktrees.\n",
    "Doctor checks Claude, Codex, Antigravity and T3. It exits 1 for\n",
    "missing targets, ephemeral paths or unreadable settings.\n",
    "Repair previews installed adapters, feature tools and shims.\n",
    "Use --apply to back up each file before writing changes.\n",
    "Install fw-hook-shim in the skill bin directory, beside the CLI, or on PATH."
);
const DEFAULT_MODULE: &str = "usage_hook";
/// Upper bound on an existing client hook file read before editing (2 MB).
pub(crate) const MAX_CLIENT_FILE_BYTES: usize = 2_000_000;
/// Characters a command path may not contain inside the quoted shim argument.
const UNSAFE_PATH_CHARS: &str = "\"$\u{60}%!";

pub(crate) fn run(args: &[String]) -> CliOutput {
    if args.iter().any(|a| matches!(a.as_str(), "-h" | "--help")) {
        return ok_out(HELP.into());
    }
    if args.first().map(String::as_str) == Some("doctor") {
        return crate::hooks_doctor::run(&args[1..], HELP);
    }
    if args.first().map(String::as_str) == Some("repair") {
        return crate::hooks_doctor::run_repair(&args[1..], HELP);
    }
    match install(args) {
        Ok(s) => ok_out(s),
        Err(e) => invalid_args(&format!("hooks: {e}"), false),
    }
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

pub(crate) type BoxResult<T> = Result<T, Box<dyn std::error::Error>>;

struct Request {
    client: Client,
    mode: &'static HookMode,
    home: Option<PathBuf>,
    skill: PathBuf,
    dry: bool,
}

pub(crate) fn option_value(value: Option<&str>) -> Option<&str> {
    value.filter(|s| !s.trim().is_empty() && !s.starts_with('-'))
}

#[test]
fn install_requires_a_value_before_dry_run() {
    for flag in ["--skill-dir", "--host-home", "--module"] {
        for value in ["--dry-run", "-x", ""] {
            let args = ["install", "--client", "codex", flag, value].map(String::from);
            assert!(parse(&args).is_err());
            assert!(parse(&args[..4]).is_err());
        }
    }
}

fn parse(args: &[String]) -> BoxResult<Request> {
    let mut args = args.iter().map(String::as_str);
    if args.next() != Some("install") {
        return Err(HELP.into());
    }
    let (mut client, mut home, mut skill, mut module, mut dry) = (None, None, None, None, false);
    while let Some(flag) = args.next() {
        match flag {
            "--client" if client.is_none() => client = Some(option_value(args.next()).ok_or(HELP)?),
            "--host-home" if home.is_none() => home = Some(PathBuf::from(option_value(args.next()).ok_or(HELP)?)),
            "--skill-dir" if skill.is_none() => {
                skill = Some(PathBuf::from(option_value(args.next()).ok_or(HELP)?))
            }
            "--module" if module.is_none() => module = Some(option_value(args.next()).ok_or(HELP)?),
            "--dry-run" => dry = true,
            _ => return Err(HELP.into()),
        }
    }
    let client = Client::parse(client.ok_or(HELP)?).ok_or(HELP)?;
    let mode = registry::find(module.unwrap_or(DEFAULT_MODULE))
        .filter(|m| m.supports(client))
        .ok_or("unsupported module or client")?;
    Ok(Request {
        client,
        mode,
        home,
        skill: skill.unwrap_or_else(default_skill_dir),
        dry,
    })
}

fn shim_command(skill: &Path) -> BoxResult<String> {
    let name = format!("{SHIM_BINARY}{}", env::consts::EXE_SUFFIX);
    let sibling = env::current_exe().ok().and_then(|p| p.parent().map(Path::to_owned));
    let path = env::var_os("PATH").unwrap_or_default();
    let dirs = std::iter::once(std::path::absolute(skill)?.join("bin"))
        .chain(sibling)
        .chain(env::split_paths(&path).filter(|p| p.is_absolute()));
    for dir in dirs {
        let shim = dir.join(&name);
        if !shim.is_file() || registry::ephemeral_worktree_root(&shim).is_some() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if fs::metadata(&shim)?.permissions().mode() & 0o111 == 0 {
                continue;
            }
        }
        return quoted_path(&shim);
    }
    Ok(SHIM_BINARY.into())
}

fn quoted_path(target: &Path) -> BoxResult<String> {
    let target = std::path::absolute(target)?;
    let target = target.to_str().ok_or("non-UTF8 path")?;
    if target
        .chars()
        .any(|c| c.is_control() || UNSAFE_PATH_CHARS.contains(c))
        || target.ends_with('\\')
    {
        return Err("unsafe command path".into());
    }
    Ok(format!("\"{target}\""))
}

/// Commands this install manages for one module.
struct Managed {
    /// The command to register.
    canonical: String,
    /// This installation's legacy `--config <skill>/hooks.json` command (guards only).
    legacy: Option<String>,
}

// The shim can move during upgrades. Only the executable may change, never
// the module, target file, flag order or other arguments.
fn same_shim_args(command: &str, expected: &str) -> bool {
    use fw_core::context_precedence::hook_command::arguments;
    match (arguments(command), arguments(expected)) {
        (Some(old), Some(new)) => old.eq(new),
        _ => false,
    }
}

fn entry_commands(list: &[Value]) -> impl Iterator<Item = &str> {
    list.iter()
        .flat_map(|g| g["hooks"].as_array().into_iter().flatten())
        .filter_map(|e| e["command"].as_str())
}

/// Register one event and return how many legacy entries were migrated.
///
/// Conflict detection runs first and on its own: any entry for this module that is
/// neither the canonical command nor this installation's exact legacy command refuses
/// the install. Legacy entries are rewritten in place, so matchers, timeouts and other
/// hooks in their group are kept.
fn register_event(
    list: &mut Vec<Value>,
    entry: &Value,
    managed: &Managed,
    module: &str,
) -> BoxResult<usize> {
    let marker = format!("--module {module} ");
    let is_legacy = |cmd: &str| managed.legacy.as_deref().is_some_and(|old| same_shim_args(cmd, old));
    if entry_commands(list)
        .any(|c| c.contains(&marker) && !same_shim_args(c, &managed.canonical) && !is_legacy(c))
    {
        return Err("conflicting module registration".into());
    }
    let mut migrated = 0;
    let mut registered = false;
    for group in list.iter_mut() {
        let Some(entries) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
            continue;
        };
        // Each matcher selects its own tools. Only a copy in this same group
        // can replace a relocated or legacy command without losing coverage.
        let mut present = entries.iter().any(|e| e["command"] == managed.canonical);
        entries.retain_mut(|e| {
            let Some(cmd) = e["command"].as_str() else { return true };
            if cmd == managed.canonical || (!same_shim_args(cmd, &managed.canonical) && !is_legacy(cmd)) {
                return true;
            }
            migrated += usize::from(is_legacy(cmd));
            // A second managed copy would run the module twice: drop it.
            if present {
                return false;
            }
            e["command"] = json!(managed.canonical);
            present = true;
            true
        });
        registered |= present;
    }
    if !registered {
        list.push(json!({"hooks":[entry]}));
    }
    Ok(migrated)
}

fn register_antigravity(
    doc: &mut Value,
    module: &str,
    events: &[&str],
    entry: &Value,
    managed: &Managed,
) -> BoxResult<usize> {
    let root = doc.as_object_mut().ok_or("invalid client JSON")?;
    let mut migrated = 0;
    // Older CLI versions wrote a Claude group with a generated name. Remove
    // only those entries, leaving custom commands and sibling groups alone.
    let old_name = format!("fw-{module}");
    if let Some(old) = root.get_mut("hooks").and_then(Value::as_object_mut) {
        for event in events {
            let prior = if *event == registry::PRE_INVOCATION {
                registry::USER_PROMPT_SUBMIT
            } else {
                *event
            };
            let Some(groups) = old.get_mut(prior).and_then(Value::as_array_mut) else {
                continue;
            };
            groups.retain_mut(|group| {
                let Some(handlers) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                    return true;
                };
                let before = handlers.len();
                handlers.retain(|handler| {
                    if handler["name"] != old_name {
                        return true;
                    }
                    let Some(cmd) = handler["command"].as_str() else { return true };
                    let legacy = managed.legacy.as_deref().is_some_and(|old| same_shim_args(cmd, old));
                    migrated += usize::from(legacy);
                    !legacy && !same_shim_args(cmd, &managed.canonical)
                });
                before == 0 || !handlers.is_empty()
            });
            if groups.is_empty() {
                old.remove(prior);
            }
        }
        if old.is_empty() {
            root.remove("hooks");
        }
    }
    let pack = root.entry(format!("fleet-watch:{module}"))
        .or_insert_with(|| json!({"enabled": true}))
        .as_object_mut().ok_or("invalid Antigravity pack")?;
    if !pack.entry("enabled").or_insert(json!(true)).is_boolean() {
        return Err("invalid Antigravity enabled flag".into());
    }
    for event in events {
        let handlers = |command: &Value| {
            if *event == registry::PRE_TOOL_USE {
                json!([{"matcher":"*", "hooks":[command]}])
            } else {
                json!([command])
            }
        };
        let wanted = handlers(entry);
        let slot = pack.entry(*event).or_insert_with(|| wanted.clone());
        if *slot != wanted {
            let old = if *event == registry::PRE_TOOL_USE {
                &slot[0]["hooks"][0]
            } else {
                &slot[0]
            };
            let cmd = old["command"].as_str().unwrap_or_default();
            if !same_shim_args(cmd, &managed.canonical)
                || *slot != handlers(&json!({"type":"command", "command":cmd}))
            {
                return Err("conflicting Antigravity registration".into());
            }
            *slot = wanted;
        }
    }
    Ok(migrated)
}

fn apply(
    doc: &mut Value,
    req: &Request,
    entry: &Value,
    managed: &Managed,
) -> BoxResult<(Vec<&'static str>, usize)> {
    let events = req.mode.supported_events(req.client);
    if events == [STATUS_LINE] {
        if let Some(old) = doc.get(STATUS_LINE) {
            let cmd = old["command"].as_str().unwrap_or_default();
            if !same_shim_args(cmd, &managed.canonical) || *old != json!({"type":"command", "command":cmd}) {
                return Err("statusLine already configured".into());
            }
        }
        doc[STATUS_LINE] = entry.clone();
        return Ok((events, 0));
    }
    if req.client == Client::Antigravity {
        let migrated = register_antigravity(doc, req.mode.name, &events, entry, managed)?;
        return Ok((events, migrated));
    }
    let hooks = doc
        .as_object_mut()
        .ok_or("invalid client JSON")?
        .entry("hooks")
        .or_insert(json!({}))
        .as_object_mut()
        .ok_or("invalid hooks")?;
    let mut migrated = 0;
    for event in &events {
        let list = hooks
            .entry(*event)
            .or_insert(json!([]))
            .as_array_mut()
            .ok_or("invalid event")?;
        migrated += register_event(list, entry, managed, req.mode.name)?;
    }
    Ok((events, migrated))
}

/// Legacy `hooks.json` contents to copy to `hooks-config.json` when that file is absent.
fn legacy_config_copy(skill: &Path) -> BoxResult<Option<(PathBuf, Vec<u8>)>> {
    let safe = |p: PathBuf| -> BoxResult<(PathBuf, bool)> {
        let p = std::path::absolute(p)?;
        path_safety::prepare_safe_path(&p, false).map_err(|e| e.as_code().into())
    };
    let (target, target_exists) = safe(registry::canonical_config_path(skill))?;
    let (legacy, legacy_exists) = safe(registry::legacy_config_path(skill))?;
    if target_exists || !legacy_exists {
        return Ok(None);
    }
    let bytes = path_safety::read_bytes_safe(&legacy, None, MAX_CLIENT_FILE_BYTES)
        .map_err(|e| e.as_code())?;
    json_strict::parse_object_strict(&bytes).map_err(|_| "invalid legacy hooks.json")?;
    Ok(Some((target, bytes)))
}

pub(crate) fn host_root_for(client: Client, home: Option<&Path>) -> BoxResult<PathBuf> {
    let (dir, _, key) = client.host_file();
    let root = match home {
        Some(h) => h.join(dir),
        None => key
            .and_then(env::var_os)
            .map(PathBuf::from)
            .or_else(|| env::home_dir().map(|h| h.join(dir)))
            .ok_or("missing home")?,
    };
    if !root.is_absolute() {
        return Err("expected absolute host directory".into());
    }
    Ok(root)
}

fn host_root(req: &Request) -> BoxResult<PathBuf> {
    host_root_for(req.client, req.home.as_deref())
}

fn install(args: &[String]) -> BoxResult<String> {
    let req = parse(args)?;
    if let Some(worktree) = registry::ephemeral_worktree_root(&std::path::absolute(&req.skill)?) {
        return Err(format!(
            "skill dir is inside ephemeral worktree {}; pass --skill-dir with the canonical ~/.fleet-watch",
            worktree.display()
        )
        .into());
    }
    let root = host_root(&req)?;
    let (path, exists) =
        path_safety::prepare_safe_path(&root.join(req.client.host_file().1), false)
            .map_err(|e| e.as_code())?;
    let original = if exists {
        path_safety::read_bytes_safe(&path, None, MAX_CLIENT_FILE_BYTES).map_err(|e| e.as_code())?
    } else {
        b"{}".to_vec()
    };
    let mut doc = Value::Object(
        json_strict::parse_object_strict(&original).map_err(|_| "invalid client JSON")?,
    );
    let target = req.mode.shim_target(&req.skill);
    let flag = req.mode.shim_arg.flag();
    let args = format!("--module {} {flag} {}", req.mode.name, quoted_path(&target)?);
    let command = format!("{} {args}", shim_command(&req.skill)?);
    // Antigravity runs hooks through cmd.exe on Windows. The other clients use
    // shells that keep these quotes, and Git Bash needs them for backslashes.
    let command = if cfg!(windows) && req.client == Client::Antigravity {
        fw_core::context_precedence::hook_command::for_cmd(&command)
    } else {
        command
    };
    let managed = Managed {
        canonical: command.clone(),
        legacy: if req.mode.shim_arg == ShimArg::Config {
            let old = quoted_path(&registry::legacy_config_path(&req.skill))?;
            Some(format!("{SHIM_BINARY} --module {} {flag} {old}", req.mode.name))
        } else {
            None
        },
    };
    let entry = json!({"type":"command","command":command});
    let (events, migrated) = apply(&mut doc, &req, &entry, &managed)?;
    let mut plan = format!("{} {} {command}", path.display(), events.join(","));
    let mut copy = None;
    if migrated > 0 {
        plan.push_str(&format!(" migrated {migrated} legacy registration(s)"));
        copy = legacy_config_copy(&req.skill)?;
    }
    if let Some((config, _)) = &copy {
        plan.push_str(&format!(" copied legacy config to {}", config.display()));
    }
    if req.dry {
        return Ok(format!("Preview {plan}"));
    }
    if json_strict::parse_strict(&original).ok().as_ref() == Some(&doc) {
        return Ok(format!("Already installed {plan}"));
    }
    // Config first: a failed client commit then leaves only an unused copy.
    if let Some((config, bytes)) = copy {
        write_private(&config, &bytes)?;
    }
    commit(&root, &path, exists, &original, &doc, &plan)
}

fn commit(
    root: &Path,
    path: &Path,
    exists: bool,
    original: &[u8],
    doc: &Value,
    plan: &str,
) -> BoxResult<String> {
    fs::create_dir_all(root)?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let backup = path.with_extension(format!("json.{nonce}.bak"));
    if exists {
        write_private(&backup, original)?;
    }
    let temp = path.with_extension(format!("json.{nonce}.tmp"));
    let bytes = serde_json::to_vec_pretty(doc)?;
    write_private(&temp, &bytes)?;
    let result = (|| -> BoxResult<()> {
        if exists {
            if fs::read(path)? != original {
                return Err("client file changed".into());
            }
            crate::diagnostics::replace_file_atomic(&temp, path)?;
        } else {
            fs::hard_link(&temp, path)?;
        }
        if fs::read(path)? != bytes {
            return Err("verification failed".into());
        }
        Ok(())
    })();
    let _ = fs::remove_file(temp);
    result?;
    Ok(format!(
        "Verified {plan}{}",
        if exists {
            format!(" backup {}", backup.display())
        } else {
            String::new()
        }
    ))
}
