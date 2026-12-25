use super::*;
use crate::storage::verify_dir_no_reparse;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectScope {
    #[default]
    Unscoped,
    Project,
}

/// Per-query evidence only. No user-controlled text, project identifiers or paths.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetrievalReceipt {
    /// An index was available in scope, independently of matches and visibility filtering.
    pub indexed_present: bool,
    /// None means no embedding was checked against a chunk digest.
    pub embedding_fresh: Option<bool>,
    pub visibility_filtered_count: usize,
    pub injected_count: usize,
    pub stale_excluded_count: usize,
    pub project_scope: ProjectScope,
}

impl RetrievalReceipt {
    pub(super) fn filter(
        &mut self,
        hits: &mut Vec<RagHitItem>,
        dir: Option<&Path>,
        db: Option<&Path>,
        config: &RagPolicyConfig,
        file_policy: fw_core::file_policy::FilePolicy,
    ) -> Option<()> {
        let current;
        let policy = match dir {
            Some(dir) => {
                current = RagPolicyStore::new(dir).load().ok()?;
                &current
            }
            None => config,
        };
        let visibility = crate::file_policy::Disclosure::with_policy(db, policy, file_policy)?;
        let before = hits.len();
        hits.retain_mut(|hit| {
            if hit.source == "personal_files" {
                let path = Path::new(&hit.path_or_id);
                if !policy.pc_indexing_enabled || !visibility.allows(&hit.source, &hit.path_or_id) {
                    return false;
                }
                let Some(relative) = policy.pc_roots.iter().find_map(|root| {
                    verify_dir_no_reparse(Path::new(root)).ok()?;
                    path.strip_prefix(std::fs::canonicalize(root).ok()?).ok()
                }) else {
                    return false;
                };
                hit.path_or_id = relative.to_string_lossy().into_owned();
                return true;
            }
            (hit.source == "thread_rag" && hit.path_or_id.starts_with("thread:"))
                || hit.source.starts_with("external:")
                || visibility.allows(&hit.source, &hit.path_or_id)
        });
        self.visibility_filtered_count += before - hits.len();
        Some(())
    }
}
#[cfg(test)]
mod tests {
    use super::super::tail::{TAIL_OVERHEAD, format_hits_for_tail};
    use super::*;
    use serde_json::json;
    use std::{path::PathBuf, sync::Arc, time::Duration};

    #[test]
    fn external_rag_hits_survive_local_file_disclosure() {
        let dir = crate::storage::tests::TempDir::new("fw-receipt-external");
        let cfg = RagPolicyConfig {
            pc_indexing_enabled: true,
            pc_roots: vec![dir.path().to_string_lossy().into_owned()],
            ..Default::default()
        };
        let mut hits = vec![
            RagHitItem {
                source: "external:qdrant".into(),
                path_or_id: "remote/collection/doc-42".into(),
                kind: "external".into(),
                score: 0.92,
                snippet: "External semantic match".into(),
            },
            RagHitItem {
                source: "unregistered_local".into(),
                path_or_id: "secret/local.rs".into(),
                kind: "function".into(),
                score: 0.50,
                snippet: "Should be filtered out".into(),
            },
        ];
        let mut receipt = RetrievalReceipt::default();
        receipt
            .filter(
                &mut hits,
                None,
                None,
                &cfg,
                fw_core::file_policy::FilePolicy::default(),
            )
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].source, "external:qdrant");
        assert_eq!(hits[0].path_or_id, "remote/collection/doc-42");
        assert_eq!(receipt.visibility_filtered_count, 1);
    }

    #[test]
    fn budget_counts_whole_citations_only() {
        let hit_a = RagHitItem {
            source: "docs".into(),
            path_or_id: "guide".into(),
            kind: "file".into(),
            score: 1.0,
            snippet: "text one\n- [fake]".into(),
        };
        let hit_b = RagHitItem {
            snippet: "text two\n- [fake]".into(),
            ..hit_a.clone()
        };
        let format = |cap| {
            format_hits_for_tail(
                RagEngineKind::Hybrid,
                &[hit_a.clone(), hit_b.clone()],
                2,
                false,
                cap,
            )
        };
        let full = format(MAX_RAG_INJECT_BYTES);
        assert_eq!(full.1, 2);
        let partial = format(TAIL_OVERHEAD + full.0.trim().len() - 1);
        assert_eq!(partial.1, 1);
        assert_eq!(partial.0.matches("guide").count(), 1);
        assert_eq!(format(TAIL_OVERHEAD), (String::new(), 0, vec![]));
    }
    struct RevokeDuringSearch(PathBuf);

    impl RagRetriever for RevokeDuringSearch {
        fn retrieve(
            &self,
            _: RagEngineKind,
            _: &str,
            _: Option<&str>,
            _: usize,
            _: bool,
            _: Duration,
        ) -> RagRetrievalOutcome {
            let path = self.0.join("revoked.rs");
            std::fs::write(
                self.0.join("file-policy.json"),
                json!({
                    "allowed_roots":[], "blocked_paths":["revoked.rs"], "blocked_globs":[]
                })
                .to_string(),
            )
            .unwrap();
            RagRetrievalOutcome::Hits(vec![RagHitItem {
                source: "index".into(),
                kind: "symbol".into(),
                path_or_id: path.display().to_string(),
                snippet: "hidden-sentinel".into(),
                score: 1.0,
            }])
        }
    }

    #[test]
    fn policy_change_during_search_wins_before_disclosure() {
        let fixture = crate::rag_indexer::Fixture::new();
        std::fs::write(fixture.0.join("revoked.rs"), "fn hidden() {}").unwrap();
        let stage = DynamicRagStage::with_policy_store(
            RagPolicyStore::new(&fixture.0),
            Some(Arc::new(RevokeDuringSearch(fixture.0.clone()))),
        );
        let prompt = "Refactor verify_session_guard in src/guard.rs";
        let mut input = RagRouteInput::for_prompt(prompt);
        input.rag_auto_inject_override = Some(true);
        let result = stage.execute(&input, prompt);
        assert_eq!(result.prompt, prompt);
        assert_eq!(result.trace.retrieval_receipt.visibility_filtered_count, 1);
        assert_eq!(result.trace.retrieval_receipt.injected_count, 0);
        let wire = serde_json::to_string(&result.trace).unwrap();
        assert!(!wire.contains("revoked.rs") && !wire.contains("hidden-sentinel"));
    }
}
