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
    } else if launch(
        &mut job,
        &live.sync,
        path.to_owned(),
        live.fw_dir.clone(),
        store.clone(),
    )
    .is_err()
    {
        job.error = Some("worker_unavailable");
    }
}

pub(super) fn register(
    tx: &rusqlite::Connection,
    dir: &Path,
    policy: &purge::Policy<'_>,
) -> rusqlite::Result<()> {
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
        let path = Path::new(raw);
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
        let id = row["ragProjectId"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| row["id"].as_str())
            .ok_or(rusqlite::Error::InvalidQuery)?;
        let owned_root = previous.get(id);
        let changed = tx.execute(
            "INSERT INTO repos(name,root) VALUES(?,?) ON CONFLICT(name) DO UPDATE
             SET root=excluded.root WHERE repos.root=?",
            params![id, root, owned_root],
        )?;
        if changed > 0 {
            previous.remove(id);
            tx.execute(
                "INSERT OR REPLACE INTO rag_project_roots(name,root) VALUES(?,?)",
                params![id, root],
            )?;
        }
    }
    // A manually retargeted registration no longer matches the recorded root.
    for (name, root) in previous {
        tx.execute(
            "DELETE FROM repos WHERE name=? AND root=?",
            params![name, root],
        )?;
        tx.execute("DELETE FROM rag_project_roots WHERE name=?", [name])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::tests::AutoFixture;
    use super::*;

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
