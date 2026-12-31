//! Span-preserving parsing for the simple command forms used by hook installers.
use crate::core_compat::storage::{check_leaf_regular, path_eq_for_root as same_path};
use crate::registry::{self, SHIM_BINARY};
use fw_core::context_precedence::hook_command::for_cmd;
use std::ops::Range;
use std::path::{Path, PathBuf};

const UNSAFE_TARGET_CHARS: &str = "\x60$%!&|;<>^(){}[]*?#";
const SHIMS: [&str; 2] = [SHIM_BINARY, "fw-hook-shim.exe"];

pub(crate) struct Token {
    pub span: Range<usize>,
    pub path: PathBuf,
    quote: Option<char>,
    managed: bool,
    /// Written for cmd.exe, with the drive and file name outside the quotes.
    split: bool,
}

/// The path in a word like `C:"\Orbis bin"\fw-hook-shim.exe`.
fn split_path(word: &str) -> Option<String> {
    let (root, rest) = word.split_once('"')?;
    let (dirs, file) = rest.split_once('"')?;
    (!root.is_empty() && !root.contains('=') && dirs.starts_with(['/', '\\'])
        && file.starts_with(['/', '\\']) && !file.contains('"'))
    .then(|| [root, dirs, file].concat())
}

fn words(command: &str) -> Vec<Range<usize>> {
    let mut spans = Vec::new();
    let (mut quote, mut start, mut slashes) = (None, None, 0);
    for (i, c) in command.char_indices() {
        if c.is_whitespace() && quote.is_none() {
            if let Some(begin) = start.take() {
                spans.push(begin..i);
            }
        } else {
            start.get_or_insert(i);
            if matches!(c, '"' | '\'') && !(c == '"' && slashes % 2 == 1) {
                if quote == Some(c) {
                    quote = None;
                } else if quote.is_none() {
                    quote = Some(c);
                }
            }
        }
        slashes = if c == '\\' { slashes + 1 } else { 0 };
    }
    if quote.is_none() {
        if let Some(begin) = start {
            spans.push(begin..command.len());
        }
    }
    spans
}

fn unquote(s: &str) -> &str {
    for q in ['"', '\''] {
        if let Some(inner) = s.strip_prefix(q).and_then(|v| v.strip_suffix(q)) {
            return inner;
        }
    }
    s
}

fn python_script(args: &[&str], first: usize) -> Option<usize> {
    let name = Path::new(args.get(first)?).file_name()?.to_str()?.to_ascii_lowercase();
    let stem = name.strip_suffix(".exe").unwrap_or(&name);
    let versioned = stem.strip_prefix("python3.").or_else(|| stem.strip_prefix("pythonw3."));
    if !matches!(stem, "py" | "python" | "python3" | "pythonw" | "pythonw3")
        && !versioned.is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let mut i = first + 1;
    while let Some(&arg) = args.get(i) {
        match arg {
            "-X" | "-W" | "--check-hash-based-pycs" => i += 2,
            "--" => return args.get(i + 1).map(|_| i + 1),
            "-" => return None,
            _ if arg.starts_with("-c") || arg.starts_with("-m") => return None,
            _ if arg.starts_with('-') => i += 1,
            _ => return Some(i),
        }
    }
    None
}

fn module<'a>(args: &[&'a str]) -> Option<&'a str> {
    for (i, arg) in args.iter().enumerate() {
        if *arg == "--" {
            break;
        }
        if *arg == "--module" {
            return args.get(i + 1).copied();
        }
        if let Some(rhs) = arg.strip_prefix("--module=") {
            return Some(unquote(rhs));
        }
    }
    None
}

fn managed_script(path: &Path, args: &[&str]) -> bool {
    if under(path, registry::HOOKS_DIR_NAME) && known(path, &registry::ADAPTERS).is_some() {
        // Python adapters use the historical modules in examples/hooks/schema.json.
        return matches!(
            module(args),
            Some(
                "auto_clear"
                    | "auto_restore"
                    | "clear_wake"
                    | "compact_nudge"
                    | "compaction_log"
                    | "guard_commands"
                    | "guard_paths"
                    | "guard_protected_branches"
                    | "handoff_snapshot"
                    | "lesson_prompt_inject"
                    | "post_followups"
                    | "prompt_cache_guard"
                    | "ps_reply_check"
                    | "surgical_read_guard"
                    | "usage_advisory"
            )
        );
    }
    // feature_native_receipt.py is an import, not a hook entry point.
    let subcommand = match args {
        ["--policy", _, tail @ ..] => tail,
        [flag, tail @ ..] if flag.starts_with("--policy=") => tail,
        _ => args,
    };
    under(path, "tools")
        && known(path, &["feature_lane.py"]).is_some()
        && matches!(subcommand, ["hook", "pre" | "post", ..])
}

fn invalid_quote(value: &str, quote: Option<char>) -> bool {
    match quote {
        Some(q) => value.contains(q),
        None => value.contains(['"', '\'']),
    }
}

pub(crate) fn tokens(command: &str, home: Option<&Path>) -> Vec<Token> {
    let spans = words(command);
    let args: Vec<_> = spans.iter().map(|s| unquote(&command[s.clone()])).collect();
    let first = usize::from(args.first().is_some_and(|a| a.eq_ignore_ascii_case("call")));
    let script = python_script(&args, first);
    spans
        .into_iter()
        .enumerate()
        .filter_map(|(i, mut span)| {
            let mut value = args[i];
            let raw = &command[span.clone()];
            let mut quote = None;
            let joined = split_path(raw);
            if let Some(path) = &joined {
                value = path;
                quote = Some('"');
            } else if raw.len() != value.len() {
                quote = raw.chars().next();
                span.start += 1;
                span.end -= 1;
            }
            let mut flag = false;
            if let Some((key, rhs)) = value.split_once('=') {
                if key.starts_with("--") {
                    flag = true;
                    value = unquote(rhs);
                    span.start += key.len() + 1;
                    if value.len() != rhs.len() {
                        quote = rhs.chars().next();
                        span.start += 1;
                        span.end -= 1;
                    }
                }
            }
            if invalid_quote(value, quote) {
                return None;
            }
            let path = if let Some(rest) = value.strip_prefix("~/").or_else(|| value.strip_prefix("~\\")) {
                home?.join(rest.replace('\\', "/"))
            } else {
                PathBuf::from(value)
            };
            if !path.is_absolute() {
                return None;
            }
            // A flag or data argument is never the script, even with identical text.
            let managed = !flag
                && if i == first {
                    known(&path, &SHIMS).is_some() && module(&args[i + 1..]).and_then(registry::find).is_some()
                } else if script == Some(i) {
                    managed_script(&path, &args[i + 1..])
                } else {
                    false
                };
            Some(Token {
                span,
                path,
                quote,
                managed,
                split: joined.is_some(),
            })
        })
        .collect()
}

fn known<'a>(path: &Path, names: &[&'a str]) -> Option<&'a str> {
    let leaf = Path::new(path.file_name()?);
    names.iter().copied().find(|n| same_path(leaf, Path::new(n)))
}

fn under(path: &Path, suffix: &str) -> bool {
    let Some(parent) = path.parent() else { return false };
    let Some(base) = parent.ancestors().nth(Path::new(suffix).components().count()) else {
        return false;
    };
    same_path(parent, &base.join(suffix))
}

pub(crate) fn canonical_script(path: &Path, skill: &Path) -> bool {
    path.parent().is_some_and(|parent| {
        same_path(parent, &registry::canonical_hooks_dir(skill))
            || same_path(parent, &skill.join(registry::TOOLS_DIR_NAME))
    })
}

impl Token {
    pub fn replacement(&self, command: &str, skill: &Path) -> Result<String, &'static str> {
        if !self.managed {
            return Err("unmanaged_hook");
        }
        let target = if let Some(name) = known(&self.path, &registry::ADAPTERS) {
            registry::canonical_hooks_dir(skill).join(name)
        } else if let Some(name) = known(&self.path, &registry::LANE_TOOLS) {
            skill.join(registry::TOOLS_DIR_NAME).join(name)
        } else {
            skill
                .join(super::BIN_DIR_NAME)
                .join(known(&self.path, &SHIMS).ok_or("unmanaged_hook")?)
        };
        if !super::safe_path(&target)
            || check_leaf_regular(&target).is_err()
            || !target.is_file()
            || registry::ephemeral_worktree_root(&target).is_some()
            || same_path(&self.path, &target)
        {
            return Err("no_canonical_copy");
        }
        let raw = &command[self.span.clone()];
        let mut text = target.to_str().ok_or("unsafe_canonical_path")?.to_owned();
        if raw.contains('/') && !raw.contains('\\') {
            text = text.replace('\\', "/");
        }
        if invalid_quote(&text, self.quote)
            || text.split(['/', '\\']).any(|part| part.starts_with('~'))
            || text.chars().any(|c| {
                c.is_control()
                    || UNSAFE_TARGET_CHARS.contains(c)
                    || (self.quote.is_none() && c.is_whitespace())
                    || (!cfg!(windows) && c == '\\')
            })
        {
            return Err("unsafe_canonical_path");
        }
        if self.split {
            return Ok(for_cmd(&format!("\"{text}\"")));
        }
        Ok(text)
    }
}
