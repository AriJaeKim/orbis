//! Reconstruct registered paths in memory only. Never put roots in traces.
use super::*;
use crate::{personal_rag, rag_sqlite};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

pub(crate) const MAX_REPOS: usize = 64;

pub(crate) fn index_visible(path: &Path, policy: &FilePolicy, excluded: &[Vec<String>]) -> bool {
    !personal_rag::blocked(path, excluded)
        && !path.components().any(|c| {
            matches!(
                c.as_os_str()
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .as_str(),
                "venvs" | ".venvs" | "backups"
            )
        })
        && visible_path(path, policy)
}

pub(crate) struct Disclosure {
    policy: FilePolicy,
    excluded: Vec<Vec<String>>,
    roots: BTreeMap<String, PathBuf>,
}

impl Disclosure {
    pub(crate) fn current(dir: Option<&Path>, db: Option<&Path>) -> Option<Self> {
        let policy = dir
            .map(|dir| crate::dynamic_rag::RagPolicyStore::new(dir).load())
            .transpose()
            .ok()?
            .unwrap_or_default();
        Self::load(dir, db, &policy.excluded_paths)
    }

    pub(crate) fn load(
        dir: Option<&Path>,
        db: Option<&Path>,
        exclusions: &[String],
    ) -> Option<Self> {
        let mut roots = BTreeMap::new();
        if let Some(db) = db {
            let deadline =
                Instant::now() + Duration::from_millis(rag_sqlite::SQLITE_QUERY_DEADLINE_MS);
            let conn = rag_sqlite::open_readonly_sqlite(db, deadline)?;
            if conn.table_exists(None, "repos").ok()? {
                let mut stmt = conn.prepare("SELECT name,root FROM repos LIMIT ?").ok()?;
                let rows = stmt
                    .query_map([(MAX_REPOS + 1) as i64], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            PathBuf::from(row.get::<_, String>(1)?),
                        ))
                    })
                    .ok()?;
                for row in rows {
                    let (name, root) = row.ok()?;
                    if roots.insert(name, root).is_some() || roots.len() > MAX_REPOS {
                        return None;
                    }
                }
            }
        }
        Some(Self {
            roots,
            excluded: personal_rag::exclusion_keys(exclusions).ok()?,
            policy: load(dir).ok()?,
        })
    }

    pub(crate) fn restricted(&self) -> bool {
        active(&self.policy) || !self.excluded.is_empty()
    }

    pub(crate) fn allows(&self, source: &str, file: &str) -> bool {
        let path = Path::new(file);
        let resolved;
        let target = if let Some(root) = self.roots.get(source) {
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
                && !self.restricted()
                && index_visible(path, &self.policy, &[]);
        };
        index_visible(target, &self.policy, &self.excluded)
            && storage::regular_exists_no_follow(target).unwrap_or(false)
    }
}
