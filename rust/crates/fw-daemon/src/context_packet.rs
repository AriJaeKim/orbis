#![forbid(unsafe_code)]
//! Supplemental bytes only. Never truncate a task or part of a mandatory section.
use crate::{dynamic_rag::RagPolicyStore, personal_rag, project_rules::Source};
use fw_core::prompt_compiler::canonical::canonical_json_string;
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

/// Labels whose payloads are turn-volatile and must stay out of Bands 0–1 (`stable_header`).
const VOLATILE_OPTIONAL_LABELS: [&str; 2] = ["routine", "observation_digest"];

/// Split context packet separating KV-cache-frozen Bands 0–1 (`stable_header`)
/// from turn-volatile metadata (`volatile_tail`: git `branch`/`commit`, `routine` prefs,
/// and `observation_digest`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SplitPacket {
    pub(crate) stable_header: String,
    pub(crate) volatile_tail: String,
}

impl SplitPacket {
    /// Only a daemon-assembled prefix may precede revision metadata. Never infer its
    /// boundary from markers in caller text, which can imitate the frozen envelope.
    pub(crate) fn insert_after_frozen(&self, system: &mut String, frozen_bytes: usize) {
        system.insert_str(frozen_bytes, &self.stable_header);
    }
}

pub(crate) struct Packet {
    identity: serde_json::Value,
    volatile_git: Option<serde_json::Value>,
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
            let (value, truncated) = crate::workspace_routes::run_git_bounded(root, args)?;
            if truncated {
                return None;
            }
            let value = value.trim();
            (!value.is_empty() && value.len() <= 256)
                .then(|| fw_core::secrets::redact_string(value))
        };
        let name = root
            .or_else(|| repo.filter(|path| source.is_some_and(|s| visible(&s.0, path))))
            .and_then(Path::file_name)
            .and_then(|n| n.to_str())
            .map(fw_core::secrets::redact_string);
        let branch = git(&["branch", "--show-current"]);
        let commit = git(&["rev-parse", "--verify", "HEAD"]);
        let volatile_git = (branch.is_some() || commit.is_some())
            .then(|| json!({"branch": branch, "commit": commit}));
        // Frozen identity holds ONLY stable project/repo identifiers (zero git HEAD/branch).
        let identity = json!({"project_id": project, "repo": name});
        Self {
            identity,
            volatile_git,
            limit: audience.bytes(),
        }
    }

    pub(crate) fn bounded(mut self, limit: usize) -> Self {
        self.limit = self.limit.min(limit);
        self
    }

    /// Build a split context packet keeping `stable_header` 100% free of volatile `git HEAD`/
    /// `branch`, `source_hashes["routine"]`, `routine` prefs, and `observation_digest`.
    pub(crate) fn build_split(
        &self,
        mandatory: &str,
        extra_bytes: usize,
        optional: &[(&str, &str)],
    ) -> Result<SplitPacket, &'static str> {
        let available = self
            .limit
            .checked_sub(mandatory.len().saturating_add(extra_bytes))
            .ok_or("protected_context_too_large")?;
        let mut fields = self.identity.clone();
        fields["source_hashes"] = json!({"mandatory": hash(mandatory)});
        let render = |v: &serde_json::Value| {
            let encoded = canonical_json_string(v);
            let rev = hash(&encoded);
            format!("\n\nOrbis context revision {rev}\n{encoded}\n")
        };
        let mut header = render(&fields);
        if header.len() > available {
            return Err("protected_context_too_large");
        }
        let mut stable_data = String::new();
        let mut volatile_tail = String::new();

        // Non-volatile optional items may join the stable prefix with deterministic hashes.
        for &(label, text) in optional {
            if text.is_empty() || VOLATILE_OPTIONAL_LABELS.contains(&label) {
                continue;
            }
            if text.len() > available {
                continue;
            }
            let mut candidate = fields.clone();
            candidate["source_hashes"][label] = json!(hash(text));
            let next = render(&candidate);
            if next.len() + stable_data.len() + text.len() <= available {
                header = next;
                fields = candidate;
                stable_data.push_str(text);
            }
        }
        header.push_str(&stable_data);

        // Volatile git HEAD/branch + routine prefs + observation_digest go to the volatile tail only.
        let mut remaining = available.saturating_sub(header.len());
        if let Some(git_meta) = &self.volatile_git {
            let git_block = format!(
                "\n\nOrbis volatile git state\n{}\n",
                canonical_json_string(git_meta)
            );
            if git_block.len() <= remaining {
                volatile_tail.push_str(&git_block);
                remaining -= git_block.len();
            }
        }
        for &(label, text) in optional {
            if text.is_empty() || !VOLATILE_OPTIONAL_LABELS.contains(&label) {
                continue;
            }
            if text.len() <= remaining {
                volatile_tail.push_str(text);
                remaining -= text.len();
            }
        }

        Ok(SplitPacket {
            stable_header: header,
            volatile_tail,
        })
    }

    /// Mandatory and already assembled bytes are charged but stay in their original
    /// transport slots (including the system prefix and any protected history).
    ///
    /// Preserves caller order for `optional` payloads in the combined delegate supplement
    /// while keeping volatile `git HEAD`/`branch` and `routine` out of `source_hashes`.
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
        fields["source_hashes"] = json!({"mandatory": hash(mandatory)});
        let render = |v: &serde_json::Value| {
            let encoded = canonical_json_string(v);
            let rev = hash(&encoded);
            format!("\n\nOrbis context revision {rev}\n{encoded}\n")
        };
        let mut header = render(&fields);
        if header.len() > available {
            return Err("protected_context_too_large");
        }
        let mut data = String::new();
        if let Some(git_meta) = &self.volatile_git {
            let git_block = format!(
                "\n\nOrbis volatile git state\n{}\n",
                canonical_json_string(git_meta)
            );
            if header.len() + data.len() + git_block.len() <= available {
                data.push_str(&git_block);
            }
        }
        for &(label, text) in optional {
            if text.is_empty() || text.len() > available {
                continue;
            }
            if VOLATILE_OPTIONAL_LABELS.contains(&label) {
                if header.len() + data.len() + text.len() <= available {
                    data.push_str(text);
                }
            } else {
                let mut candidate = fields.clone();
                candidate["source_hashes"][label] = json!(hash(text));
                let next = render(&candidate);
                if next.len() + data.len() + text.len() <= available {
                    header = next;
                    fields = candidate;
                    data.push_str(text);
                }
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
        let fixture = crate::rag_indexer::Fixture::new();
        let dir = fixture.0.join("sealed-fixture");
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
            let request = "\u{03c0}".repeat(25000);
            let mandatory = "\u{03c0}".repeat(512);
            let optional = "\u{1f980}".repeat(kib * 256);
            let supplement = packet
                .build(&mandatory, 0, &[("large", &optional), ("small", "brief")])
                .unwrap();
            assert!(supplement.len() + mandatory.len() <= kib * 1024);
            assert!(supplement.ends_with("brief"));
            assert!(supplement.contains(&hash("brief")));
            assert!(format!("{request}{mandatory}{supplement}").starts_with(&request));
            assert!(packet.build(&"\u{03c0}".repeat(kib * 512), 0, &[]).is_err());
            assert!(packet.build("", kib * 1024 + 1, &[]).is_err());
        }
    }

    #[test]
    fn volatile_git_head_branch_and_routine_prefs_never_mutate_stable_header() {
        let mut p1 = Packet::new(Audience::Orchestrator, Some("orbis"), None, None);
        p1.volatile_git = Some(json!({"branch": "feat/a", "commit": "111111111111"}));
        let mut p2 = Packet::new(Audience::Orchestrator, Some("orbis"), None, None);
        p2.volatile_git = Some(json!({"branch": "feat/b", "commit": "222222222222"}));

        let s1 = p1
            .build_split("mandatory rules", 0, &[("routine", "pref A"), ("observation_digest", "obs A")])
            .unwrap();
        let s2 = p2
            .build_split("mandatory rules", 0, &[("routine", "pref B"), ("observation_digest", "obs B")])
            .unwrap();

        assert_eq!(
            s1.stable_header, s2.stable_header,
            "git HEAD/branch, routine prefs, and observation_digest must not enter stable_header"
        );
        assert!(!s1.stable_header.contains("111111111111"));
        assert!(!s1.stable_header.contains("feat/a"));
        assert!(!s1.stable_header.contains("routine"));
        assert!(!s1.stable_header.contains("pref A"));
        assert!(!s1.stable_header.contains("obs A"));

        assert!(s1.volatile_tail.contains("111111111111"));
        assert!(s1.volatile_tail.contains("feat/a"));
        assert!(s1.volatile_tail.contains("pref A"));
        assert!(s1.volatile_tail.contains("obs A"));
        assert!(s2.volatile_tail.contains("222222222222"));
        assert!(s2.volatile_tail.contains("feat/b"));
        assert!(s2.volatile_tail.contains("pref B"));
        assert!(s2.volatile_tail.contains("obs B"));
    }
}
