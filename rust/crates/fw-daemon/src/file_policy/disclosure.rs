//! Reconstruct registered paths in memory only. Never put roots in traces.
use super::*;
use crate::{dynamic_rag::RagPolicyConfig, personal_rag, rag_sqlite};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

pub(crate) const MAX_REPOS: usize = 64;

pub(crate) fn index_visible(
    path: &Path,
    policy: &FilePolicy,
    excluded: &[Vec<String>],
) -> io::Result<bool> {
    Ok(!personal_rag::try_blocked(path, excluded)?
        && !path.components().any(|c| {
            matches!(
                c.as_os_str()
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .as_str(),
                "venvs" | ".venvs" | "backups"
            )
        })
        && try_visible_path(path, policy)?)
}

/// Only identifiers from the fixed candidate lists enter SQL.
pub(crate) fn registered_roots(
    conn: &rusqlite::Connection,
    table: &str,
) -> rusqlite::Result<BTreeMap<String, PathBuf>> {
    let cols = rag_sqlite::load_table_columns(conn, table);
    let name = rag_sqlite::first_col(&cols, &["name", "repo", "source"])
        .ok_or(rusqlite::Error::InvalidQuery)?;
    let path =
        rag_sqlite::first_col(&cols, &["path", "root"]).ok_or(rusqlite::Error::InvalidQuery)?;
    let mut stmt = conn.prepare(&format!("SELECT {name},{path} FROM {table} LIMIT ?"))?;
    let rows = stmt.query_map([(MAX_REPOS + 1) as i64], |row| {
        let root = row.get_ref(1)?.as_str().ok().map(str::to_owned);
        Ok((row.get::<_, String>(0)?, root))
    })?;
    let mut roots = BTreeMap::new();
    for (index, row) in rows.enumerate() {
        if index >= MAX_REPOS {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let (name, root) = row?;
        let Some(root) = root.filter(|s| personal_rag::valid_path(s)) else {
            if table == "repos" {
                continue;
            }
            return Err(rusqlite::Error::InvalidQuery);
        };
        if roots.insert(name, root.into()).is_some() {
            return Err(rusqlite::Error::InvalidQuery);
        }
    }
    Ok(roots)
}

pub(crate) struct Disclosure {
    withdrawn: personal_rag::Withdrawals,
    policy: FilePolicy,
    excluded: Vec<Vec<String>>,
    roots: BTreeMap<String, PathBuf>,
    doc_roots: BTreeMap<String, PathBuf>,
}

impl Disclosure {
    pub(crate) fn current(dir: Option<&Path>, db: Option<&Path>) -> Option<Self> {
        let policy = dir
            .map(|dir| crate::dynamic_rag::RagPolicyStore::new(dir).load())
            .transpose()
            .ok()?
            .unwrap_or_default();
        Self::load(dir, db, &policy)
    }

    pub(crate) fn load(
        dir: Option<&Path>,
        db: Option<&Path>,
        config: &RagPolicyConfig,
    ) -> Option<Self> {
        let mut roots = BTreeMap::new();
        let mut doc_roots = BTreeMap::new();
        if let Some(db) = db {
            let deadline =
                Instant::now() + Duration::from_millis(rag_sqlite::SQLITE_QUERY_DEADLINE_MS);
            let conn = rag_sqlite::open_readonly_sqlite(db, deadline)?;
            if conn.table_exists(None, "repos").ok()? {
                roots = registered_roots(&conn, "repos").ok()?;
            }
            let docs = db.with_file_name("docs.sqlite3");
            if storage::regular_exists_no_follow(&docs).ok()? {
                let docs = rag_sqlite::open_readonly_sqlite(&docs, deadline)?;
                if docs.table_exists(None, "roots").ok()? {
                    doc_roots = registered_roots(&docs, "roots").ok()?;
                }
            }
        }
        Some(Self {
            roots,
            doc_roots,
            withdrawn: personal_rag::Withdrawals::new(config).ok()?,
            excluded: personal_rag::exclusion_keys(&config.excluded_paths).ok()?,
            policy: load(dir).ok()?,
        })
    }

    pub(crate) fn restricted(&self) -> bool {
        active(&self.policy) || !self.excluded.is_empty() || self.withdrawn.active()
    }

    pub(crate) fn allows(&self, source: &str, file: &str) -> bool {
        let path = Path::new(file);
        let repo = self.roots.get(source);
        let docs = self.doc_roots.get(source);
        // Hits cannot disambiguate a label shared by different roots.
        if let (Some(a), Some(b)) = (repo, docs)
            && a != b
        {
            return false;
        }
        let registered = repo.or(docs).map(PathBuf::as_path);
        let resolved;
        let target = if let Some(root) = registered {
            if !root.is_absolute()
                || path.is_absolute()
                || !path.components().all(|c| matches!(c, Component::Normal(_)))
            {
                return false;
            }
            resolved = root.join(path);
            &resolved
        } else if path.is_absolute() {
            path
        } else {
            // Legacy identifiers carry no proof of membership under a restriction.
            return self.roots.is_empty()
                && self.doc_roots.is_empty()
                && !self.restricted()
                && index_visible(path, &self.policy, &[]).unwrap_or(false);
        };
        if self.withdrawn.contains(target, registered).unwrap_or(true) {
            return false;
        }
        let visible = if docs.is_some() && repo.is_none() {
            // The registered prefix may be private (e.g. .fleet-watch/docs).
            // Apply the component and secret-file deny list within it.
            !personal_rag::blocked(path, &[])
                && !personal_rag::explicitly_excluded(target, &self.excluded)
                && visible_path(target, &self.policy)
        } else {
            index_visible(target, &self.policy, &self.excluded).unwrap_or(false)
        };
        visible && storage::regular_exists_no_follow(target).unwrap_or(false)
    }
}
