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
        tx.execute("INSERT INTO repos(name,root) VALUES(?,?) ON CONFLICT(name) DO UPDATE SET root=excluded.root WHERE root<>excluded.root",params![id,root])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::tests::AutoFixture;
    use super::*;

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
