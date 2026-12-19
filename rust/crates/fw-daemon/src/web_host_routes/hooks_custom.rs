//! Persist custom hook declarations. Saving a command never installs or runs it.

use super::hooks_config::{HOOK_LIMITS, lock_for_edit, read_object};
use super::*;

const STORE_FILE: &str = "custom-hooks.json";
const STORE_SCHEMA: u8 = 1;
const MAX_NAME_BYTES: usize = 256;
const MAX_MATCHER_BYTES: usize = 1024;
const MAX_COMMAND_CHARS: usize = 8_000;
const MAX_CUSTOM_HOOKS: usize = 256;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CustomHook {
    name: String,
    trigger: String,
    #[serde(default)]
    matcher: String,
    command: String,
    #[serde(default)]
    enabled: bool,
}

impl CustomHook {
    fn valid(&self) -> bool {
        !self.name.trim().is_empty()
            && self.name.len() <= MAX_NAME_BYTES
            && !self.name.chars().any(char::is_control)
            && matches!(
                self.trigger.as_str(),
                "PreToolUse" | "PostToolUse" | "SessionStart" | "Stop" | "Custom"
            )
            && self.matcher.len() <= MAX_MATCHER_BYTES
            && !self.matcher.chars().any(char::is_control)
            && !self.command.trim().is_empty()
            && self.command.chars().count() <= MAX_COMMAND_CHARS
            && !self
                .command
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema_version: u8,
    hooks: BTreeMap<String, CustomHook>,
}

pub(super) struct CustomHooksStore {
    path: PathBuf,
}

impl CustomHooksStore {
    pub(super) fn new(dir: &Path) -> Self {
        Self {
            path: dir.join(STORE_FILE),
        }
    }

    fn load(&self) -> io::Result<Document> {
        let Some(value) = read_object(&self.path, HOOK_LIMITS)? else {
            return Ok(Document {
                schema_version: STORE_SCHEMA,
                hooks: BTreeMap::new(),
            });
        };
        let doc: Document = serde_json::from_value(value)?;
        if doc.schema_version != STORE_SCHEMA
            || doc.hooks.len() > MAX_CUSTOM_HOOKS
            || doc.hooks.iter().any(|(id, hook)| {
                id.is_empty() || !id.bytes().all(|b| b.is_ascii_hexdigit()) || !hook.valid()
            })
        {
            return Err(invalid("malformed custom hooks"));
        }
        Ok(doc)
    }

    pub(super) fn list(&self) -> Response {
        let Ok(doc) = self.load() else {
            return error(503, "custom_hooks_unavailable");
        };
        let hooks: Vec<_> = doc
            .hooks
            .into_iter()
            .map(|(id, hook)| {
                let mut entry = json!(hook);
                entry["id"] = id.into();
                entry
            })
            .collect();
        json_response(
            200,
            &json!({"schema_version": SCHEMA_VERSION, "ok": true, "hooks": hooks}),
        )
    }

    pub(super) fn create(&self, hook: CustomHook) -> Response {
        if !hook.valid() {
            return error(400, "invalid_custom_hook");
        }
        let Ok(_lock) = lock_for_edit(&self.path) else {
            return error(503, "custom_hooks_unavailable");
        };
        let Ok(mut doc) = self.load() else {
            return error(503, "custom_hooks_unavailable");
        };
        if doc.hooks.len() >= MAX_CUSTOM_HOOKS {
            return error(409, "custom_hook_limit_reached");
        }
        let Ok(id) = nonce() else {
            return error(500, "hooks_write_failed");
        };
        let mut entry = json!(hook);
        entry["id"] = json!(id);
        if doc.hooks.insert(id, hook).is_some() {
            return error(500, "hooks_write_failed");
        }
        let Ok(encoded) = serde_json::to_vec(&doc) else {
            return error(500, "hooks_write_failed");
        };
        if encoded.len() > MAX_HOOKS_CONFIG_FILE_BYTES {
            return error(413, "payload_too_large");
        }
        if atomic(&self.path, &encoded, None).is_err() {
            return error(500, "hooks_write_failed");
        }
        json_response(
            201,
            &json!({"schema_version": SCHEMA_VERSION, "ok": true, "hook": entry}),
        )
    }
}
