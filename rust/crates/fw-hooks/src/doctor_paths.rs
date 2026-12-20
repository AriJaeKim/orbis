//! Span-preserving parsing for the simple command forms used by hook installers.
use crate::core_compat::storage::{check_leaf_regular, path_eq_for_root as same_path};
use crate::registry::{self, SHIM_BINARY};
use std::ops::Range;
use std::path::{Path, PathBuf};

const UNSAFE_TARGET_CHARS: &str = "\"'\x60$%!&|;<>^(){}[]*?#~";
const SHIMS: [&str; 2] = [SHIM_BINARY, "fw-hook-shim.exe"];

pub(crate) struct Token {
    pub span: Range<usize>,
    pub path: PathBuf,
    quoted: bool,
    managed: bool,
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

pub(crate) fn tokens(command: &str, home: Option<&Path>) -> Vec<Token> {
    let spans = words(command);
    let args: Vec<_> = spans.iter().map(|s| unquote(&command[s.clone()])).collect();
    let first = usize::from(args.first().is_some_and(|a| a.eq_ignore_ascii_case("call")));
    let module = args.iter().enumerate().find_map(|(i, a)| {
        if *a == "--module" {
            args.get(i + 1).copied()
        } else {
            a.strip_prefix("--module=")
        }
    });
    let python = args
        .get(first)
        .and_then(|a| Path::new(a).file_stem())
        .and_then(|s| s.to_str())
        .is_some_and(|s| matches!(s.to_ascii_lowercase().as_str(), "py" | "python" | "python3" | "pythonw"));
    let script = args
        .iter()
        .enumerate()
        .skip(first + 1)
        .find(|(_, a)| !a.starts_with('-'))
        .map(|(i, _)| i);
    spans
        .into_iter()
        .enumerate()
        .filter_map(|(i, mut span)| {
            let mut value = args[i];
            let mut quoted = command[span.clone()].len() != value.len();
            if quoted {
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
                        quoted = true;
                        span.start += 1;
                        span.end -= 1;
                    }
                }
            }
            if value.contains('"') || value.contains('\'') {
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
                    module.and_then(registry::find).is_some() && known(&path, &SHIMS).is_some()
                } else if python && script == Some(i) {
                    let adapter = under(&path, registry::HOOKS_DIR_NAME) && module.is_some_and(|m| !m.is_empty());
                    let lane = under(&path, registry::TOOLS_DIR_NAME)
                        || (under(&path, "tools") && args[i + 1..].contains(&"hook"));
                    (adapter && known(&path, &registry::ADAPTERS).is_some())
                        || (lane && known(&path, &registry::LANE_TOOLS).is_some())
                } else {
                    false
                };
            Some(Token {
                span,
                path,
                quoted,
                managed,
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
        if text.chars().any(|c| {
            c.is_control()
                || UNSAFE_TARGET_CHARS.contains(c)
                || (!self.quoted && c.is_whitespace())
                || (!cfg!(windows) && c == '\\')
        }) {
            return Err("unsafe_canonical_path");
        }
        Ok(text)
    }
}
