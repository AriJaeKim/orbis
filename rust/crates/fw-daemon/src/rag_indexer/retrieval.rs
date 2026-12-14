use super::tests::AutoFixture;
use super::*;
use crate::{
    dynamic_rag::{
        CompositeLocalRagRetriever, DynamicRagStage, ProjectScope, RagRouteInput, RagStageResult,
    },
    live_routes::LocalRagBackend,
};

// Exact-name and full-text probes both contribute a citation for this fixture.
const MATCHES: usize = 2;
const PROMPT: &str = "Refactor verify_session_guard callers in src/guard.rs";

fn query(fx: &AutoFixture, project: Option<&str>) -> RagStageResult {
    let backend = Arc::new(LocalRagBackend::new(&fx.path));
    let retriever = CompositeLocalRagRetriever::new().with_rag_backend(backend);
    let stage = DynamicRagStage::with_policy_store(fx.store.clone(), Some(Arc::new(retriever)));
    stage.execute(
        &RagRouteInput {
            project,
            ..RagRouteInput::for_prompt(PROMPT)
        },
        PROMPT,
    )
}

fn indexed() -> AutoFixture {
    let fx = AutoFixture::new("receipt");
    fs::create_dir(fx.root.join("src")).unwrap();
    fs::write(
        fx.root.join("src/guard.rs"),
        "pub fn verify_session_guard() {}",
    )
    .unwrap();
    assert_eq!(
        sync(&fx.path, &fx.store, &fx.state).unwrap().files_updated,
        1
    );
    fx
}

fn assert_hidden(fx: &AutoFixture) {
    let result = query(fx, Some("demo"));
    assert_eq!(result.prompt, PROMPT);
    assert!(result.trace.rag_sources.is_empty());
    let receipt = result.trace.retrieval_receipt;
    assert!(receipt.indexed_present);
    assert_eq!(receipt.visibility_filtered_count, MATCHES);
    assert_eq!(receipt.injected_count, 0);
    assert_eq!(fx.files(), 1);
}

#[test]
fn post_index_revocation_and_redacted_receipt() {
    let fx = indexed();
    let visible = query(&fx, Some("demo"));
    assert_eq!(
        visible.prompt[PROMPT.len()..]
            .matches("src/guard.rs")
            .count(),
        MATCHES,
        "{:?}",
        visible.trace
    );
    assert_eq!(
        serde_json::to_value(visible.trace.retrieval_receipt).unwrap(),
        json!({
            "indexed_present":true, "embedding_fresh":null, "visibility_filtered_count":0,
            "injected_count":MATCHES, "stale_excluded_count":0, "project_scope":"project"
        })
    );
    fs::write(
        fx.store.state_dir().join("file-policy.json"),
        json!({
            "allowed_roots":[], "blocked_paths":["guard.rs"], "blocked_globs":[]
        })
        .to_string(),
    )
    .unwrap();
    assert_hidden(&fx);
    assert_eq!(query(&fx, None).prompt, PROMPT);
    assert_eq!(
        sync(&fx.path, &fx.store, &fx.state).unwrap().files_pruned,
        1
    );
}

#[test]
fn rag_exclusion_revokes_before_resync() {
    let fx = indexed();
    fs::write(
        fx.store.policy_path(),
        json!({
            "schema_version":1,"excluded_paths":[fx.root.join("src")]
        })
        .to_string(),
    )
    .unwrap();
    assert_hidden(&fx);
}

#[test]
fn renamed_root_and_reparse_swap_hide_existing_rows() {
    let fx = indexed();
    let moved = Fixture(fx.root.with_extension("moved"));
    fs::rename(&fx.root, &moved.0).unwrap();
    assert_hidden(&fx);
    fs::rename(&moved.0, &fx.root).unwrap();
    let src = fx.root.join("src");
    let moved = fx.root.join("original");
    fs::rename(&src, &moved).unwrap();
    storage::tests::create_dir_redirect(&src, &moved).unwrap();
    assert_hidden(&fx);
    let progress = sync(&fx.path, &fx.store, &fx.state).unwrap();
    assert_eq!((progress.files_pruned, progress.files_scanned), (1, 1));
    storage::tests::remove_dir_redirect(&src);
}

#[test]
fn same_symbol_is_scoped_before_ranking() {
    let fx = indexed();
    let other = Fixture::new();
    fs::write(other.0.join("other.rs"), "pub fn verify_session_guard() {}").unwrap();
    rusqlite::Connection::open(&fx.path)
        .unwrap()
        .execute(
            "INSERT INTO repos VALUES('other',?)",
            [other.0.to_str().unwrap()],
        )
        .unwrap();
    sync(&fx.path, &fx.store, &fx.state).unwrap();
    for (id, expected, denied) in [
        ("demo", "guard.rs", "other.rs"),
        ("other", "other.rs", "guard.rs"),
    ] {
        let result = query(&fx, Some(id));
        assert_eq!(
            result.trace.retrieval_receipt.project_scope,
            ProjectScope::Project
        );
        assert!(
            result.prompt[PROMPT.len()..].contains(expected),
            "{:?}",
            result.trace
        );
        assert!(!result.prompt[PROMPT.len()..].contains(denied));
    }
    let miss = query(&fx, Some("absent"));
    assert_eq!(miss.prompt, PROMPT);
    assert!(!miss.trace.retrieval_receipt.indexed_present);
}
