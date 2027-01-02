//! Line-independent symbol `embed_digest`, `mtime`/`size` stat-gating, and
//! in-process Git status for incremental sweeps.

use super::super::{MAX_ENTRIES, Symbol};
use fw_core::git_read::Repository;
use rusqlite::{OptionalExtension, Transaction, params};
use std::{collections::HashSet, path::Path};

/// Safety window (2 s in nanoseconds) to guard against coarse filesystem timestamp
/// ticks (e.g. 15.6 ms NTFS ticks) where a same-size rewrite lands on the same `mtime`.
pub(super) const RACY_MTIME_WINDOW_NS: i64 = 2_000_000_000;

/// Cached file metadata loaded from `files` before an incremental sweep.
#[derive(Debug, Clone)]
pub(super) struct CachedFileMeta {
    pub sha: String,
    pub mtime_ns: i64,
    pub size: i64,
}

/// True when `mtime_ns` and `size` match the previously indexed snapshot and the file is
/// strictly older than [`RACY_MTIME_WINDOW_NS`], so reading and BLAKE3-hashing can be skipped.
#[must_use]
pub(super) fn stat_unchanged(
    old: &CachedFileMeta,
    modified_ns: i64,
    size: i64,
    now_ns: i64,
) -> bool {
    !old.sha.is_empty()
        && old.mtime_ns > 0
        && old.mtime_ns == modified_ns
        && old.size == size
        && now_ns.saturating_sub(modified_ns) >= RACY_MTIME_WINDOW_NS
}

/// Compute a line-independent, file-SHA-independent content digest for a single symbol.
///
/// Adding or removing comment lines elsewhere in the file shifts `start_line`/`end_line`
/// without altering `file`, `kind`, `name`, `signature`, `occurrence`, or the symbol's
/// own body lines — so unchanged symbols keep the exact same `embed_digest` (0% re-embed).
#[must_use]
pub(super) fn symbol_embed_digest(
    file: &str,
    sym: &Symbol,
    occurrence: usize,
    text_lines: &[&str],
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"orbis-sym-digest-v2\0");
    for field in [file, sym.kind, sym.name.as_str(), sym.signature.as_str()] {
        hasher.update(&(field.len() as u64).to_le_bytes());
        hasher.update(field.as_bytes());
    }
    hasher.update(&(occurrence as u64).to_le_bytes());
    if sym.start >= 1 && sym.start <= sym.end && sym.end <= text_lines.len() {
        let body = &text_lines[sym.start - 1..sym.end];
        hasher.update(&(body.len() as u64).to_le_bytes());
        for line in body {
            hasher.update(&(line.len() as u64).to_le_bytes());
            hasher.update(line.as_bytes());
        }
    } else {
        hasher.update(&0u64.to_le_bytes());
    }
    hasher.finalize().to_hex().to_string()
}

/// Result of a `git --no-optional-locks diff --name-status` incremental delta probe.
#[derive(Debug, Clone)]
pub(super) struct GitDelta {
    pub changed_or_added: Vec<String>,
    pub deleted: Vec<String>,
}

fn is_hex_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
fn run_git(root: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let mut cmd = fw_core::child_env::command("git", fw_core::child_env::Child::Tool);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(crate::web_host_routes::CREATE_NO_WINDOW);
    }
    cmd.arg("--no-optional-locks")
        .arg("-C")
        .arg(root)
        .args(args);
    let output = cmd.output().ok()?;
    output.status.success().then_some(output.stdout)
}

/// Return the 40-char `HEAD` SHA only when `root` is itself a Git repository top-level.
pub(super) fn git_head_if_toplevel(root: &Path) -> Option<String> {
    Repository::open(root)?.head().filter(|head| is_hex_sha(head))
}

pub(super) fn tracked_clean(root: &Path, head: &str) -> bool {
    Repository::open(root).and_then(|repo| repo.status(head, false, 0)).is_some()
}

/// Include both staged and unstaged edits, branch changes and untracked files.
pub(super) fn git_diff_since(
    root: &Path,
    prev_head: &str,
    current_head: &str,
    previously_indexed: &HashSet<String>,
) -> Option<GitDelta> {
    if !is_hex_sha(prev_head) || !is_hex_sha(current_head) {
        return None;
    }
    let repo = Repository::open(root)?;
    let fw_core::git_read::Status { mut changed, deleted, live: known_live } =
        repo.status(prev_head, true, MAX_ENTRIES)?;
    if repo.head()? != current_head {
        return None;
    }

    // Git omits ignored files. Let the sweep check policy and regular-file
    // metadata for missing candidates before deciding whether to prune them.
    for old_path in previously_indexed {
        if !known_live.contains(old_path) && !deleted.contains(old_path) {
            changed.insert(old_path.clone());
            if changed.len() + deleted.len() > MAX_ENTRIES {
                return None;
            }
        }
    }

    Some(GitDelta {
        changed_or_added: changed.into_iter().collect(),
        deleted: deleted.into_iter().collect(),
    })
}

pub(super) fn ensure_git_state_table(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS rag_repo_git_state(
            repo TEXT PRIMARY KEY,
            head_sha TEXT NOT NULL,
            policy_digest TEXT NOT NULL
        )",
    )
}

pub(super) fn load_git_state(
    tx: &Transaction<'_>,
    repo: &str,
) -> rusqlite::Result<Option<(String, String)>> {
    // Stay strictly read-only during DEFERRED discovery so unchanged sweeps never
    // upgrade to a SQLite write lock.
    if !tx.table_exists(None, "rag_repo_git_state")? {
        return Ok(None);
    }
    tx.prepare("SELECT head_sha, policy_digest FROM rag_repo_git_state WHERE repo COLLATE BINARY=?")?
        .query_row([repo], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()
}

pub(super) fn save_git_state(
    tx: &Transaction<'_>,
    repo: &str,
    head_sha: &str,
    policy_digest: &str,
) -> rusqlite::Result<()> {
    ensure_git_state_table(tx)?;
    tx.execute(
        "INSERT OR REPLACE INTO rag_repo_git_state(repo, head_sha, policy_digest) VALUES(?1, ?2, ?3)",
        params![repo, head_sha, policy_digest],
    )?;
    Ok(())
}

pub(super) fn clear_git_state(tx: &Transaction<'_>, repo: &str) -> rusqlite::Result<()> {
    if !tx.table_exists(None, "rag_repo_git_state")? {
        return Ok(());
    }
    tx.execute(
        "DELETE FROM rag_repo_git_state WHERE repo COLLATE BINARY=?",
        [repo],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rag_binary_compact::BinaryCompactStore;
    use crate::rag_indexer::tests::AutoFixture;
    use std::fs;

    fn read_digests(db_path: &Path) -> Vec<(String, i64, String)> {
        let db = rusqlite::Connection::open(db_path).unwrap();
        let mut stmt = db
            .prepare("SELECT name, start_line, embed_digest FROM symbols ORDER BY name, start_line")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    #[test]
    fn adding_ten_top_comment_lines_reembeds_zero_percent_of_unchanged_symbols() {
        let fx = AutoFixture::new("line-indep-digest");
        let src = fx.root.join("module.rs");
        let original = "\
pub fn alpha_handler(x: usize) -> usize {
    x + 1
}

pub struct BetaState {
    pub count: u64,
}

pub fn gamma_dispatch(flag: bool) -> bool {
    !flag
}
";
        fs::write(&src, original).unwrap();
        let first = fx.sync().unwrap();
        assert_eq!((first.files_updated, first.symbols_indexed), (1, 3));
        let before = read_digests(&fx.path);
        assert_eq!(before.len(), 3);

        // Sync binary compact store once on the initial snapshot.
        let bstore = BinaryCompactStore::for_state_dir(fx.store.state_dir());
        let b_first = bstore.sync_delta_from_symbols_db(&fx.path, 1_000).unwrap();
        assert_eq!((b_first.total, b_first.upserted, b_first.skipped), (3, 3, 0));

        // Prepend 10 comment lines at the top of the file; every symbol shifts by +10 lines.
        let header: String = (1..=10)
            .map(|i| format!("// Top comment line {i} documenting module invariants\n"))
            .collect();
        fs::write(&src, format!("{header}{original}")).unwrap();

        let second = fx.sync().unwrap();
        assert_eq!(second.files_updated, 1);
        let after = read_digests(&fx.path);
        assert_eq!(after.len(), 3);
        let changed = before
            .iter()
            .zip(after.iter())
            .filter(|((n1, l1, d1), (n2, l2, d2))| {
                assert_eq!(n1, n2);
                assert_eq!(*l2, *l1 + 10, "line numbers must shift by +10");
                d1 != d2
            })
            .count();
        assert_eq!(
            changed, 0,
            "adding 10 top comment lines must re-embed 0% of unchanged symbols: before={before:?} after={after:?}"
        );

        // Delta-only BinaryCompactStore sync must skip 100% of shifted-but-unchanged symbols.
        let b_second = bstore.sync_delta_from_symbols_db(&fx.path, 2_000).unwrap();
        assert_eq!(
            (b_second.total, b_second.upserted, b_second.skipped, b_second.pruned),
            (3, 0, 3, 0)
        );
    }

    #[test]
    fn git_diff_fast_path_handles_branch_switch_edits_and_deletions() {
        let fx = AutoFixture::new("git-branch-fast-diff");
        let git = |args: &[&str]| {
            let out = run_git(&fx.root, args);
            assert!(out.is_some(), "git {args:?} failed");
        };
        git(&["init"]);
        git(&["config", "user.email", "dev@example.com"]);
        git(&["config", "user.name", "Orbis Test"]);

        fs::write(fx.root.join("unchanged.rs"), "pub fn stable_fn() {}\n").unwrap();
        fs::write(fx.root.join("switch_me.rs"), "pub fn on_main() {}\n").unwrap();
        fs::write(fx.root.join("removed_on_branch.rs"), "pub fn old_only() {}\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-m", "initial"]);

        let initial = fx.sync().unwrap();
        assert_eq!((initial.files_updated, initial.symbols_indexed), (3, 3));

        // Create a feature branch that edits one file, deletes one, and adds one.
        git(&["checkout", "-b", "feature-fast-diff"]);
        fs::write(fx.root.join("switch_me.rs"), "pub fn on_feature() {}\n").unwrap();
        fs::remove_file(fx.root.join("removed_on_branch.rs")).unwrap();
        fs::write(fx.root.join("added_on_branch.rs"), "pub fn brand_new() {}\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-m", "branch edits"]);

        let switched = fx.sync().unwrap();
        assert_eq!(switched.files_updated, 2, "only modified + added files re-indexed");
        assert_eq!(switched.files_pruned, 1, "deleted file pruned");
        assert_eq!(switched.files_skipped_unchanged, 1, "unchanged file skipped via git diff");

        let names: Vec<String> = read_digests(&fx.path)
            .into_iter()
            .map(|(n, _, _)| n)
            .collect();
        assert_eq!(names, vec!["brand_new", "on_feature", "stable_fn"]);
    }

    fn tracked_fixture(label: &str) -> AutoFixture {
        let fx = AutoFixture::new(label);
        run_git(&fx.root, &["init"]).unwrap();
        fs::write(fx.root.join("tracked.rs"), "pub fn original() {}\n").unwrap();
        fs::write(fx.root.join(".gitignore"), "ignored.rs\n").unwrap();
        run_git(&fx.root, &["add", "tracked.rs", ".gitignore"]).unwrap();
        run_git(
            &fx.root,
            &[
                "-c", "user.name=Orbis Test", "-c", "user.email=dev@example.com",
                "commit", "-m", "initial",
            ],
        )
        .unwrap();
        fx
    }

    #[test]
    fn changed_file_that_leaves_the_index_budget_withdraws_old_hits() {
        let fx = tracked_fixture("git-withdraw");
        let path = fx.root.join("tracked.rs");
        for replacement in [
            vec![b'x'; crate::rag_indexer::MAX_FILE + 1],
            b"binary\0data".to_vec(),
            vec![0xff],
        ] {
            fx.sync().unwrap();
            assert_eq!(read_digests(&fx.path)[0].0, "original");
            fs::write(&path, replacement).unwrap();
            let result = fx.sync().unwrap();
            assert_eq!(
                (result.files_pruned, result.files_skipped_unchanged),
                (1, 0)
            );
            assert!(read_digests(&fx.path).is_empty());
            let db = fx.symbols_db();
            let count: i64 = db
                .query_row(
                    "SELECT count(*) FROM symbols_fts WHERE symbols_fts MATCH 'original'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(count, 0);
            run_git(&fx.root, &["checkout", "--", "tracked.rs"]).unwrap();
        }
    }

    #[test]
    fn restored_tracked_file_replaces_dirty_symbols() {
        let fx = tracked_fixture("git-restore");
        fx.sync().unwrap();
        let initial = read_digests(&fx.path);
        fs::write(fx.root.join("tracked.rs"), "pub fn dirty_edit() {}\n").unwrap();
        assert_eq!(fx.sync().unwrap().files_updated, 1);
        assert_eq!(read_digests(&fx.path)[0].0, "dirty_edit");
        run_git(&fx.root, &["checkout", "--", "tracked.rs"]).unwrap();
        assert_eq!(fx.sync().unwrap().files_updated, 1);
        assert_eq!(read_digests(&fx.path), initial);
    }

    #[test]
    fn policy_allowed_ignored_file_survives_fast_sweep_until_deleted() {
        let fx = tracked_fixture("git-ignored");
        let ignored = fx.root.join("ignored.rs");
        fs::write(&ignored, "pub fn ignored() {}\n").unwrap();
        assert_eq!(fx.sync().unwrap().files_updated, 2);
        let initial = read_digests(&fx.path);
        assert_eq!(initial[0].0, "ignored");
        assert_eq!(fx.sync().unwrap().files_pruned, 0);
        assert_eq!(read_digests(&fx.path), initial);
        fs::write(&ignored, "pub fn edited_ignored() {}\n").unwrap();
        assert_eq!(fx.sync().unwrap().files_updated, 1);
        fs::remove_file(ignored).unwrap();
        assert_eq!(fx.sync().unwrap().files_pruned, 1);
    }

    #[test]
    fn stat_unchanged_gates_outside_racy_window_and_rejects_racy_edits() {
        let old = CachedFileMeta {
            sha: "blake3:abc".into(),
            mtime_ns: 10_000_000_000,
            size: 128,
        };
        assert!(stat_unchanged(&old, 10_000_000_000, 128, 15_000_000_000));
        assert!(!stat_unchanged(&old, 10_000_000_000, 128, 10_500_000_000));
        assert!(!stat_unchanged(&old, 10_000_000_001, 128, 15_000_000_000));
        assert!(!stat_unchanged(&old, 10_000_000_000, 129, 15_000_000_000));
    }

    #[test]
    fn sweep_policy_digest_includes_document_version_and_forces_git_fast_path_rediscovery() {
        let fx = AutoFixture::new("git-doc-version-digest");
        let policy = crate::rag_indexer::purge::Policy::load(&fx.store).unwrap();
        let v1_digest = super::super::sweep_policy_digest(&policy, 1);
        let v2_digest = super::super::sweep_policy_digest(&policy, 2);
        let current_digest =
            super::super::sweep_policy_digest(&policy, crate::rag_indexer::documents::VERSION);
        assert_ne!(v1_digest, v2_digest);
        assert_eq!(current_digest, v2_digest);

        let git = |args: &[&str]| {
            assert!(run_git(&fx.root, args).is_some(), "git {args:?} failed");
        };
        git(&["init"]);
        git(&["config", "user.email", "dev@example.com"]);
        git(&["config", "user.name", "Orbis Test"]);
        fs::write(fx.root.join("guide.md"), "# Guide\nquasaranchor body\n").unwrap();
        git(&["add", "guide.md"]);
        git(&["commit", "-m", "initial doc"]);

        assert_eq!(fx.sync().unwrap().files_updated, 1);

        // Simulate an index last swept under documents::VERSION = 1 with pre-v2 body chunks.
        let db = fx.symbols_db();
        db.execute("UPDATE fw_doc_files SET version = 1", []).unwrap();
        db.execute("UPDATE fw_doc_fts SET body = 'quasaranchor body'", [])
            .unwrap();
        db.execute(
            "UPDATE rag_repo_git_state SET policy_digest = ?1 WHERE repo = 'demo'",
            [&v1_digest],
        )
        .unwrap();
        drop(db);

        // Unchanged Git HEAD + old v1 policy digest must bypass Git fast path and re-index to v2.
        let second = fx.sync().unwrap();
        assert_eq!(second.files_updated, 1);

        let db = fx.symbols_db();
        let (doc_ver, fts_body, saved_digest): (i64, String, String) = db
            .query_row(
                "SELECT d.version, f.body, g.policy_digest
                 FROM fw_doc_files d, fw_doc_fts f, rag_repo_git_state g
                 WHERE d.repo = 'demo' AND g.repo = 'demo' LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(doc_ver, crate::rag_indexer::documents::VERSION);
        assert!(
            fts_body.starts_with("[demo | guide.md |"),
            "expected v2 context header in FTS body, got {fts_body:?}"
        );
        assert_eq!(saved_digest, current_digest);
    }

    #[test]
    fn sweep_and_rebuild_project_identical_symbols_fts_columns() {
        let fx = AutoFixture::new("fts-column-parity");
        fs::write(
            fx.root.join("sample.rs"),
            "pub fn CompositeTokenParser(input: &str) -> bool { !input.is_empty() }\n",
        )
        .unwrap();
        fx.sync().unwrap();
        let db = fx.symbols_db();
        db.execute(
            "UPDATE symbols SET alias_words='token_alias', decorators='#[inline]', doc_summary='parses tokens'",
            [],
        )
        .unwrap();
        // Re-project via sweep's SQL vs rebuild's SQL and confirm byte-for-byte parity.
        let sql = format!(
            "INSERT OR REPLACE INTO symbols_fts(rowid,name,signature,doc_summary,path) \
             SELECT {} FROM symbols",
            crate::dynamic_rag::symbols_rank::SYMBOLS_FTS_PROJECTION_SELECT
        );
        db.execute("DELETE FROM symbols_fts", []).unwrap();
        db.execute(&sql, []).unwrap();
        let (name, sig, doc, path): (String, String, String, String) = db
            .query_row(
                "SELECT name, signature, doc_summary, path FROM symbols_fts",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert!(name.contains("CompositeTokenParser"));
        assert!(name.contains("composite token parser"));
        assert!(name.contains("token_alias"));
        assert!(sig.contains("#[inline]"));
        assert_eq!(doc, "parses tokens");
        assert_eq!(path, "sample.rs");
    }
}
