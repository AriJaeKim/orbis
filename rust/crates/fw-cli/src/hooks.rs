use crate::{default_skill_dir, invalid_args, json_strict, ok_out, path_safety, CliOutput};
use serde_json::{json, Value};
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
};

const HELP: &str = concat!(
    "Usage: fleet-watch hooks install --client claude|codex|antigravity ",
    "[--dry-run] [--module NAME] [--skill-dir DIR] [--host-home DIR]\n",
    "Defaults to usage_hook. Install fw-hook-shim on PATH before enabling."
);

pub(crate) fn run(args: &[String]) -> CliOutput {
    if args.iter().any(|a| matches!(a.as_str(), "-h" | "--help")) {
        return ok_out(HELP.into());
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

fn install(args: &[String]) -> Result<String, Box<dyn std::error::Error>> {
    let mut args = args.iter().map(String::as_str);
    if args.next() != Some("install") {
        return Err(HELP.into());
    }
    let mut client = None;
    let mut home = None;
    let mut skill = None;
    let mut module = None;
    let mut dry = false;
    while let Some(flag) = args.next() {
        match flag {
            "--client" if client.is_none() => client = Some(args.next().ok_or(HELP)?),
            "--host-home" if home.is_none() => home = Some(PathBuf::from(args.next().ok_or(HELP)?)),
            "--skill-dir" if skill.is_none() => {
                skill = Some(PathBuf::from(args.next().ok_or(HELP)?))
            }
            "--module" if module.is_none() => module = Some(args.next().ok_or(HELP)?),
            "--dry-run" => dry = true,
            _ => return Err(HELP.into()),
        }
    }
    let client = client.ok_or(HELP)?;
    let skill = skill.unwrap_or_else(default_skill_dir);
    let module = module.unwrap_or("usage_hook");
    let (dir, file, key) = match client {
        "claude" => (".claude", "settings.json", Some("CLAUDE_CONFIG_DIR")),
        "codex" => (".codex", "hooks.json", Some("CODEX_HOME")),
        "antigravity" => (".gemini/config", "hooks.json", None),
        _ => return Err(HELP.into()),
    };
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
    let (path, exists) =
        path_safety::prepare_safe_path(&root.join(file), false).map_err(|e| e.as_code())?;
    let original = if exists {
        path_safety::read_bytes_safe(&path, None, 2_000_000).map_err(|e| e.as_code())?
    } else {
        b"{}".to_vec()
    };
    let mut doc = Value::Object(
        json_strict::parse_object_strict(&original).map_err(|_| "invalid client JSON")?,
    );
    let (event, guard) = match module {
        "usage_hook" | "lesson_prompt_inject" | "rag_inject" => ("UserPromptSubmit", false),
        "dispatch_gate_hook" | "auto_refill" => ("PreToolUse", false),
        "guard_commands"
        | "guard_paths"
        | "guard_protected_branches"
        | "prompt_cache_guard"
        | "surgical_read_guard" => ("PreToolUse", true),
        "handoff_snapshot" => ("Stop", false),
        "usage_statusline" if client == "claude" => ("statusLine", false),
        _ => return Err("unsupported module or client".into()),
    };
    let (flag, target) = if guard {
        ("--config", skill.join("hooks.json"))
    } else {
        ("--skill-dir", skill)
    };
    let target = std::path::absolute(target)?;
    let target = target.to_str().ok_or("non-UTF8 path")?;
    if target
        .chars()
        .any(|c| c.is_control() || "\"$\u{60}%!".contains(c))
        || target.ends_with('\\')
    {
        return Err("unsafe command path".into());
    }
    let command = format!("fw-hook-shim --module {module} {flag} \"{target}\"");
    let mut entry = json!({"type":"command","command":command});
    if event == "statusLine" {
        if doc.get(event).is_some() && doc[event] != entry {
            return Err("statusLine already configured".into());
        }
        doc[event] = entry;
    } else {
        let hooks = doc
            .as_object_mut()
            .unwrap()
            .entry("hooks")
            .or_insert(json!({}))
            .as_object_mut()
            .ok_or("invalid hooks")?;
        let list = hooks
            .entry(event)
            .or_insert(json!([]))
            .as_array_mut()
            .ok_or("invalid event")?;
        if client == "antigravity" {
            entry["name"] = json!(format!("fw-{module}"));
        }
        let group = json!({"hooks":[entry]});
        if !list.contains(&group) {
            if list
                .iter()
                .any(|v| v.to_string().contains(&format!("--module {module} ")))
            {
                return Err("conflicting module registration".into());
            }
            list.push(group);
        }
    }
    let plan = format!("{} {event} {command}", path.display());
    if dry {
        return Ok(format!("Preview {plan}"));
    }
    if json_strict::parse_strict(&original).ok().as_ref() == Some(&doc) {
        return Ok(format!("Already installed {plan}"));
    }
    fs::create_dir_all(&root)?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let backup = path.with_extension(format!("json.{nonce}.bak"));
    if exists {
        write_private(&backup, &original)?;
    }
    let temp = path.with_extension(format!("json.{nonce}.tmp"));
    let bytes = serde_json::to_vec_pretty(&doc)?;
    write_private(&temp, &bytes)?;
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        if exists {
            if fs::read(&path)? != original {
                return Err("client file changed".into());
            }
            fs::rename(&temp, &path)?;
        } else {
            fs::hard_link(&temp, &path)?;
        }
        if fs::read(&path)? != bytes {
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
