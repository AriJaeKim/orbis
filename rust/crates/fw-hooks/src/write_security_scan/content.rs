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

const BEGIN_PATCH: &str = "*** Begin Patch";
const END_PATCH: &str = "*** End Patch";

/// Part of a patch that a line belongs to.
#[derive(Clone, Copy, PartialEq)]
enum Section {
    /// Before, between or after patches.
    Outside,
    /// In a patch with no file open, or after a deleted file.
    NoFile,
    Add,
    /// Directly after `*** Update File:`, where a move may follow.
    UpdateHeader,
    Update,
    /// After `*** End of File`, where another chunk or file may follow.
    EndOfFile,
}

/// Added text per file, read the way Codex reads a patch. Inside an updated file, a line
/// that starts with a space is context, even when it looks like a marker.
fn patch(input: &Value) -> Option<Vec<Target>> {
    let body = one(input, PATCH_KEYS)?.as_str()?.trim();
    let mut targets: Vec<Target> = Vec::new();
    // How many of the last targets the added lines belong to.
    let mut open = 0;
    let mut section = Section::Outside;
    let mut found = false;
    let mut lines = body.lines().peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        // Codex also accepts an indented end marker on the last line of the text.
        let end = trimmed == END_PATCH && lines.peek().is_none();
        let moved = section == Section::UpdateHeader && trimmed.starts_with("*** Move to: ");
        let updating = matches!(section, Section::UpdateHeader | Section::Update);
        if updating && line.starts_with(' ') && !end && !moved {
            section = Section::Update;
            continue;
        }
        if section == Section::Outside {
            if trimmed == BEGIN_PATCH {
                section = Section::NoFile;
                found = true;
            } else if trimmed.starts_with("*** ") {
                return None;
            }
            continue;
        }
        let header = |name: &str| {
            trimmed
                .strip_prefix(name)
                .map(str::trim)
                .filter(|path| !path.is_empty())
        };
        let target = |path: &str| Target {
            path: path.to_owned(),
            text: String::new(),
        };
        if trimmed == END_PATCH {
            (section, open) = (Section::Outside, 0);
        } else if let Some(path) = header("*** Add File: ") {
            targets.push(target(path));
            (section, open) = (Section::Add, 1);
        } else if let Some(path) = header("*** Update File: ") {
            targets.push(target(path));
            (section, open) = (Section::UpdateHeader, 1);
        } else if header("*** Delete File: ").is_some() {
            (section, open) = (Section::NoFile, 0);
        } else if let Some(path) = header("*** Move to: ") {
            if !moved {
                return None;
            }
            if line.starts_with(' ') {
                // Codex versions differ on whether this is a move or context, so the
                // text is checked under both paths.
                targets.push(target(path));
                open = 2;
            } else {
                targets.last_mut()?.path = path.to_owned();
            }
            section = Section::Update;
        } else if let Some(added) = line.strip_prefix('+') {
            if open == 0 {
                return None;
            }
            for target in targets.iter_mut().rev().take(open) {
                target.text.push_str(added);
                target.text.push('\n');
            }
            if section != Section::Add {
                section = Section::Update;
            }
        } else if trimmed == "*** End of File" {
            section = match section {
                Section::Update => Section::EndOfFile,
                Section::UpdateHeader => Section::Update,
                other => other,
            };
        } else if trimmed.starts_with("***") && header("*** Environment ID:").is_none() {
            return None;
        } else if section == Section::UpdateHeader
            || (section == Section::EndOfFile && !trimmed.is_empty())
        {
            section = Section::Update;
        }
    }
    (found && section == Section::Outside).then_some(targets)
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
