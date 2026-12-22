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
    Update,
}

/// Added text per file, read the way Codex reads a patch. An indented marker is a context
/// line inside an updated file and a real marker everywhere else.
fn patch(input: &Value) -> Option<Vec<Target>> {
    let body = one(input, PATCH_KEYS)?.as_str()?.trim();
    let mut targets: Vec<Target> = Vec::new();
    let mut section = Section::Outside;
    let mut found = false;
    let mut lines = body.lines().peekable();
    while let Some(line) = lines.next() {
        // Codex also accepts an indented end marker on the last line of the text.
        let last = lines.peek().is_none();
        let marker = if section == Section::Update && !(last && line.trim() == END_PATCH) {
            line.trim_end()
        } else {
            line.trim()
        };
        if section == Section::Outside {
            if marker == BEGIN_PATCH {
                section = Section::NoFile;
                found = true;
            } else if marker.starts_with("*** ") {
                return None;
            }
            continue;
        }
        let in_file = matches!(section, Section::Add | Section::Update);
        let header = |name: &str| {
            marker
                .strip_prefix(name)
                .map(str::trim)
                .filter(|path| !path.is_empty())
        };
        let add = header("*** Add File: ");
        if marker == END_PATCH {
            section = Section::Outside;
        } else if let Some(path) = add.or_else(|| header("*** Update File: ")) {
            targets.push(Target {
                path: path.to_owned(),
                text: String::new(),
            });
            section = if add.is_some() { Section::Add } else { Section::Update };
        } else if header("*** Delete File: ").is_some() {
            section = Section::NoFile;
        } else if let Some(path) = header("*** Move to: ") {
            targets.last_mut().filter(|_| in_file)?.path = path.to_owned();
        } else if let Some(added) = line.strip_prefix('+') {
            let target = targets.last_mut().filter(|_| in_file)?;
            target.text.push_str(added);
            target.text.push('\n');
        } else if marker.starts_with("***")
            && marker != "*** End of File"
            && header("*** Environment ID:").is_none()
        {
            return None;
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
