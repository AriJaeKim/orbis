#![forbid(unsafe_code)]
//! Supplemental bytes only. Never truncate a task or part of a mandatory section.
use crate::context_policy::TurnBudget;
use crate::{dynamic_rag::RagPolicyStore, personal_rag, project_rules::Source};
use fw_core::prompt_compiler::canonical::{ContentClass, canonical_json_string, estimate_tokens, opaque_capacity, opaque_tokens};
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

/// The existing transport fields carry stable_prefix and volatile_turn respectively.
/// Rules and static guidance stay in the protected envelope ahead of the header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SplitPacket {
    pub(crate) stable_header: String,
    pub(crate) volatile_tail: String,
    pub(crate) history_capacity: usize,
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
    tokens: u32,
}
impl Packet {
    pub(crate) fn new(
        audience: Audience,
        project: Option<&str>,
        source: Option<&Source>,
        repo: Option<&Path>,
    ) -> Self {
        let budget = TurnBudget::load(source.map(|s| s.0.as_path()));
        Self::with_budget(audience, project, source, repo, budget)
    }

    pub(crate) fn with_budget(
        audience: Audience,
        project: Option<&str>,
        source: Option<&Source>,
        repo: Option<&Path>,
        budget: TurnBudget,
    ) -> Self {
        let row = source.and_then(|s| s.lookup(project, repo));
        let root = source.and_then(|s| {
            let row = row.as_ref()?;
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
        // The system string can include an arbitrary caller suffix. Only hash
        // locally sourced rules, never that suffix or retrieved project memory.
        let rules = row
            .as_ref()
            .and_then(|r| crate::project_rules::mandatory(r).ok());
        let identity = json!({"project_id": project, "repo": name,
            "source_hashes": {"mandatory": hash(rules.as_deref().unwrap_or_default())}});

        Self {
            identity,
            volatile_git,
            limit: audience.bytes().min(budget.bytes),
            tokens: budget.tokens,
        }
    }

    pub(crate) fn limit(&self) -> usize {
        self.limit
    }

    pub(crate) fn bounded(mut self, limit: usize) -> Self {
        self.limit = self.limit.min(limit);
        self
    }

    /// The prefix is rendered before looking at any per-turn data. Even
    /// future, unrecognized optional sources are volatile by default.
    pub(crate) fn build_split(
        &self,
        mandatory: &str,
        extra_bytes: usize,
        optional: &[(&str, &str)],
    ) -> Result<SplitPacket, &'static str> {
        let encoded = canonical_json_string(&self.identity);
        let rev = hash(&encoded);
        let stable_prefix = format!("\n\nOrbis context revision {rev}\n{encoded}\n");
        let remaining = self
            .limit
            .checked_sub(mandatory.len())
            .and_then(|n| n.checked_sub(extra_bytes))
            .and_then(|n| n.checked_sub(stable_prefix.len()))
            .ok_or("protected_context_too_large")?;
        let tokens = self
            .tokens
            .checked_sub(estimate_tokens(mandatory, ContentClass::Mixed))
            .and_then(|n| n.checked_sub(estimate_tokens(&stable_prefix, ContentClass::JsonSchema)))
            .ok_or("protected_context_too_large")?;

        let tokens = tokens.checked_sub(opaque_tokens(extra_bytes))
            .ok_or("protected_context_too_large")?;

        // Admit whole items only. Estimate the combined tail so rounding
        // and UTF-8 accounting match the budget report.
        let mut volatile_turn = String::new();
        let mut append = |text: &str| {
            let start = volatile_turn.len();
            if !text.is_empty() && text.len() <= remaining - start {
                volatile_turn.push_str(text);
                if estimate_tokens(&volatile_turn, ContentClass::Mixed) > tokens {
                    volatile_turn.truncate(start);
                }
            }
        };
        if let Some(git) = &self.volatile_git {
            append(&format!(
                "\n\nOrbis volatile git state\n{}\n",
                canonical_json_string(git)
            ));
        }
        for &(_, text) in optional {
            append(text);
        }
        Ok(SplitPacket {
            stable_header: stable_prefix,
            history_capacity: opaque_capacity(tokens - estimate_tokens(&volatile_turn, ContentClass::Mixed)),
            volatile_tail: volatile_turn,
        })
    }

    /// Delegates use one transport slot for the same two bands.
    pub(crate) fn build(
        &self,
        mandatory: &str,
        extra_bytes: usize,
        optional: &[(&str, &str)],
    ) -> Result<String, &'static str> {
        let split = self.build_split(mandatory, extra_bytes, optional)?;
        Ok(split.stable_header + &split.volatile_tail)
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
            assert!(!supplement.contains(&hash("brief")));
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
            .build_split(
                "mandatory rules",
                0,
                &[("routine", "pref A"), ("observation_digest", "obs A")],
            )
            .unwrap();
        let s2 = p2
            .build_split(
                "mandatory rules",
                0,
                &[("routine", "pref B"), ("observation_digest", "obs B")],
            )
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

    #[test]
    fn stable_prefix_is_byte_identical_across_100_turns_and_sessions() {
        let mut first = None;
        for turn in 0..100 {
            let mut packet = Packet::new(Audience::Orchestrator, Some("demo"), None, None);
            packet.volatile_git = Some(json!({"branch":format!("branch-{turn}"),"commit":turn}));
            let timestamp = format!(
                "timestamp={} turn={turn} pid={} run=run-{turn}",
                1700000000 + turn,
                9000 + turn
            );
            let state = format!("quota={turn} pressure={} task=delta-{turn}", 100 - turn);
            let system = format!("protected rules\ncaller system {timestamp}");
            let sources = [
                ("project_memory", timestamp.as_str()),
                ("new_source", state.as_str()),
            ];
            let split = packet.build_split(&system, turn, &sources).unwrap();
            let expected = first.get_or_insert_with(|| split.stable_header.clone());
            assert_eq!(expected.as_bytes(), split.stable_header.as_bytes());
            assert!(split.volatile_tail.contains(&timestamp));
            assert!(split.volatile_tail.contains(&state));
            assert_eq!(
                packet.build(&system, turn, &sources).unwrap(),
                format!("{expected}{}", split.volatile_tail)
            );
        }
    }

    #[test]
    fn token_and_byte_caps_reserve_protected_text_and_skip_oversized_items() {
        let mut packet = Packet::new(Audience::Delegate, None, None, None);
        let header = packet.build("rules", 0, &[]).unwrap();
        let tokens = estimate_tokens("rules", ContentClass::Mixed)
            + estimate_tokens(&header, ContentClass::JsonSchema);
        packet.tokens = tokens + 1;
        let tail = packet
            .build_split("rules", 0, &[("task", "🦀"), ("quota", "ok")])
            .unwrap();
        assert_eq!(tail.volatile_tail, "ok");
        assert_eq!(packet.build("rules", 2, &[("optional", "x")]).unwrap(), header);
        assert_eq!(packet.build("rules", 3, &[]), Err("protected_context_too_large"));
        packet.limit = header.len() + 5;
        assert_eq!(packet.build("rules", 0, &[("task", "a")]).unwrap(), header);
        assert!(packet.build("rules", 1, &[]).is_err());
        packet.tokens = tokens - 1;
        assert!(packet.build("rules", 0, &[]).is_err());
    }
}
