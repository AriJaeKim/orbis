impl MemoryFileStore {
    /// Construct a store rooted at `<state_dir>/memory/`.
    pub fn new(state_dir: impl AsRef<Path>) -> Self {
        Self {
            root: state_dir.as_ref().join(MEMORY_DIR),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn locks_dir(&self) -> PathBuf {
        self.root.join(LOCKS_DIR)
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.root.join(BACKUPS_DIR)
    }

    fn resolve_path(&self, slot: &MemorySlot) -> Result<(Vec<PathBuf>, PathBuf), MemoryFileError> {
        slot.validate()?;
        let segs = slot.relative_segments();
        let mut dirs = vec![self.root.clone()];
        let mut cur = self.root.clone();
        for seg in &segs[..segs.len() - 1] {
            cur = cur.join(seg);
            dirs.push(cur.clone());
        }
        let file = cur.join(&segs[segs.len() - 1]);
        Ok((dirs, file))
    }

    /// Read a memory slot. Missing slots return `exists: false` with empty content and `sha256: None`.
    pub fn get(&self, slot: &MemorySlot) -> Result<MemoryFileView, MemoryFileError> {
        let (dirs, path) = self.resolve_path(slot)?;
        for dir in &dirs {
            if dir.exists() {
                verify_dir_no_reparse(dir)?;
            } else {
                return Ok(MemoryFileView {
                    slot_key: slot.key(),
                    slot: slot.clone(),
                    exists: false,
                    content: String::new(),
                    sha256: None,
                    bytes: 0,
                    updated_at_ms: None,
                });
            }
        }
        if !regular_exists_no_follow(&path)? {
            return Ok(MemoryFileView {
                slot_key: slot.key(),
                slot: slot.clone(),
                exists: false,
                content: String::new(),
                sha256: None,
                bytes: 0,
                updated_at_ms: None,
            });
        }
        let (file, meta) = regular(&path, OpenOptions::new().read(true))?;
        let mut bytes = Vec::new();
        file.take(MAX_MEMORY_FILE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > MAX_MEMORY_FILE_BYTES {
            return Err(MemoryFileError::Corrupt(
                "stored memory file exceeds size limit".into(),
            ));
        }
        if bytes.contains(&0) {
            return Err(MemoryFileError::Corrupt(
                "stored memory file contains NUL byte".into(),
            ));
        }
        let sha256 = sha256_hex(&bytes);
        let content = String::from_utf8(bytes).map_err(|_| {
            MemoryFileError::Corrupt("stored memory file is not valid UTF-8".into())
        })?;
        let updated_at_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .and_then(|d| i64::try_from(d.as_millis()).ok());
        Ok(MemoryFileView {
            slot_key: slot.key(),
            slot: slot.clone(),
            exists: true,
            bytes: content.len(),
            content,
            sha256: Some(sha256),
            updated_at_ms,
        })
    }

    /// Write a memory slot atomically.
    ///
    /// - Existing files REQUIRE `expected_sha256` (and `create_only == false`) and produce a
    ///   timestamped backup under `<state_dir>/memory/backups/` before overwrite.
    /// - New files REQUIRE `create_only == true` and `expected_sha256 == None`.
    pub fn save(
        &self,
        slot: &MemorySlot,
        content: &str,
        expected_sha256: Option<&str>,
        create_only: bool,
        now_ms: i64,
    ) -> Result<SaveMemoryFileResult, MemoryFileError> {
        slot.validate()?;
        validate_content(content)?;
        if now_ms < 0 {
            return Err(MemoryFileError::InvalidInput(
                "now_ms must be non-negative".into(),
            ));
        }
        if create_only && expected_sha256.is_some() {
            return Err(MemoryFileError::InvalidInput(
                "create_only cannot be combined with expected_sha256".into(),
            ));
        }
        if let Some(expected) = expected_sha256
            && !is_valid_sha256_hex(expected)
        {
            return Err(MemoryFileError::InvalidInput(
                "expected_sha256 must be 64 hex characters".into(),
            ));
        }

        let (dirs, file_path) = self.resolve_path(slot)?;
        for dir in &dirs {
            ensure_dir_no_reparse(dir)?;
        }
        let locks_dir = self.locks_dir();
        let backups_dir = self.backups_dir();
        ensure_dir_no_reparse(&locks_dir)?;
        ensure_dir_no_reparse(&backups_dir)?;

        let slot_key = slot.key();
        let lock_path = locks_dir.join(format!("{slot_key}.lock"));
        let _lock = fw_core::storage::lock_sidecar(&lock_path, LOCK_WAIT, LOCK_POLL)?;

        let backup_created = if regular_exists_no_follow(&file_path)? {
            let existing_bytes = read(&file_path, MAX_MEMORY_FILE_BYTES)?;
            let current_sha = sha256_hex(&existing_bytes);
            if create_only {
                return Err(MemoryFileError::Conflict {
                    current_sha256: Some(current_sha),
                });
            }
            let Some(expected) = expected_sha256 else {
                return Err(MemoryFileError::Conflict {
                    current_sha256: Some(current_sha),
                });
            };
            if !sha256_matches(expected, &current_sha) {
                return Err(MemoryFileError::Conflict {
                    current_sha256: Some(current_sha),
                });
            }
            let backup_path = next_backup_path(&backups_dir, &slot_key, now_ms as u64)?;
            atomic(&backup_path, &existing_bytes, None)?;
            prune_backups(&backups_dir, &slot_key, MAX_BACKUPS_PER_SLOT)?;
            true
        } else {
            if !create_only || expected_sha256.is_some() {
                return Err(MemoryFileError::Conflict {
                    current_sha256: None,
                });
            }
            false
        };

        atomic(&file_path, content.as_bytes(), None)?;
        let new_sha = sha256_hex(content.as_bytes());
        Ok(SaveMemoryFileResult {
            backup_created,
            memory_file: MemoryFileView {
                slot_key,
                slot: slot.clone(),
                exists: true,
                bytes: content.len(),
                content: content.to_owned(),
                sha256: Some(new_sha),
                updated_at_ms: Some(now_ms),
            },
        })
    }

    /// List all existing valid memory slots under `<state_dir>/memory/` (excluding `locks/` and `backups/`).
    pub fn list(&self) -> Result<Vec<MemorySlotSummary>, MemoryFileError> {
        if !self.root.exists() {
            return Ok(Vec::new());
        }
        verify_dir_no_reparse(&self.root)?;
        let mut slots = Vec::new();
        let global_shared = MemorySlot::GlobalShared;
        if let Ok(v) = self.get(&global_shared)
            && v.exists
            && let Some(sha) = v.sha256
        {
            slots.push(MemorySlotSummary {
                slot_key: v.slot_key,
                slot: v.slot,
                bytes: v.bytes,
                sha256: sha,
                updated_at_ms: v.updated_at_ms,
            });
        }
        let global_agents = self.root.join("global").join("agents");
        if global_agents.exists() {
            verify_dir_no_reparse(&global_agents)?;
            for entry in fs::read_dir(&global_agents)? {
                let entry = entry?;
                let name = entry.file_name();
                let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(".md")) else {
                    continue;
                };
                if validate_id(stem, "agent_id").is_ok() {
                    let slot = MemorySlot::GlobalAgent {
                        agent_id: stem.to_owned(),
                    };
                    if let Ok(v) = self.get(&slot)
                        && v.exists
                        && let Some(sha) = v.sha256
                    {
                        slots.push(MemorySlotSummary {
                            slot_key: v.slot_key,
                            slot: v.slot,
                            bytes: v.bytes,
                            sha256: sha,
                            updated_at_ms: v.updated_at_ms,
                        });
                    }
                }
            }
        }
        let projects_dir = self.root.join("projects");
        if projects_dir.exists() {
            verify_dir_no_reparse(&projects_dir)?;
            for proj_entry in fs::read_dir(&projects_dir)? {
                let proj_entry = proj_entry?;
                let Some(project_id) = proj_entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if validate_id(&project_id, "project_id").is_err() {
                    continue;
                }
                let pdir = proj_entry.path();
                if !pdir.is_dir() {
                    continue;
                }
                verify_dir_no_reparse(&pdir)?;
                let shared_slot = MemorySlot::ProjectShared {
                    project_id: project_id.clone(),
                };
                if let Ok(v) = self.get(&shared_slot)
                    && v.exists
                    && let Some(sha) = v.sha256
                {
                    slots.push(MemorySlotSummary {
                        slot_key: v.slot_key,
                        slot: v.slot,
                        bytes: v.bytes,
                        sha256: sha,
                        updated_at_ms: v.updated_at_ms,
                    });
                }
                let agents_dir = pdir.join("agents");
                if agents_dir.exists() {
                    verify_dir_no_reparse(&agents_dir)?;
                    for agent_entry in fs::read_dir(&agents_dir)? {
                        let agent_entry = agent_entry?;
                        let name = agent_entry.file_name();
                        let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(".md")) else {
                            continue;
                        };
                        if validate_id(stem, "agent_id").is_ok() {
                            let slot = MemorySlot::ProjectAgent {
                                project_id: project_id.clone(),
                                agent_id: stem.to_owned(),
                            };
                            if let Ok(v) = self.get(&slot)
                                && v.exists
                                && let Some(sha) = v.sha256
                            {
                                slots.push(MemorySlotSummary {
                                    slot_key: v.slot_key,
                                    slot: v.slot,
                                    bytes: v.bytes,
                                    sha256: sha,
                                    updated_at_ms: v.updated_at_ms,
                                });
                            }
                        }
                    }
                }
            }
        }
        slots.sort_by(|a, b| a.slot_key.cmp(&b.slot_key));
        Ok(slots)
    }
}

fn map_error(err: MemoryFileError) -> Response {
    match err {
        MemoryFileError::InvalidInput(_) => error(400, "invalid_request"),
        MemoryFileError::ContentTooLarge { .. } => error(413, "payload_too_large"),
        MemoryFileError::Conflict { current_sha256 } => json_response(
            409,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "error": { "code": "conflict", "current_sha256": current_sha256 },
            }),
        ),
        MemoryFileError::Corrupt(_) => error(503, "memory_file_corrupt"),
        MemoryFileError::Storage(_) => error(503, "memory_file_storage_unavailable"),
    }
}

/// Handle `GET` / `HEAD` `/v1/memory-files`.
pub(crate) fn respond_memory_list(head: &Head<'_>, store: Option<&MemoryFileStore>) -> Response {
    if !matches!(head.method, "GET" | "HEAD") {
        return error_with_allow(405, "method_not_allowed", Some(MEMORY_LIST_ALLOW));
    }
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(store) = store else {
        return error(503, "memory_files_unavailable");
    };
    match store.list() {
        Ok(files) => {
            let mut body = json!({
                "schema_version": SCHEMA_VERSION,
                "memory_files": files,
            });
            if let Some(curated) = curated_memory_metadata(&store.root) {
                body["curated_memory"] = curated;
            }
            json_response(200, &body)
        }
        Err(err) => map_error(err),
    }
}

/// Presence and revision of the curated `MEMORY.md` and `USER.md`, never their text.
/// `None` when neither exists. An unsafe or unreadable file reports no revision at all.
fn curated_memory_metadata(root: &Path) -> Option<serde_json::Value> {
    use fw_core::curated_memory::{CuratedMemorySnapshot, Section};
    let sections = [("memory", Section::Memory), ("user", Section::User)];
    if !sections
        .iter()
        .any(|(_, section)| root.join(section.filename()).symlink_metadata().is_ok())
    {
        return None;
    }
    let Ok(snapshot) = CuratedMemorySnapshot::load(root) else {
        return Some(json!({ "available": false }));
    };
    let mut out = json!({ "available": true });
    for (key, section) in sections {
        let revision = snapshot.revision(section).map(|digest| {
            use std::fmt::Write as _;
            digest.iter().fold(String::with_capacity(64), |mut hex, byte| {
                let _ = write!(hex, "{byte:02x}");
                hex
            })
        });
        out[key] = json!({ "present": revision.is_some(), "revision": revision });
    }
    Some(out)
}

/// Handle `GET` / `HEAD` / `PUT` `/v1/memory-files/<slot_key>`.
pub(crate) fn respond_memory_slot(
    head: &Head<'_>,
    slot_key: &str,
    store: Option<&MemoryFileStore>,
    now: DateTime<Utc>,
) -> Response {
    if !matches!(head.method, "GET" | "HEAD" | "PUT") {
        return error_with_allow(405, "method_not_allowed", Some(MEMORY_SLOT_ALLOW));
    }
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Ok(slot) = MemorySlot::parse_key(slot_key) else {
        return error(400, "invalid_memory_slot");
    };
    let Some(store) = store else {
        return error(503, "memory_files_unavailable");
    };
    match head.method {
        "GET" | "HEAD" => match store.get(&slot) {
            Ok(view) => json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "memory_file": view,
                }),
            ),
            Err(err) => map_error(err),
        },
        "PUT" => {
            let req: SaveMemoryFileRequest =
                match parse_json_body_with_limit(head.body, MAX_MEMORY_FILE_BODY_BYTES) {
                    Ok(parsed) => parsed,
                    Err(resp) => return resp,
                };
            match store.save(
                &slot,
                &req.content,
                req.expected_sha256.as_deref(),
                req.create_only,
                now.timestamp_millis(),
            ) {
                Ok(saved) => json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "ok": true,
                        "backup_created": saved.backup_created,
                        "memory_file": saved.memory_file,
                    }),
                ),
                Err(err) => map_error(err),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some(MEMORY_SLOT_ALLOW)),
    }
}
