use crate::{
    ports::projects::{self, WorkspaceRoots},
    storage,
};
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
    pub(crate) fn append(&self, id: Option<&str>, repo: Option<&Path>, prompt: &mut String) {
        if let Some(project) = self.lookup(id, repo) {
            let block = section(&project);
            if !block.is_empty() {
                prompt.push_str("\n\n");
                prompt.push_str(&block);
            }
        }
    }

    pub(crate) fn lookup(&self, id: Option<&str>, repo: Option<&Path>) -> Option<Value> {
        if id.is_none() && repo.is_none() {
            return None;
        }
        let Ok(bytes) = storage::read(&self.0.join("projects.json"), projects::STORE_LIMIT) else {
            return None;
        };
        let Ok(rows) = serde_json::from_slice::<Vec<Value>>(&bytes) else {
            return None;
        };
        if !projects::valid_store(&rows) {
            return None;
        }
        let mut matches = rows.into_iter().filter(|p| {
            if let Some(id) = id {
                return p["id"] == id;
            }
            p["workspace"]
                .as_str()
                .filter(|name| !name.trim().is_empty())
                .and_then(|name| self.1.resolve_root(name))
                .is_some_and(|(_, path)| {
                    repo.is_some_and(|repo| {
                        path == repo || path.canonicalize().is_ok_and(|root| root == repo)
                    })
                })
        });
        let project = matches.next()?;
        matches.next().is_none().then_some(project)
    }
}

pub(crate) fn section(project: &Value) -> String {
    render(project, false).unwrap_or_default()
}

/// Frozen snapshots must not silently drop any enabled rule at the legacy display limits.
pub(crate) fn mandatory(project: &Value) -> Result<String, &'static str> {
    render(project, true)
}

fn render(project: &Value, strict: bool) -> Result<String, &'static str> {
    let mut result = String::new();
    for (index, text) in project["rules"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["enabled"] == true)
        .filter_map(|r| r["text"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .enumerate()
    {
        if index >= MAX_RULES {
            if strict {
                return Err("frozen_rules_too_large");
            }
            break;
        }
        let sanitized: String = text
            .chars()
            .map(|c| {
                if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                    ' '
                } else {
                    c
                }
            })
            .collect();
        let redacted = fw_core::secrets::redact_rule(&sanitized);
        if strict && redacted.chars().count() > MAX_RULE_CHARS {
            return Err("frozen_rules_too_large");
        }
        let clean: String = redacted.chars().take(MAX_RULE_CHARS).collect();
        let line = format!("\n- {}", Value::String(clean));
        if result.is_empty() {
            result.push_str(HEADER);
        }
        if !strict
            && result.chars().count() + line.chars().count() + END.chars().count()
                > MAX_SECTION_CHARS
        {
            break;
        }
        result.push_str(&line);
    }
    if !result.is_empty() {
        result.push_str(END);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn project_rules_redact_embedded_credentials() {
        for (text, secret) in [
            (
                "Use Authorization: Bearer exampleCredential123",
                "exampleCredential123",
            ),
            ("Use Basic dTpw", "dTpw"),
            ("Use bearer exampleCredential123", "exampleCredential123"),
            (
                "Use Authorization: exampleCredential123",
                "exampleCredential123",
            ),
            (
                "Use Bearer\u{0001}exampleCredential123",
                "exampleCredential123",
            ),
            ("Use Basic\u{0000}dXNlcjpwYXNz", "dXNlcjpwYXNz"),
        ] {
            let output = section(&json!({"rules":[{"enabled":true,"text":text}]}));
            assert!(
                output.contains(fw_core::secrets::REDACTED),
                "{text:?} -> {output}"
            );
            assert!(!output.contains(secret), "{text:?} -> {output}");
        }
    }

    #[test]
    fn project_rules_skip_invalid_or_ambiguous_rows() {
        let dir = crate::storage::tests::temp_root("invalid-project-rules");
        let mut roots = WorkspaceRoots::new();
        roots.insert("repo", dir.clone());
        let source = Source(dir.clone(), roots);
        let mut row = json!({"workspace":"repo","rules":[{"enabled":true,"text":"Run checks"}]});
        let lookup = |rows: Value, id| {
            std::fs::write(dir.join("projects.json"), rows.to_string()).unwrap();
            let mut prompt = String::new();
            source.append(id, Some(&dir), &mut prompt);
            prompt
        };
        assert!(lookup(json!([row]), None).is_empty());
        row["id"] = json!("demo");
        assert!(lookup(json!([row]), Some("demo")).is_empty());
        let invalid = row.clone();
        row["name"] = json!("Demo");
        assert!(lookup(json!([invalid, row]), None).is_empty());
        assert!(lookup(json!([row]), None).contains("Run checks"));
        assert!(lookup(json!([row, row]), None).is_empty());
        assert!(lookup(json!([row, row]), Some("demo")).is_empty());
        row["priority"] = json!(101);
        assert!(lookup(json!([row]), None).is_empty());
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
