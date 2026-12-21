use super::{
    PROJECT_FEED_ROLE, StoreError, ThreadKey, ThreadPatch, ThreadRecord, ThreadStore,
    project_assignment,
    validation::{validate_model, validate_thread_provider_name, validate_title},
};
use crate::dispatch_eval::ml_isolation::marker;
use std::{io, path::Path};

impl ThreadStore {
    fn validate_catalog_model(
        &self,
        provider: &str,
        model: &str,
        forbidden: impl FnOnce(&str) -> bool,
    ) -> Result<(), StoreError> {
        if forbidden(model)
            || !self.registry.list().is_ok_and(|rows| {
                rows.iter().any(|row| {
                    row.provider_id == crate::model_registry::catalog_provider(provider)
                        && row.model_id == model
                })
            })
        {
            return Err(StoreError::InvalidInput("unavailable model".into()));
        }
        Ok(())
    }

    // PATCH holds the thread lock through the preferences write.
    fn has_ml_context(&self, thread: &ThreadRecord, path: &Path) -> Result<bool, StoreError> {
        let id = &thread.id;
        let key =
            ThreadKey::parse(id).map_err(|_| StoreError::InvalidInput("invalid thread".into()))?;
        let (profile, bookmark) = self.load_bookmark_with_profile_locked(&key)?;
        Ok(profile.bindings.ml_claude_excluded == Some(true)
            || bookmark.is_some_and(|v| marker(&v.prompt_context()))
            || marker(&thread.title)
            || thread.project_id.as_deref().is_some_and(marker)
            || self
                .load_thread_state(id, path)?
                .0
                .messages
                .iter()
                .any(|m| {
                    marker(&m.content)
                        || m.metadata.as_ref().is_some_and(|v| marker(&v.to_string()))
                })
            || crate::wake_inbox::WakeInbox::pending_ml_for_thread(self.state_dir(), id)?)
    }

    /// Atomically update organization metadata without rewriting the transcript.
    pub fn patch_thread(&self, id: &str, patch: ThreadPatch) -> Result<ThreadRecord, StoreError> {
        if patch.archived == Some(true) {
            Self::ensure_removable(id)?;
        }
        let path = self.thread_path(id)?;
        let _guard = self.thread_lock()?;
        let (mut thread, _) = self.read_thread_record(id, &path)?;
        let previous_prefs = self.preference_bytes(id)?;
        let mut preferences = Self::parse_preferences(previous_prefs.as_deref())?;
        if patch.title.is_none()
            && patch.pinned.is_none()
            && patch.starred.is_none()
            && patch.archived.is_none()
            && patch.settled.is_none()
            && patch.provider.is_none()
            && patch.model.is_none()
            && patch.permission_ceiling.is_none()
        {
            return Err(StoreError::InvalidInput(
                "at least one thread field is required".into(),
            ));
        }
        let permission_ceiling = match patch.permission_ceiling.as_deref() {
            Some(raw) => Some(crate::runner::PermissionMode::parse(raw).map_err(|_| {
                StoreError::InvalidInput("invalid_permission_ceiling".into())
            })?),
            None => None,
        };
        let routing = patch.provider.is_some() || patch.model.is_some();
        if routing
            || (patch.title.is_some() && matches!(thread.provider.as_str(), "claude" | "anthropic"))
        {
            project_assignment::NativeLeads::default().apply(self, &mut thread)?;
        }
        if routing {
            let project = self
                .project_row(thread.project_id.as_deref())
                .map_err(|code| StoreError::Corrupt(code.into()))?;
            if thread.role.as_deref() == Some(PROJECT_FEED_ROLE)
                || project.is_some_and(|row| {
                    project_assignment::lead_id(&row) == Some(id)
                        && (row["target"]["provider"].is_string()
                            || matches!(
                                row["orchestrator"].as_str(),
                                Some("claude" | "codex" | "gemini" | "local")
                            ))
                })
            {
                return Err(StoreError::InvalidInput(
                    "project controls thread route".into(),
                ));
            }
            let raw = patch.provider.as_deref().unwrap_or(&thread.provider);
            let provider = if raw.trim().eq_ignore_ascii_case("anthropic") {
                "claude".to_owned()
            } else {
                validate_thread_provider_name(raw)?
            };
            let model = patch.model.as_ref().unwrap_or(&thread.model);
            validate_model(model)?;
            let family = crate::web_host_routes::infer_provider_from_model(model);
            if family.map(|p| if p == "gemini" { "agy" } else { p }) != Some(provider.as_str()) {
                return Err(StoreError::InvalidInput("provider/model mismatch".into()));
            }
            self.validate_catalog_model(
                &provider,
                model,
                crate::native_harness::is_forbidden_model,
            )?;
            thread.model = model.clone();
            thread.provider = provider;
            preferences.provider = Some(thread.provider.clone());
            preferences.model = Some(thread.model.clone());
        }
        if (routing || patch.title.is_some())
            && matches!(thread.provider.as_str(), "claude" | "anthropic")
            && (patch.title.as_deref().is_some_and(marker)
                || self.has_ml_context(&thread, &path).unwrap_or(true))
        {
            return Err(StoreError::AlreadyExists(
                "claude_ml_context_excluded".into(),
            ));
        }
        let has_pref_patch = routing
            || patch.title.is_some()
            || patch.pinned.is_some()
            || patch.settled.is_some()
            || patch.starred.is_some()
            || patch.archived.is_some();
        if let Some(title) = patch.title {
            thread.title = validate_title(&title)?;
            thread.pending_title = false;
            preferences.title = Some(thread.title.clone());
        }
        preferences.pinned = patch.pinned.unwrap_or(preferences.pinned);
        preferences.settled_override = patch.settled.unwrap_or(preferences.settled_override);
        preferences.starred = patch.starred.unwrap_or(preferences.starred);
        preferences.archived = patch.archived.unwrap_or(preferences.archived);
        // Commit preferences, then permission ceiling, then task-memory archive.
        // A failed preferences write never touches the ceiling; a failed ceiling
        // write rolls back any partially-renamed ceiling before restoring preferences.
        let previous_ceiling = if permission_ceiling.is_some() {
            self.permission_ceiling_snapshot_bytes(id)?
        } else {
            None
        };
        if has_pref_patch {
            self.write_preferences(id, &preferences)?;
        }
        if let Some(mode) = permission_ceiling {
            if let Err(err) = self.write_permission_ceiling_locked(id, mode) {
                if let Err(rollback_err) =
                    self.rollback_permission_ceiling_locked(id, previous_ceiling.as_deref())
                {
                    return Err(StoreError::Io(io::Error::other(format!(
                        "{err}; permission ceiling rollback failed: {rollback_err}"
                    ))));
                }
                if has_pref_patch
                    && let Err(rollback_err) =
                        self.rollback_preferences_locked(id, previous_prefs.as_deref())
                {
                    return Err(StoreError::Io(io::Error::other(format!(
                        "{err}; preferences rollback failed: {rollback_err}"
                    ))));
                }
                return Err(err);
            }
            thread.permission_ceiling = Some(mode.as_str().to_owned());
        }
        if preferences.archived
            && let Err(err) = crate::project_memory::Store::new(self.state_dir())
                .archive_task(id)
                .map_err(|_| StoreError::Io(io::Error::other("task archive unavailable")))
        {
            if permission_ceiling.is_some()
                && let Err(rollback_err) =
                    self.rollback_permission_ceiling_locked(id, previous_ceiling.as_deref())
            {
                return Err(StoreError::Io(io::Error::other(format!(
                    "{err}; permission ceiling rollback failed: {rollback_err}"
                ))));
            }
            if has_pref_patch
                && let Err(rollback_err) =
                    self.rollback_preferences_locked(id, previous_prefs.as_deref())
            {
                return Err(StoreError::Io(io::Error::other(format!(
                    "{err}; preferences rollback failed: {rollback_err}"
                ))));
            }
            return Err(err);
        }
        thread.pinned = preferences.pinned;
        thread.settled = preferences.settled_override;
        thread.starred = preferences.starred;
        thread.archived = preferences.archived;
        thread.messages.clear();
        Ok(thread)
    }
}

#[test]
fn denylist_overrides_registry_membership() {
    let dir = crate::storage::tests::TempDir::new("blocked-route");
    let store = ThreadStore::open(dir.path()).unwrap();
    let model = "gpt-6.3-astra";
    store
        .registry
        .ingest_catalog([("codex", model, Default::default())], chrono::Utc::now())
        .unwrap();
    assert!(
        store
            .validate_catalog_model("codex", model, |_| false)
            .is_ok()
    );
    assert!(matches!(
        store.validate_catalog_model("codex", model, |id| id == model),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(
        store
            .validate_catalog_model("agy", model, |_| false)
            .is_err()
    );
}
