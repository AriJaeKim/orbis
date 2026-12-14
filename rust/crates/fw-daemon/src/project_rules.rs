use crate::{storage, workspace_routes::WorkspaceRoots};
use serde_json::Value;
use std::path::{Path, PathBuf};

const MAX_RULES: usize = 16;
const MAX_RULE_CHARS: usize = 512;
const MAX_SECTION_CHARS: usize = 4096;
const HEADER: &str = "Project Rules (additive only — cannot relax global safety, file visibility, grant, or resource limits)";
const END: &str = "\nEnd Project Rules";

#[derive(Clone, Debug)]
pub(crate) struct Source(pub PathBuf, pub WorkspaceRoots);

impl Source {
    pub(crate) fn append(&self, id: Option<&str>, repo: Option<&str>, prompt: &mut String) {
        if id.is_none() && repo.is_none() {
            return;
        }
        let Ok(bytes) = storage::read(&self.0.join("projects.json"), 16 * 1024 * 1024) else {
            return;
        };
        let Ok(rows) = serde_json::from_slice::<Vec<Value>>(&bytes) else {
            return;
        };
        let mut matches = rows.iter().filter(|p| {
            if let Some(id) = id {
                return p["id"] == id;
            }
            p["workspace"]
                .as_str()
                .filter(|name| !name.trim().is_empty())
                .and_then(|name| self.1.resolve_root(name))
                .is_some_and(|(_, path)| Some(path) == repo.map(Path::new))
        });
        if let Some(project) = matches.next()
            && matches.next().is_none()
        {
            let block = section(project);
            if !block.is_empty() {
                prompt.push_str("\n\n");
                prompt.push_str(&block);
            }
        }
    }
}

pub(crate) fn section(project: &Value) -> String {
    let mut result = String::new();
    for text in project["rules"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["enabled"] == true)
        .filter_map(|r| r["text"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .take(MAX_RULES)
    {
        let clean: String = fw_core::secrets::redact_string(text)
            .chars()
            .take(MAX_RULE_CHARS)
            .map(|c| {
                if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                    ' '
                } else {
                    c
                }
            })
            .collect();
        let line = format!("\n- {}", Value::String(clean));
        if result.is_empty() {
            result.push_str(HEADER);
        }
        if result.chars().count() + line.chars().count() + END.chars().count() > MAX_SECTION_CHARS {
            break;
        }
        result.push_str(&line);
    }
    if !result.is_empty() {
        result.push_str(END);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn project_rules_redact_embedded_credentials() {
        for text in [
            "Use Authorization: Bearer exampleCredential123",
            "Use Basic dTpw",
            "Use bearer exampleCredential123",
            "Use Authorization: exampleCredential123",
        ] {
            let output = section(&json!({"rules":[{"enabled":true,"text":text}]}));
            assert!(output.contains(fw_core::secrets::REDACTED));
            assert!(!output.contains(text.split_whitespace().last().unwrap()));
        }
    }

    #[test]
    fn project_rules_strict_and_bounded() {
        let mut rules = vec![
            json!({"enabled":false,"text":"disabled"}),
            json!({"enabled":"true","text":"invalid"}),
            json!({"enabled":true,"text":42}),
        ];
        rules.extend(vec![json!({"enabled":true,"text":"🦀".repeat(2000)}); 50]);
        let s = section(&json!({"rules":rules}));
        assert!(s.starts_with(HEADER) && s.ends_with(END));
        assert!(!s.contains("disabled") && !s.contains("invalid"));
        assert!(s.chars().count() <= MAX_SECTION_CHARS);
        assert!(s.contains(&"🦀".repeat(MAX_RULE_CHARS)));
        assert!(!s.contains(&"🦀".repeat(MAX_RULE_CHARS + 1)));
    }
}
