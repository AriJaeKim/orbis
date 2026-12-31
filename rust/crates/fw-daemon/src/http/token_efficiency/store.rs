use super::*;
use config::{Plan, settings};
use sha2::{Digest, Sha256};
use std::{fs, io, path::PathBuf};

pub(super) struct Store<'a> {
    home: &'a Path,
    claude: Option<PathBuf>,
    codex: Option<PathBuf>,
}

const KEEP_BACKUPS: usize = 20;
mod transaction;
use transaction::Change;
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

impl<'a> Store<'a> {
    pub(super) fn new(home: &'a Path, var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Self {
        use fw_hooks::registry::Client;
        Self {
            home,
            claude: Client::Claude.host_file_path(Some(home), &var),
            codex: Client::Codex
                .host_file_path(Some(home), var)
                .map(|path| path.with_file_name("config.toml")),
        }
    }

    fn path(&self, provider: EfficiencyProvider) -> Result<PathBuf> {
        let path = match provider {
            Claude => self.claude.clone(),
            Codex => self.codex.clone(),
            Gemini => Some(self.home.join(".gemini/settings.json")),
        }
        .ok_or_else(|| error(409, "invalid_provider_home"))?;
        storage::verify_local_path(&path, false).map_err(unavailable)?;
        Ok(path)
    }

    // Preserve legacy backup IDs for the default paths only. An override
    // has its own history, including when an explicit ID is requested.
    fn directory(&self, provider: EfficiencyProvider) -> Result<PathBuf> {
        let root = storage::provider_backup_root(self.home);
        let path = self.path(provider)?;
        let default = match provider {
            Claude => ".claude/settings.json",
            Codex => ".codex/config.toml",
            Gemini => return Ok(root),
        };
        Ok(if path == self.home.join(default) {
            root
        } else {
            // Keep room for the complete backup ID under Windows MAX_PATH.
            let destination = digest(path.as_os_str().as_encoded_bytes());
            root.join(&destination[..32])
        })
    }

    fn backups(&self, provider: EfficiencyProvider) -> Result<Vec<String>> {
        if provider == Gemini {
            return Ok(vec![]);
        }
        let dir = self.directory(provider)?;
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
        let inspection = self
            .path(provider)
            .and_then(|path| self.original(provider, &path))
            .and_then(|bytes| {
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

    // Prune only committed transactions. Retention errors must never trigger
    // an unwind after a restore point has already been retired.
    fn prune(&self, provider: EfficiencyProvider) {
        if let (Ok(dir), Ok(ids)) = (self.directory(provider), self.backups(provider)) {
            for id in ids.into_iter().skip(KEEP_BACKUPS) {
                let path = dir.join(id);
                if let Ok(Some(bytes)) = read(&path) {
                    let _ = storage::remove_local(&path, &bytes);
                }
            }
        }
    }

    pub fn apply(&self, req: EfficiencyApply) -> Result<EfficiencyReport> {
        let _lock = (!req.dry_run)
            .then(|| storage::lock_provider_files(self.home))
            .transpose()
            .map_err(unavailable)?;
        let mut changes = vec![];
        let mut writes = vec![];
        for &provider in &req.providers {
            let path = self.path(provider)?;
            let original = self.original(provider, &path)?;
            let plan = Plan::build(
                provider,
                original.as_deref(),
                &settings(provider, Some(&req)),
            )?;
            if plan.bytes.len() > MAX_CONFIG_BYTES {
                return Err(error(409, "config_too_large"));
            }
            if !req.dry_run && !plan.diff.is_empty() {
                writes.push((
                    changes.len(),
                    Change::new(provider, path, original, Some(plan.bytes)),
                ));
            }
            changes.push(EfficiencyChange {
                provider,
                diff: plan.diff,
                backup_id: None,
            });
        }
        for (index, (row, change)) in writes.iter().enumerate() {
            match change.commit(self) {
                Ok(id) => changes[*row].backup_id = Some(id),
                Err(failure) => {
                    let mut incomplete = false;
                    for (row, prior) in writes[..index].iter().rev() {
                        let id = changes[*row].backup_id.as_ref().unwrap();
                        incomplete |= prior.recover(self, id, true).is_err();
                    }
                    return if incomplete {
                        Err(transaction::partial())
                    } else {
                        Err(failure)
                    };
                }
            }
        }
        for (row, _) in writes {
            self.prune(changes[row].provider);
        }
        Ok(EfficiencyReport {
            dry_run: req.dry_run,
            changes,
        })
    }

    pub fn rollback(&self, req: EfficiencyRollback) -> Result<EfficiencyRestored> {
        let provider = req.provider;
        let _lock = storage::lock_provider_files(self.home).map_err(unavailable)?;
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
        let bytes = read(&self.directory(provider)?.join(&id))?.ok_or_else(missing)?;
        let path = self.path(provider)?;
        let current = read(&path)?;
        let hash = id.split('-').nth(2).unwrap();
        let target = if id.ends_with("-missing") {
            if !bytes.is_empty() || current.as_deref().map(digest).as_deref() != Some(hash) {
                return Err(conflict());
            }
            None
        } else {
            if digest(&bytes) != hash {
                return Err(error(409, "backup_changed"));
            }
            Plan::build(provider, Some(&bytes), &settings(provider, None))?;
            Some(bytes)
        };
        // Do not overwrite a file that would itself be refused on restore.
        if let Some(bytes) = &current {
            Plan::build(provider, Some(bytes), &settings(provider, None))?;
        }
        let change = Change::new(provider, path, current, target);
        let pre_rollback_backup_id = change.commit(self)?;
        self.prune(provider);
        Ok(EfficiencyRestored {
            provider,
            backup_id: id,
            pre_rollback_backup_id,
        })
    }
}
