//! Shared command parsing for hook discovery and the native shim.
use serde_json::Value;
use std::{ffi::OsString, path::PathBuf};

pub struct ShimArgs {
    pub config: Option<PathBuf>,
    pub module: String,
    pub skill_dir: Option<PathBuf>,
    pub quiet: bool,
    pub wrap: bool,
    pub compact: bool,
}

pub fn parse_flags(args: impl IntoIterator<Item = OsString>) -> Option<ShimArgs> {
    let mut config: Option<PathBuf> = None;
    let mut module: Option<String> = None;
    let mut skill_dir: Option<PathBuf> = None;
    let mut quiet = false;
    let mut wrap = false;
    let mut compact = false;

    let mut iter = args.into_iter();
    while let Some(flag) = iter.next() {
        match flag.to_str()? {
            "--config" if config.is_none() => {
                config = Some(path_value(&mut iter)?);
            }
            "--module" if module.is_none() => {
                let value = iter
                    .next()
                    .filter(|v| !v.is_empty() && !v.to_string_lossy().starts_with("--"))?;
                module = Some(value.into_string().ok()?);
            }
            "--skill-dir" if skill_dir.is_none() => {
                skill_dir = Some(path_value(&mut iter)?);
            }
            "--quiet" => quiet = true,
            "--wrap" => wrap = true,
            "--compact" => compact = true,
            _ => return None,
        }
    }

    let module = module?;
    if module == "handoff_snapshot"
        && (quiet || wrap || compact || (config.is_none() && skill_dir.is_none()))
    {
        return None;
    }
    Some(ShimArgs {
        config,
        module,
        skill_dir,
        quiet,
        wrap,
        compact,
    })
}

/// A caller that escapes the whole command for `cmd /c` turns its quotes into
/// literal characters, so a quoted Windows path arrives split at each space.
/// Quotes are not valid in Windows file names, so the pieces can be rejoined.
fn path_value(args: &mut impl Iterator<Item = OsString>) -> Option<PathBuf> {
    let value = args
        .next()
        .filter(|v| !v.is_empty() && !v.to_string_lossy().starts_with("--"))?;
    let Some(first) = value.to_str().and_then(|v| v.strip_prefix('"')).filter(|_| cfg!(windows)) else {
        return Some(value.into());
    };
    let mut path = first.to_owned();
    while !path.ends_with('"') {
        path.push(' ');
        path.push_str(args.next()?.to_str()?);
    }
    path.pop();
    (!path.is_empty()).then(|| path.into())
}

/// Requote a command made of quoted absolute paths so `cmd.exe` can run it.
///
/// `cmd /c` drops the first and last quote when a command starts with one and
/// has more than two. Keep a program's drive and file name outside its quotes,
/// as in `C:"\Orbis bin"\fw-hook-shim.exe`, and quote only what needs it.
pub fn for_cmd(command: &str) -> String {
    let requote = |(index, part): (usize, &str)| {
        let plain = |c: char| c.is_alphanumeric() || "\\/:._-~+".contains(c);
        if index % 2 == 0 || part.chars().all(plain) {
            return part.to_owned();
        }
        let separator = |c| matches!(c, '\\' | '/');
        if index == 1
            && command.starts_with('"')
            && let Some(root) = part.find(|c| !separator(c))
            && let Some(start) = part[root..].find(separator).map(|i| root + i)
            && let Some(end) = part.rfind(separator).filter(|end| start < *end)
        {
            return format!("{}\"{}\"{}", &part[..start], &part[start..end], &part[end..]);
        }
        format!("\"{part}\"")
    };
    command.split('"').enumerate().map(requote).collect()
}

pub fn arguments(command: &str) -> Option<impl Iterator<Item = OsString>> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    for ch in command.chars() {
        if !ch.is_whitespace() {
            started = true;
        }
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => current.push(ch),
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch.is_whitespace() => {
                if started {
                    tokens.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            None => current.push(ch),
        }
    }
    if started {
        tokens.push(current);
    }
    let mut args = tokens.into_iter();
    if quote.is_some() || !is_shim_binary(&args.next()?) {
        return None;
    }
    Some(args.map(OsString::from))
}

fn is_shim_binary(token: &str) -> bool {
    let base = token
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(token)
        .to_ascii_lowercase();
    base.strip_suffix(".exe").unwrap_or(&base) == "fw-hook-shim"
}

/// The command a client runs on this platform. `commandWindows` replaces
/// `command` on Windows, and other platforms ignore it.
pub fn effective_command(entry: &Value, windows: bool) -> Option<&str> {
    entry
        .get("commandWindows")
        .filter(|command| windows && !command.is_null())
        .or_else(|| entry.get("command"))
        .and_then(Value::as_str)
}

/// Antigravity groups tool matchers, but dispatches lifecycle events directly.
/// A Claude-style top-level hooks wrapper is never an Antigravity pack.
pub fn antigravity_handlers(doc: &Value) -> impl Iterator<Item = (&str, &str)> {
    doc.as_object()
        .into_iter()
        .flatten()
        .filter(|(name, pack)| {
            *name != "hooks"
                && pack
                    .get("enabled")
                    .is_none_or(|v| v.as_bool() == Some(true))
        })
        .filter_map(|(_, pack)| pack.as_object())
        .flatten()
        .flat_map(|(event, groups)| {
            groups
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(move |group| {
                    let entries = if matches!(event.as_str(), "PreToolUse" | "PostToolUse") {
                        group["hooks"].as_array().map_or(&[][..], Vec::as_slice)
                    } else {
                        std::slice::from_ref(group)
                    };
                    entries.iter().filter_map(move |entry| {
                        effective_command(entry, cfg!(windows)).map(|cmd| (event.as_str(), cmd))
                    })
                })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn each_platform_resolves_its_own_command() {
        for (entry, unix, windows) in [
            (json!({"command":"u"}), Some("u"), Some("u")),
            (json!({"command":"u", "commandWindows":null}), Some("u"), Some("u")),
            (json!({"command":"u", "commandWindows":"w"}), Some("u"), Some("w")),
            (json!({"commandWindows":"w"}), None, Some("w")),
            (json!({"command":"u", "commandWindows":7}), Some("u"), None),
            (json!("u"), None, None),
        ] {
            assert_eq!(effective_command(&entry, false), unix, "{entry}");
            assert_eq!(effective_command(&entry, true), windows, "{entry}");
        }
        let doc = json!({"pack":{"Stop":[
            {"command":"unix", "commandWindows":"windows"}, {"commandWindows":"only-windows"}
        ]}});
        let found: Vec<_> = antigravity_handlers(&doc).map(|(_, cmd)| cmd).collect();
        let expected: &[&str] = if cfg!(windows) { &["windows", "only-windows"] } else { &["unix"] };
        assert_eq!(found, expected);
    }

    #[test]
    fn cmd_quoting_never_starts_with_a_quote_and_keeps_every_argument() {
        for (command, expected) in [
            (
                r#""C:\bin\fw-hook-shim.exe" --module m --config "C:\s\c.json""#,
                r"C:\bin\fw-hook-shim.exe --module m --config C:\s\c.json",
            ),
            (
                r#""C:\a b\c (d)\fw-hook-shim.exe" --module m --config "C:\a b\c.json""#,
                r#"C:"\a b\c (d)"\fw-hook-shim.exe --module m --config "C:\a b\c.json""#,
            ),
            (
                r#""\\host\my share\fw-hook-shim.exe" --module m --skill-dir "\\host\my share""#,
                r#"\\host"\my share"\fw-hook-shim.exe --module m --skill-dir "\\host\my share""#,
            ),
            (
                r#"fw-hook-shim --module m --config "C:\a b\c.json""#,
                r#"fw-hook-shim --module m --config "C:\a b\c.json""#,
            ),
        ] {
            assert_eq!(for_cmd(command), expected);
            assert!(arguments(expected).unwrap().eq(arguments(command).unwrap()));
        }
    }

    #[test]
    fn literal_quotes_around_a_windows_path_are_rejoined() {
        let parse = |args: &[&str]| parse_flags(args.iter().map(OsString::from));
        let args = ["--config", "\"C:\\a", "b", "c.json\"", "--module", "guard_paths"];
        assert_eq!(
            parse(&args).and_then(|a| a.config),
            cfg!(windows).then(|| r"C:\a b c.json".into())
        );
        assert!(parse(&["--module", "m", "--skill-dir", "\"C:\\a", "b"]).is_none());
        let plain = parse(&["--module", "m", "--skill-dir", "C:\\a b"]).unwrap();
        assert_eq!(plain.skill_dir, Some(r"C:\a b".into()));
    }
}
