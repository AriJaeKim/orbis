//! Supplemental bytes only. Never truncate a task or part of a mandatory section.
use crate::{dynamic_rag::RagPolicyStore, personal_rag, project_rules::Source};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::Path;

pub(crate) enum Audience {
    Orchestrator,
    Delegate,
    Local,
}
impl Audience {
    pub(crate) fn bytes(&self) -> usize {
        (match self {
            Self::Orchestrator => 22,
            Self::Delegate => 16,
            Self::Local => 8,
        }) * 1024
    }
}

fn hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text))
}

pub(crate) fn visible(dir: &Path, path: &Path) -> bool {
    RagPolicyStore::new(dir)
        .load()
        .ok()
        .and_then(|p| personal_rag::exclusion_keys(&p.excluded_paths).ok())
        .is_some_and(|keys| {
            crate::file_policy::load(Some(dir))
                .ok()
                .is_some_and(|policy| {
                    crate::file_policy::index_visible(path, &policy, &keys).unwrap_or(false)
                })
        })
}

pub(crate) struct Packet {
    identity: serde_json::Value,
    limit: usize,
}
impl Packet {
    pub(crate) fn new(
        audience: Audience,
        project: Option<&str>,
        source: Option<&Source>,
        repo: Option<&Path>,
    ) -> Self {
        let root = source.and_then(|s| {
            let row = s.lookup(project, repo)?;
            let name = row["workspace"].as_str()?;
            let (_, root) = s.1.resolve_root(name)?;
            visible(&s.0, root).then_some(root)
        });
        // Only a configured root may run Git. Never resolve a caller-supplied path here.
        let git = |args: &[&str]| {
            let root = root?;
            let value = crate::workspace_routes::run_git_bounded(root, args)?;
            let value = value.trim();
            (!value.is_empty() && value.len() <= 256)
                .then(|| fw_core::secrets::redact_string(value))
        };
        let name = root
            .or_else(|| repo.filter(|path| source.is_some_and(|s| visible(&s.0, path))))
            .and_then(Path::file_name)
            .and_then(|n| n.to_str())
            .map(fw_core::secrets::redact_string);
        let identity = json!({"project_id":project,"repo":name,
            "branch":git(&["branch","--show-current"]),"commit":git(&["rev-parse","--verify","HEAD"])});
        Self {
            identity,
            limit: audience.bytes(),
        }
    }

    /// Hash the application-added portions without fingerprinting the submitted text.
    pub(crate) fn supplemental(mut self, rendered: &str, user: &str) -> Self {
        if let Some((prefix, suffix)) = rendered.split_once(user) {
            if !prefix.is_empty() {
                self.identity["prefix_sha256"] = json!(hash(prefix));
            }
            if !suffix.is_empty() {
                self.identity["tail_sha256"] = json!(hash(suffix));
            }
        }
        self
    }

    /// Mandatory and already assembled bytes are charged but stay in their original
    /// transport slots (including the system prefix and any protected history).
    pub(crate) fn build(
        &self,
        mandatory: &str,
        extra_bytes: usize,
        optional: &[(&str, &str)],
    ) -> Result<String, &'static str> {
        let available = self
            .limit
            .checked_sub(mandatory.len().saturating_add(extra_bytes))
            .ok_or("protected_context_too_large")?;
        let mut fields = self.identity.clone();
        fields["source_hashes"] = json!({"mandatory":hash(mandatory)});
        let render = |v: &serde_json::Value| {
            let rev = hash(&v.to_string());
            format!("\n\nOrbis context revision {rev}\n{v}\n")
        };
        let mut header = render(&fields);
        if header.len() > available {
            return Err("protected_context_too_large");
        }
        let mut data = String::new();
        for &(label, text) in optional {
            if text.is_empty() || text.len() > available {
                continue;
            }
            let mut candidate = fields.clone();
            candidate["source_hashes"][label] = json!(hash(text));
            let next = render(&candidate);
            if next.len() + data.len() + text.len() <= available {
                header = next;
                fields = candidate;
                data.push_str(text);
            }
        }
        header.push_str(&data);
        Ok(header)
    }
}

/// Block a query referencing a private path before any embedding, cache key
/// generation or retrieval. Index enumeration uses the same exclusion keys.
pub(crate) fn private_query(paths: &[String], query: &str, touched: &[String]) -> bool {
    if paths.is_empty() {
        return false;
    }
    let Ok(keys) = personal_rag::exclusion_keys(paths) else {
        return true;
    };
    let normalize = |s: &str| s.replace('\\', "/").to_lowercase();
    let text = normalize(query);
    paths.iter().any(|p| text.contains(&normalize(p)))
        || touched.iter().any(|p| {
            let path = Path::new(p);
            path.is_absolute() && personal_rag::explicitly_excluded(path, &keys)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn configured_privacy_blocks_queries_before_retrieval() {
        let root = crate::storage::tests::TempDir::new("synthetic-privacy");
        let dir = root.path().join("sealed-fixture");
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("note.txt");
        std::fs::write(&file, b"synthetic").unwrap();
        assert!(visible(root.path(), &file));
        let paths = vec![dir.to_str().unwrap().to_owned()];
        let store = RagPolicyStore::new(root.path());
        std::fs::write(
            store.policy_path(),
            json!({"schema_version":1,"excluded_paths":paths}).to_string(),
        )
        .unwrap();
        assert!(!visible(root.path(), &file));
        assert!(private_query(&paths, file.to_str().unwrap(), &[]));
        assert!(private_query(
            &paths,
            "read",
            &[file.to_str().unwrap().into()]
        ));
        assert!(!private_query(&paths, "src/lib.rs", &[]));
        let stage = crate::dynamic_rag::DynamicRagStage::with_policy_store(store, None);
        let raw = file.to_str().unwrap();
        let result = stage.execute(&crate::dynamic_rag::RagRouteInput::for_prompt(raw), raw);
        assert_eq!(result.trace.rag_reason, "excluded_path");
        assert_eq!(result.prompt, raw);
    }
    #[test]
    fn budgets_include_framing_and_never_clip_the_user_or_rules() {
        for (kind, kib) in [
            (Audience::Orchestrator, 22),
            (Audience::Delegate, 16),
            (Audience::Local, 8),
        ] {
            let packet = Packet::new(kind, Some("demo"), None, None);
            let request = "?".repeat(25000);
            let mandatory = "?".repeat(512);
            let optional = "??".repeat(kib * 256);
            let supplement = packet
                .build(&mandatory, 0, &[("large", &optional), ("small", "brief")])
                .unwrap();
            assert!(supplement.len() + mandatory.len() <= kib * 1024);
            assert!(supplement.ends_with("brief"));
            assert!(supplement.contains(&hash("brief")));
            assert!(format!("{request}{mandatory}{supplement}").starts_with(&request));
            assert!(packet.build(&"?".repeat(kib * 512), 0, &[]).is_err());
            assert!(packet.build("", kib * 1024 + 1, &[]).is_err());
        }
    }
}
