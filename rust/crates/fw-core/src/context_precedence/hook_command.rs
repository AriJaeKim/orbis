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
                let value = iter
                    .next()
                    .filter(|v| !v.is_empty() && !v.to_string_lossy().starts_with("--"))?;
                config = Some(value.into());
            }
            "--module" if module.is_none() => {
                let value = iter
                    .next()
                    .filter(|v| !v.is_empty() && !v.to_string_lossy().starts_with("--"))?;
                module = Some(value.into_string().ok()?);
            }
            "--skill-dir" if skill_dir.is_none() => {
                let value = iter
                    .next()
                    .filter(|v| !v.is_empty() && !v.to_string_lossy().starts_with("--"))?;
                skill_dir = Some(value.into());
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
                    entries.iter().flat_map(move |entry| {
                        ["command", "commandWindows"]
                            .into_iter()
                            .filter_map(move |field| {
                                entry[field].as_str().map(|cmd| (event.as_str(), cmd))
                            })
                    })
                })
        })
}
