//! Refresh project roots within the same transaction as the symbol sweep.
use super::*;

pub(crate) fn projects_changed(live: Option<&LiveServices>, policy: Option<&RagPolicyStore>) {
    let (Some(live), Some(store)) = (live, policy) else {
        return;
    };
    let Some(path) = live.rag.as_ref().and_then(|r| r.sync_path()) else {
        return;
    };
    let mut job = lock(&live.sync.0);
    if job.running {
        job.projects_pending = true;
    } else if let Err(reason) = launch(
        &mut job,
        &live.sync,
        path.to_owned(),
        live.rag_root().map(Path::to_owned),
        store.clone(),
        Trigger::Projects,
    ) {
        if reason == SKIP_PRESSURE {
            lock(&live.sync.1).skipped_reason = Some(reason);
        } else {
            job.error = Some(reason);
        }
    }
}

pub(super) fn register(
    tx: &rusqlite::Connection,
    dir: &Path,
    policy: &purge::Policy<'_>,
) -> rusqlite::Result<BTreeSet<String>> {
    let mut active = BTreeSet::new();
    let rows = crate::http::projects::read_projects(&dir.join("projects.json"))
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS rag_project_roots(name TEXT PRIMARY KEY, root TEXT NOT NULL)",
    )?;
    let mut previous = tx
        .prepare("SELECT name,root FROM rag_project_roots")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    for row in rows {
        let Some(raw) = row["workspace"]
            .as_str()
            .filter(|s| personal_rag::valid_path(s))
        else {
            continue;
        };
        let id = row["ragProjectId"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| row["id"].as_str())
            .ok_or(rusqlite::Error::InvalidQuery)?;
        let path = Path::new(raw);
        // An offline workspace is still registered. Clearing or changing it is explicit.
        if !path.is_dir() && previous.get(id).is_some_and(|root| Path::new(root) == path) {
            previous.remove(id);
            continue;
        }
        if storage::verify_dir_no_reparse(path).is_err()
            || !path.is_dir()
            || !policy.allows(path, path)?
        {
            continue;
        }
        let Ok(canonical) = path.canonicalize() else {
            continue;
        };
        let Some(root) = canonical.to_str() else {
            continue;
        };
        #[cfg(windows)]
        let root = root.strip_prefix(r"\\?\").unwrap_or(root);
        let resolved = Path::new(root);
        if !personal_rag::valid_path(root) || !policy.allows(resolved, resolved)? {
            continue;
        }
        active.insert(id.to_owned());
        let owned_root = previous.get(id);
        let changed = tx
            .prepare_cached(
                "INSERT INTO repos(name,root) VALUES(?,?) ON CONFLICT(name) DO UPDATE
             SET root=excluded.root WHERE repos.root=?",
            )?
            .execute(params![id, root, owned_root])?;
        if changed > 0 {
            previous.remove(id);
            tx.prepare_cached("INSERT OR REPLACE INTO rag_project_roots(name,root) VALUES(?,?)")?
                .execute(params![id, root])?;
        }
    }
    // A manually retargeted registration no longer matches the recorded root.
    for (name, root) in previous {
        tx.prepare_cached("DELETE FROM repos WHERE name=? AND root=?")?
            .execute(params![name, root])?;
        tx.prepare_cached("DELETE FROM rag_project_roots WHERE name=?")?
            .execute([name])?;
    }
    Ok(active)
}

#[cfg(test)]
mod tests {
    use super::super::tests::AutoFixture;
    use super::*;

    #[test]
    fn offline_project_keeps_inventory_and_digest() {
        let fx = AutoFixture::new("offline-project");
        let fixture = Fixture::new();
        let root = fixture.0.join("workspace");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("lib.rs"), "pub fn durable() {}").unwrap();
        fs::write(
            fx.store.state_dir().join("projects.json"),
            json!([{"id":"alpha","name":"Alpha","workspace":root}]).to_string(),
        )
        .unwrap();
        fx.sync().unwrap();
        let db = rusqlite::Connection::open(&fx.path).unwrap();
        let digest = || {
            db.query_row(
                "SELECT embed_digest FROM symbols WHERE repo='alpha' AND name='durable'",
                [],
                |r| r.get::<_, String>(0),
            )
            .unwrap()
        };
        let before = digest();
        assert!(!before.is_empty());
        fs::rename(&root, root.with_extension("offline")).unwrap();
        fx.sync().unwrap();
        assert_eq!(before, digest());
        assert!(fx.fw_dir.join("index/vectors/collections.json").is_file());
    }

    #[test]
    fn failed_repository_does_not_rollback_sibling() {
        let fx = AutoFixture::new("isolated-repo");
        let db = rusqlite::Connection::open(&fx.path).unwrap();
        db.execute(
            "INSERT INTO repos VALUES('aaa',?)",
            [fx.root.to_str().unwrap()],
        )
        .unwrap();
        db.execute_batch("CREATE UNIQUE INDEX reject_second ON symbols(repo) WHERE repo='aaa'")
            .unwrap();
        fs::write(
            fx.root.join("lib.rs"),
            "pub fn first() {}\npub fn second() {}",
        )
        .unwrap();
        assert!(fx.sync().is_err());
        assert_eq!(
            db.query_row("SELECT count(*) FROM symbols WHERE repo='demo'", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap(),
            2
        );
        assert_eq!(
            db.query_row("SELECT count(*) FROM symbols WHERE repo='aaa'", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap(),
            0
        );
    }

    #[test]
    fn manual_name_collision_survives_workspace_set_and_clear() {
        let fx = AutoFixture::new("manual-collision");
        let db = rusqlite::Connection::open(&fx.path).unwrap();
        let other = fx.root.join("other");
        fs::create_dir(&other).unwrap();
        for workspace in [json!(other), json!("")] {
            fs::write(
                fx.store.state_dir().join("projects.json"),
                json!([{"id":"alpha","name":"Alpha","workspace":workspace,"ragProjectId":"demo"}])
                    .to_string(),
            )
            .unwrap();
            fx.sync().unwrap();
            assert_eq!(
                file_policy::registered_roots(&db, "repos").unwrap()["demo"],
                fx.root
            );
            assert_eq!(
                db.query_row(
                    "SELECT count(*) FROM rag_project_roots WHERE name='demo'",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
                0
            );
        }
    }

    #[test]
    fn relative_root_does_not_abort_sibling_indexing() {
        let fx = AutoFixture::new("relative-root");
        let db = rusqlite::Connection::open(&fx.path).unwrap();
        fs::write(fx.root.join("one.rs"), "pub fn sibling() {}").unwrap();
        db.execute(
            "INSERT INTO repos VALUES('bad','relative'),('blob',x'FF')",
            [],
        )
        .unwrap();
        fx.sync().unwrap();
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM symbols WHERE repo='demo' AND name='sibling'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
    }

    #[test]
    fn file_root_does_not_abort_sibling_indexing() {
        let fx = AutoFixture::new("file-root");
        let db = rusqlite::Connection::open(&fx.path).unwrap();
        let file = fx.root.join("one.rs");
        fs::write(&file, "pub fn sibling() {}").unwrap();
        db.execute(
            "INSERT INTO repos VALUES('bad',?)",
            [file.to_str().unwrap()],
        )
        .unwrap();
        fx.sync().unwrap();
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM symbols WHERE repo='demo' AND name='sibling'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
    }

    #[test]
    fn project_rename_and_clear_preserve_manual_registration() {
        let fx = AutoFixture::new("project-clear");
        let db = rusqlite::Connection::open(&fx.path).unwrap();
        let update = |id: &str, workspace: Value| {
            fs::write(
                fx.store.state_dir().join("projects.json"),
                json!([{"id":"alpha","name":"Alpha","workspace":workspace,"ragProjectId":id}])
                    .to_string(),
            )
            .unwrap();
            fx.sync().unwrap();
            file_policy::registered_roots(&db, "repos").unwrap()
        };
        assert_eq!(update("old", json!(fx.root))["old"], fx.root);
        let renamed = update("new", json!(fx.root));
        assert!(!renamed.contains_key("old"));
        assert_eq!(renamed["new"], fx.root);
        let cleared = update("new", json!(""));
        assert!(!cleared.contains_key("new"));
        assert_eq!(cleared["demo"], fx.root);
    }

    #[test]
    fn project_registration_skips_exclusions_and_missing_repos() {
        let fx = AutoFixture::new("project-sync");
        let db = rusqlite::Connection::open(&fx.path).unwrap();
        db.execute(
            "UPDATE repos SET root=?",
            [fx.root.join("gone").to_str().unwrap()],
        )
        .unwrap();
        let private = fx.root.join("private");
        fs::create_dir(&private).unwrap();
        fs::write(fx.root.join("one.rs"), "pub fn indexed() {}").unwrap();
        fs::write(
            fx.store.policy_path(),
            json!({"schema_version":1,"excluded_paths":[private]}).to_string(),
        )
        .unwrap();
        fs::write(
            fx.store.state_dir().join("projects.json"),
            json!([
                {"id":"alpha","name":"Alpha","workspace":fx.root,"ragProjectId":"custom"},
                {"id":"beta","name":"Beta","workspace":private}
            ])
            .to_string(),
        )
        .unwrap();
        fx.sync().unwrap();
        let roots = file_policy::registered_roots(&db, "repos").unwrap();
        assert_eq!(roots["custom"], fx.root);
        assert!(!roots.contains_key("beta"));
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM symbols WHERE repo='custom' AND name='indexed'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
    }
}
