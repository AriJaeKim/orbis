use super::*;
use fw_core::direct_cli_runner::{CLAUDE_ENABLE_TOOL_SEARCH_ENV, CLAUDE_MAX_MCP_OUTPUT_TOKENS_ENV};
use fw_core::json::{Limits, parse_strict};
use toml_edit::{DocumentMut, Item};

const ENV: [(&str, &str); 3] = [
    ("enable_tool_search", CLAUDE_ENABLE_TOOL_SEARCH_ENV),
    ("max_mcp_output_tokens", CLAUDE_MAX_MCP_OUTPUT_TOKENS_ENV),
    ("auto_compact_window", "CLAUDE_CODE_AUTO_COMPACT_WINDOW"),
];

pub(super) fn settings(provider: EfficiencyProvider, request: Option<&EfficiencyApply>) -> Fields {
    let values = match provider {
        Claude => request.map_or_else(|| json!(EfficiencyClaude::default()), |r| json!(r.claude)),
        Codex => request.map_or_else(|| json!(EfficiencyCodex::default()), |r| json!(r.codex)),
        Gemini => return Fields::new(),
    };
    serde_json::from_value(values).expect("typed settings object")
}

fn invalid() -> Response {
    error(409, "invalid_provider_config")
}

pub(super) struct Plan {
    pub current: Fields,
    pub diff: Vec<EfficiencyDiff>,
    pub bytes: Vec<u8>,
}

impl Plan {
    pub fn build(
        provider: EfficiencyProvider,
        original: Option<&[u8]>,
        target: &Fields,
    ) -> Result<Self> {
        if original.is_some_and(|bytes| bytes.starts_with(b"\xef\xbb\xbf")) {
            return Err(invalid());
        }
        let mut plan = Self {
            current: Fields::new(),
            diff: vec![],
            bytes: vec![],
        };
        match provider {
            Claude => plan.claude(original.unwrap_or(b"{}"), target)?,
            Codex => plan.codex(original.unwrap_or_default(), target)?,
            Gemini => {}
        }
        Ok(plan)
    }

    fn change(&mut self, key: &str, before: Value, after: &Value) -> bool {
        self.current.insert(key.into(), before.clone());
        if before == *after {
            return false;
        }
        self.diff.push(EfficiencyDiff {
            field: key.into(),
            before,
            after: after.clone(),
        });
        true
    }

    fn claude(&mut self, bytes: &[u8], target: &Fields) -> Result<()> {
        let mut doc = parse_strict(bytes, Limits::default()).map_err(|_| invalid())?;
        let root = doc.as_object_mut().ok_or_else(invalid)?;
        let env = root
            .entry("env")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or_else(invalid)?;
        for (key, var) in ENV {
            let after = &target[key];
            // Never echo arbitrary text, even in a managed field.
            let before = match env.get(var) {
                None => Value::Null,
                Some(Value::String(s)) if after.is_boolean() => match s.as_str() {
                    "true" => json!(true),
                    "false" => json!(false),
                    "auto" => json!("auto"),
                    _ if s
                        .strip_prefix("auto:")
                        .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                        .and_then(|n| n.parse::<u8>().ok())
                        .is_some_and(|pct| pct <= 100) =>
                    {
                        json!(s)
                    }
                    _ => json!("invalid"),
                },
                Some(Value::String(s)) => s
                    .bytes()
                    .all(|b| b.is_ascii_digit())
                    .then(|| s.parse::<u32>().ok())
                    .flatten()
                    .map_or(json!("invalid"), |n| json!(n)),
                Some(Value::Object(_) | Value::Array(_)) => return Err(invalid()),
                Some(_) => json!("invalid"),
            };
            if self.change(key, before, after) {
                env.insert(var.into(), Value::String(after.to_string()));
            }
        }
        if !self.diff.is_empty() {
            self.bytes = serde_json::to_vec_pretty(&doc).map_err(|_| invalid())?;
            self.bytes.push(b'\n');
        }
        Ok(())
    }

    fn codex(&mut self, bytes: &[u8], target: &Fields) -> Result<()> {
        let text = std::str::from_utf8(bytes).map_err(|_| invalid())?;
        let mut doc = text.parse::<DocumentMut>().map_err(|_| invalid())?;
        for (key, after) in target {
            let before = match doc.get(key) {
                None => Value::Null,
                Some(item) if !item.is_value() || item.is_array() || item.is_inline_table() => {
                    return Err(invalid());
                }
                Some(item) if after.is_string() => match item.as_str() {
                    Some(
                        s @ ("none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
                        | "ultra" | "persistent"),
                    ) => json!(s),
                    _ => json!("invalid"),
                },
                Some(item) => item.as_integer().map_or(json!("invalid"), |n| json!(n)),
            };
            if !self.change(key, before, after) {
                continue;
            }
            let mut value = match after.as_str() {
                Some(s) => toml_edit::Value::from(s),
                None => toml_edit::Value::from(after.as_i64().ok_or_else(invalid)?),
            };
            if let Some(old) = doc.get(key).and_then(Item::as_value) {
                *value.decor_mut() = old.decor().clone();
            }
            doc[key] = Item::Value(value);
        }
        if !self.diff.is_empty() {
            self.bytes = doc.to_string().into_bytes();
        }
        Ok(())
    }
}
