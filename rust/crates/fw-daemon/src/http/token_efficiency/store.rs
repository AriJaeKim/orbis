use super::*;
use config::{Plan, settings};
use sha2::{Digest, Sha256};
use std::{fs, io, path::PathBuf};

pub(super) struct Store<'a>(pub &'a Path);
const MAX_CONFIG_BYTES: usize = 4 << 20;

fn unavailable(_: io::Error) -> Response {
    error(409, "provider_storage_unavailable")
}
fn conflict() -> Response {
    error(409, "provider_config_changed")
}
fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    storage::verify_parent_no_reparse(path).map_err(unavailable)?;
    if !storage::regular_exists_no_follow(path).map_err(unavailable)? {
        return Ok(None);
    }
    let file = storage::open_local_mirror(path).map_err(unavailable)?;
    storage::read_bounded(file, MAX_CONFIG_BYTES)
        .map(Some)
        .map_err(unavailable)
}

fn name(provider: EfficiencyProvider) -> &'static str {
    match provider {
        Claude => "claude",
        Codex => "codex",
        Gemini => "gemini",
    }
}

// IDs contain only the provider, UTC nanoseconds, a content digest and a fixed suffix.
// A missing-file marker binds rollback to the exact newly created file.
fn valid_id(provider: EfficiencyProvider, id: &str) -> bool {
    let mut parts = id.split('-');
    parts.next() == Some(name(provider))
        && parts
            .next()
            .is_some_and(|s| s.len() == 19 && s.bytes().all(|b| b.is_ascii_digit()))
        && parts.next().is_some_and(|s| {
            s.len() == 64
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
        && matches!(parts.next(), Some("config" | "missing"))
        && parts.next().is_none()
}

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

struct Change {
    provider: EfficiencyProvider,
    path: PathBuf,
    original: Option<Vec<u8>>,
    plan: Plan,
}

impl Change {
    fn replace(&self) -> Result<()> {
        storage::ensure_dir_no_reparse(self.path.parent().unwrap()).map_err(unavailable)?;
        if read(&self.path)? != self.original {
            return Err(conflict());
        }
        storage::atomic_private_local(&self.path, &self.plan.bytes).map_err(unavailable)
    }

    fn undo(&self) -> Result<()> {
        if read(&self.path)?.as_deref() != Some(&self.plan.bytes) {
            return Err(conflict());
        }
        match &self.original {
            Some(bytes) => storage::atomic_private_local(&self.path, bytes),
            None => storage::remove_local(&self.path, &self.plan.bytes),
        }
        .map_err(unavailable)
    }
}

impl Store<'_> {
    fn path(&self, provider: EfficiencyProvider) -> PathBuf {
        self.0.join(match provider {
            Claude => ".claude/settings.json",
            Codex => ".codex/config.toml",
            Gemini => ".gemini/settings.json",
        })
    }

    fn directory(&self) -> PathBuf {
        self.0.join(".fleet-watch/backups/token-efficiency")
    }

    fn backups(&self, provider: EfficiencyProvider) -> Result<Vec<String>> {
        if provider == Gemini {
            return Ok(vec![]);
        }
        let dir = self.directory();
        storage::verify_dir_no_reparse(&dir).map_err(unavailable)?;
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(unavailable(e)),
        };
        let mut ids = Vec::new();
        for entry in entries {
            let entry = entry.map_err(unavailable)?;
            let Ok(id) = entry.file_name().into_string() else {
                continue;
            };
            if valid_id(provider, &id)
                && storage::regular_exists_no_follow(&entry.path()).unwrap_or(false)
            {
                ids.push(id);
            }
        }
        ids.sort_unstable_by(|a, b| b.cmp(a));
        Ok(ids)
    }

    pub fn inspect(&self, provider: EfficiencyProvider) -> EfficiencyInspection {
        let recommended = settings(provider, None);
        let mut report = EfficiencyInspection {
            provider,
            recommended,
            current: Fields::new(),
            drift: EfficiencyDrift::Drifted,
            backups: vec![],
            error: None,
        };
        match self.backups(provider) {
            Ok(ids) => report.backups = ids,
            Err(_) => report.error = Some("backups_unavailable".into()),
        }
        let path = self.path(provider);
        let inspection = self.original(provider, &path).and_then(|bytes| {
            if bytes.is_none() {
                return Ok(None);
            }
            Plan::build(provider, bytes.as_deref(), &report.recommended).map(Some)
        });
        match inspection {
            Ok(Some(plan)) => {
                report.current = plan.current;
                if plan.diff.is_empty() {
                    report.drift = EfficiencyDrift::Aligned;
                }
            }
            Ok(None) => report.drift = EfficiencyDrift::MissingFile,
            Err(_) => report.error = Some("config_unavailable".into()),
        }
        report
    }

    fn original(&self, provider: EfficiencyProvider, path: &Path) -> Result<Option<Vec<u8>>> {
        if provider != Gemini {
            return read(path);
        }
        // No Gemini knobs are managed. Check existence without opening settings.
        storage::verify_parent_no_reparse(path).map_err(unavailable)?;
        Ok(storage::regular_exists_no_follow(path)
            .map_err(unavailable)?
            .then(Vec::new))
    }

    fn backup(&self, change: &Change) -> Result<String> {
        let dir = self.directory();
        storage::ensure_dir_no_reparse(&dir).map_err(unavailable)?;
        let stamp = chrono::Utc::now().format("%s%f");
        let (suffix, bytes) = match &change.original {
            Some(bytes) => ("config", bytes),
            None => ("missing", &change.plan.bytes),
        };
        let id = format!(
            "{}-{stamp}-{}-{suffix}",
            name(change.provider),
            digest(bytes)
        );
        let path = dir.join(&id);
        if storage::regular_exists_no_follow(&path).map_err(unavailable)? {
            return Err(conflict());
        }
        storage::atomic_private_local(&path, change.original.as_deref().unwrap_or_default())
            .map_err(unavailable)?;
        Ok(id)
    }

    pub fn apply(&self, req: EfficiencyApply) -> Result<EfficiencyReport> {
        let mut plans = vec![];
        for &provider in &req.providers {
            let path = self.path(provider);
            let original = self.original(provider, &path)?;
            let plan = Plan::build(
                provider,
                original.as_deref(),
                &settings(provider, Some(&req)),
            )?;
            if plan.bytes.len() > MAX_CONFIG_BYTES {
                return Err(error(409, "config_too_large"));
            }
            plans.push(Change {
                provider,
                path,
                original,
                plan,
            });
        }
        let mut applied: Vec<&Change> = vec![];
        let mut changes = vec![];
        for change in &mut plans {
            let mut result = EfficiencyChange {
                provider: change.provider,
                diff: std::mem::take(&mut change.plan.diff),
                backup_id: None,
            };
            if !req.dry_run && !result.diff.is_empty() {
                let write = self
                    .backup(change)
                    .and_then(|id| change.replace().map(|()| id));
                match write {
                    Ok(id) => {
                        result.backup_id = Some(id);
                        applied.push(change);
                    }
                    Err(failure) => {
                        let mut incomplete = false;
                        for prior in applied.into_iter().rev() {
                            incomplete |= prior.undo().is_err();
                        }
                        if incomplete {
                            return Err(error(500, "partial_apply_check_backups"));
                        }
                        return Err(failure);
                    }
                }
            }
            changes.push(result);
        }
        Ok(EfficiencyReport {
            dry_run: req.dry_run,
            changes,
        })
    }

    pub fn rollback(&self, req: EfficiencyRollback) -> Result<EfficiencyRestored> {
        let provider = req.provider;
        let missing = || error(404, "backup_not_found");
        let id = match req.backup_id {
            Some(id) if valid_id(provider, &id) => id,
            Some(_) => return Err(error(400, "invalid_backup_id")),
            None => self
                .backups(provider)?
                .into_iter()
                .next()
                .ok_or_else(missing)?,
        };
        if provider == Gemini {
            return Err(missing());
        }
        let bytes = read(&self.directory().join(&id))?.ok_or_else(missing)?;
        let path = self.path(provider);
        let current = read(&path)?;
        let hash = id.split('-').nth(2).unwrap();
        if id.ends_with("-missing") {
            let current = current.ok_or_else(conflict)?;
            if !bytes.is_empty() || digest(&current) != hash {
                return Err(conflict());
            }
            storage::remove_local(&path, &current).map_err(unavailable)?;
        } else {
            if digest(&bytes) != hash {
                return Err(error(409, "backup_changed"));
            }
            Plan::build(provider, Some(&bytes), &settings(provider, None))?;
            storage::ensure_dir_no_reparse(path.parent().unwrap()).map_err(unavailable)?;
            if read(&path)? != current {
                return Err(conflict());
            }
            storage::atomic_private_local(&path, &bytes).map_err(unavailable)?;
        }
        Ok(EfficiencyRestored {
            provider,
            backup_id: id,
        })
    }
}
