#[path = "transfer/archive.rs"]
mod archive;

/// Handle `POST /v1/export/info`.
pub(crate) fn respond_export_info(
    head: &Head<'_>,
    snap: &Snapshot<'_>,
    live: Option<&LiveServices>,
    now: DateTime<Utc>,
) -> Response {
    if head.query.is_some() {
        return error(400, "unexpected_query");
    }
    if head.body.len() > MAX_EXPORT_BODY_BYTES {
        return error(413, "body_too_large");
    }
    let req: ExportInfoRequest = match serde_json::from_slice(head.body) {
        Ok(parsed) => parsed,
        Err(_) => return error(400, "invalid_payload"),
    };
    if req.sections == [archive::SERVICE] && req.pipeline.is_none() && req.other_glob.is_none() {
        return archive::export(live, now);
    }
    let sections = match select_sections(&req.sections, EXPORT_INFO_SECTIONS) {
        Ok(s) => s,
        Err(resp) => return resp,
    };

    let default_cfg = ExportImportConfig::default();
    let cfg = live
        .and_then(|s| s.export_import.as_deref())
        .unwrap_or(&default_cfg);
    let mut ctr = ExportCounter::default();

    let mut bundle = Map::new();
    bundle.insert("kind".into(), json!("fleet-watch-info-export"));
    bundle.insert("version".into(), json!(1));
    bundle.insert("generated_at".into(), json!(now.to_rfc3339()));
    bundle.insert(
        "note".into(),
        json!(
            "Secrets are replaced with [redacted]. Fleet Watch source code and internals are never included."
        ),
    );

    if sections.contains(&"agent_files") {
        let mut files = Vec::new();
        for (label, path) in &cfg.agent_files {
            let text = read_text_bounded(path, EXPORT_FILE_MAX_BYTES, false, cfg, &mut ctr);
            files.push(json!({
                "label": label,
                "path": path_posix(path),
                "present": text.is_some(),
                "content": text,
            }));
        }
        bundle.insert("agent_files".into(), Value::Array(files));
    }

    if sections.contains(&"machines") {
        bundle.insert("machines".into(), sanitize_machines(snap.status));
    }

    if sections.contains(&"pipeline") {
        let Some(raw_parts) = req.pipeline.as_ref() else {
            return error(400, "invalid_pipeline_parts");
        };
        let parts = match select_sections_with_code(
            raw_parts,
            EXPORT_PIPELINE_PARTS,
            "invalid_pipeline_parts",
        ) {
            Ok(p) => p,
            Err(resp) => return resp,
        };
        let mut pipe = Map::new();
        if parts.contains(&"core_gate_queue") {
            pipe.insert(
                "core_gate_queue".into(),
                snap.status
                    .get("core_gate_queue")
                    .cloned()
                    .unwrap_or(Value::Null),
            );
        }
        if parts.contains(&"prs") {
            pipe.insert(
                "prs".into(),
                snap.status
                    .get("prs")
                    .cloned()
                    .unwrap_or_else(|| json!({"ok": null, "items": null})),
            );
        }
        if parts.contains(&"worktrees") {
            pipe.insert(
                "worktrees".into(),
                snap.status.get("worktrees").cloned().unwrap_or(Value::Null),
            );
        }
        if parts.contains(&"collab") {
            pipe.insert(
                "collab".into(),
                json!({
                    "recent_activity": snap.status.get("recent_activity").cloned().unwrap_or_else(|| json!([]))
                }),
            );
        }
        if parts.contains(&"local_telemetry") {
            pipe.insert(
                "local_telemetry".into(),
                json!({
                    "token_economics": snap.status.get("token_economics").cloned().unwrap_or(Value::Null),
                    "run_log_tail": [],
                }),
            );
        }
        if parts.contains(&"json_files") {
            let mut jf = Map::new();
            for (name, path) in &cfg.json_files {
                let val = if is_path_denied(path, &cfg.deny_dirs) {
                    Value::Null
                } else {
                    std::fs::read(path)
                        .ok()
                        .filter(|b| b.len() <= EXPORT_FILE_MAX_BYTES)
                        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                        .unwrap_or(Value::Null)
                };
                jf.insert(name.clone(), val);
            }
            pipe.insert("json_files".into(), Value::Object(jf));
        }
        if parts.contains(&"collab_md") {
            let (path_str, tail) = match cfg.collab_md_path.as_deref() {
                Some(p) => (
                    path_posix(p),
                    read_text_bounded(p, EXPORT_COLLAB_TAIL_BYTES, true, cfg, &mut ctr),
                ),
                None => (String::new(), None),
            };
            pipe.insert(
                "collab_md".into(),
                json!({
                    "path": path_str,
                    "tail": tail,
                }),
            );
        }
        if parts.contains(&"other") {
            let Some(pattern) = req.other_glob.as_deref() else {
                return error(400, "invalid_other_glob");
            };
            let files = match scan_other_glob(pattern, cfg, &mut ctr) {
                Ok(f) => f,
                Err(resp) => return resp,
            };
            pipe.insert(
                "other".into(),
                json!({
                    "glob": pattern,
                    "files": files,
                }),
            );
        }
        bundle.insert("pipeline".into(), Value::Object(pipe));
    }

    let mut scrubbed = scrub_value(Value::Object(bundle), &mut ctr, 0);
    if let Value::Object(ref mut map) = scrubbed {
        map.insert("redactions".into(), json!(ctr.redactions));
    }
    let content = serde_json::to_string_pretty(&scrubbed).unwrap_or_else(|_| "{}".into());
    let filename = format!("fleet-watch-info-{}.json", now.format("%Y%m%d-%H%M%S"));
    export_result_response(&filename, "application/json", content, &sections, &ctr, now)
}

/// Handle `POST /v1/import/service`.
pub(crate) fn respond_import_service(
    head: &Head<'_>,
    live: Option<&LiveServices>,
    now: DateTime<Utc>,
) -> Response {
    if head.query.is_some() {
        return error(400, "unexpected_query");
    }
    if head.body.len() > MAX_EXPORT_BODY_BYTES {
        return error(413, "body_too_large");
    }
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Import {
        Service(ImportServiceRequest),
        Archive(archive::Archive),
    }
    let req = match serde_json::from_slice(head.body) {
        Ok(Import::Service(req)) => req,
        Ok(Import::Archive(archive)) => return archive::preview(live, archive),
        Err(_) => return error(400, "invalid_payload"),
    };
    let service = req.service.trim();
    if !IMPORT_SERVICES.contains(&service) {
        return error(400, "invalid_service");
    }

    let default_cfg = ExportImportConfig::default();
    let cfg = live
        .and_then(|s| s.export_import.as_deref())
        .unwrap_or(&default_cfg);
    let ctr = ExportCounter::default();

    let have_skills: HashSet<String> = list_skills_in_dir(cfg.skills_dir.as_deref(), cfg)
        .into_iter()
        .map(|(name, _)| name)
        .collect();

    let mut items: Vec<Value> = Vec::new();

    if let Some(skill_dir) = cfg.service_skill_dirs.get(service)
        && skill_dir.is_dir()
    {
        for (name, _) in list_skills_in_dir(Some(skill_dir.as_path()), cfg) {
            if items.len() >= IMPORT_ITEMS_MAX {
                break;
            }
            let reason = if have_skills.contains(&name) {
                "already in Fleet Watch's skill list"
            } else {
                "copy the folder into Fleet Watch's skills folder to add it"
            };
            items.push(json!({
                "kind": "skill",
                "title": name,
                "detail": "skill folder",
                "importable": false,
                "reason": reason,
                "fw_schedule": null,
            }));
        }
    }

    if items.len() < IMPORT_ITEMS_MAX
        && let Some(agent_file) = cfg.service_agent_files.get(service)
        && agent_file.is_file()
        && !is_path_denied(agent_file, &cfg.deny_dirs)
    {
        let title = agent_file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        items.push(json!({
            "kind": "agent_file",
            "title": title,
            "detail": path_posix(agent_file),
            "importable": false,
            "reason": "shown for reference; Fleet Watch reads it in place",
            "fw_schedule": null,
        }));
    }

    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "ok": true,
            "service": service,
            "items": items,
            "redactions": ctr.redactions,
            "generated_at": now.to_rfc3339(),
        }),
    )
}
