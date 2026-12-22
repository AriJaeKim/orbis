//! Find the text that a write tool is about to store.
use crate::guards::tool_path;
use serde_json::Value;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Target {
    pub path: String,
    pub text: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Extracted {
    NotAWrite,
    /// A write tool whose input has a shape this module does not know.
    Unknown,
    Targets(Vec<Target>),
}

const CONTENT_KEYS: &[&str] = &["content", "CodeContent", "Content"];
const REPLACEMENT_KEYS: &[&str] = &["new_string", "ReplacementContent"];
const EDIT_LIST_KEYS: &[&str] = &["edits", "ReplacementChunks"];
const PATCH_KEYS: &[&str] = &["command", "patch", "input"];

/// Exactly one known key must be present, so two conflicting fields are never guessed at.
fn one<'a>(input: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    let mut present = keys.iter().filter_map(|key| input.get(*key));
    let value = present.next()?;
    present.next().is_none().then_some(value)
}

fn text(input: &Value, keys: &[&str]) -> Option<String> {
    one(input, keys)?.as_str().map(str::to_owned)
}

fn edit_list(input: &Value) -> Option<String> {
    let edits = one(input, EDIT_LIST_KEYS)?.as_array()?;
    let parts: Option<Vec<_>> = edits.iter().map(|e| text(e, REPLACEMENT_KEYS)).collect();
    parts.filter(|p| !p.is_empty()).map(|p| p.join("\n"))
}

fn patch(input: &Value) -> Option<Vec<Target>> {
    let body = one(input, PATCH_KEYS)?.as_str()?;
    let mut lines = body
        .lines()
        .skip_while(|line| line.trim() != "*** Begin Patch");
    lines.next()?;
    let mut targets: Vec<Target> = Vec::new();
    let mut in_file = false;
    let mut ended = false;
    for line in lines {
        if line.trim() == "*** End Patch" {
            ended = true;
            break;
        }
        let header = |name: &str| {
            line.strip_prefix(name)
                .map(str::trim)
                .filter(|path| !path.is_empty())
        };
        if let Some(path) = header("*** Add File: ").or_else(|| header("*** Update File: ")) {
            targets.push(Target {
                path: path.to_owned(),
                text: String::new(),
            });
            in_file = true;
        } else if header("*** Delete File: ").is_some() {
            in_file = false;
        } else if let Some(path) = header("*** Move to: ") {
            targets.last_mut().filter(|_| in_file)?.path = path.to_owned();
        } else if let Some(added) = line.strip_prefix('+') {
            let target = targets.last_mut().filter(|_| in_file)?;
            target.text.push_str(added);
            target.text.push('\n');
        } else if line.starts_with("***") && line.trim() != "*** End of File" {
            return None;
        }
    }
    ended.then_some(targets)
}

pub(super) fn extract(tool: &str, input: &Value) -> Extracted {
    let written = match tool {
        "Write" | "write_file" | "write_to_file" => text(input, CONTENT_KEYS),
        "Edit" | "edit_file" | "replace_file_content" => text(input, REPLACEMENT_KEYS),
        "MultiEdit" | "multi_replace_file_content" => edit_list(input),
        "NotebookEdit" => {
            if input["edit_mode"] == "delete" {
                return Extracted::Targets(Vec::new());
            }
            let path = input["notebook_path"].as_str().filter(|p| !p.is_empty());
            return match (path, input["new_source"].as_str()) {
                (Some(path), Some(source)) => Extracted::Targets(vec![Target {
                    path: path.to_owned(),
                    text: source.to_owned(),
                }]),
                _ => Extracted::Unknown,
            };
        }
        "apply_patch" => return patch(input).map_or(Extracted::Unknown, Extracted::Targets),
        _ => return Extracted::NotAWrite,
    };
    match (written, tool_path(tool, input)) {
        (Some(text), Ok(path)) => Extracted::Targets(vec![Target {
            path: path.to_owned(),
            text,
        }]),
        _ => Extracted::Unknown,
    }
}
