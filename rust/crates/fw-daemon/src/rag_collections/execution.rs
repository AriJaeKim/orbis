fn execute(root: &Path, request: Option<Request>, personal_enabled: bool) -> Result<Value> {
    let _guard = ROOTS.lock_file(root).map_err(|_| UNAVAILABLE)?;
    let mut catalog = Catalog::load(root)?;
    match request {
        None => {
            let deadline =
                Instant::now() + Duration::from_millis(rag_sqlite::SQLITE_STATS_DEADLINE_MS);
            let mut collections = Vec::new();
            for entry in catalog.inventory(root)? {
                let parts = entry.key.parts(root)?;
                let index = docs_index_stats(&entry, root, deadline);
                for part in 0..parts.len().max(1) {
                    if collections.len() >= MAX_COLLECTIONS {
                        return Err("catalog_full");
                    }
                    collections.push(stats(
                        &entry,
                        index.as_ref(),
                        parts.get(part).map(PathBuf::as_path),
                        entry.key.shard_name(part, parts.len() > 1),
                        deadline,
                    ));
                }
            }
            Ok(json!({"collections":collections, "personal_enabled":personal_enabled}))
        }
        Some(Request::Configure { collection }) => {
            catalog.upsert(root, collection)?;
            Ok(json!({"ok":true}))
        }
        Some(Request::Upsert {
            key,
            scope,
            digest,
            model,
            vector,
            include_personal,
        }) => {
            key.validate()?;
            if key.domain == Domain::Personal && !(personal_enabled && include_personal) {
                return Err("personal_opt_in_required");
            }
            let entries = catalog.inventory(root)?;
            if let Some(entry) = entries.iter().find(|e| e.key == key) {
                if !entry.enabled {
                    return Err("collection_disabled_or_unknown");
                }
            } else {
                // A producer may create the first built-in shard for a new
                // project. Custom and private collections require configuration.
                if key.id.is_some() || key.domain == Domain::Personal {
                    return Err("collection_disabled_or_unknown");
                }
                if entries.len() + Domain::ALL.len() > MAX_COLLECTIONS {
                    return Err("catalog_full");
                }
            }
            upsert(
                root,
                &key,
                &scope,
                &digest,
                model.as_deref(),
                &vector,
                AUTO_SHARD_VECTOR_CAP,
            )?;
            Ok(json!({"ok":true}))
        }
        Some(Request::Search {
            project_id,
            domains,
            all_projects,
            scope,
            vector,
            top_k,
            include_personal,
        }) => {
            if domains.is_empty() || project_id.as_deref().is_some_and(|id| !slug(id)) {
                return Err(INVALID);
            }
            if domains.contains(&Domain::Personal) && !(personal_enabled && include_personal) {
                return Err("personal_opt_in_required");
            }
            let mut entries = if all_projects {
                if project_id.is_some() || domains.iter().any(|d| *d != Domain::MemoryPatterns) {
                    return Err(INVALID);
                }
                catalog.inventory(root)?
            } else {
                catalog.for_project(project_id.as_deref())
            };
            entries.retain(|e| domains.contains(&e.key.domain));
            entries.sort_by(|a, b| a.key.cmp(&b.key));
            Ok(
                json!({"hits":search(root, &entries, &scope, &vector, top_k, Instant::now() + Duration::from_millis(SQLITE_QUERY_DEADLINE_MS))?}),
            )
        }
    }
}

pub(crate) fn respond(
    head: &Head<'_>,
    fw_dir: Option<&Path>,
    policy: Option<&RagPolicyStore>,
) -> Response {
    let Some(dir) = fw_dir.filter(|p| !p.as_os_str().is_empty()) else {
        return json_response(503, &json!({"error":UNAVAILABLE}));
    };
    let request = if head.method == "POST" {
        match serde_json::from_slice(head.body) {
            Ok(req) => Some(req),
            Err(_) => return json_response(400, &json!({"error":"invalid_request"})),
        }
    } else {
        None
    };
    let personal = policy
        .and_then(|p| p.load().ok())
        .is_some_and(|p| p.pc_indexing_enabled);
    match execute(&dir.join("index/vectors"), request, personal) {
        Ok(body) => json_response(200, &body),
        Err(error) => json_response(
            if error == UNAVAILABLE { 503 } else { 400 },
            &json!({"error":error}),
        ),
    }
}

#[test]
fn expired_search_does_not_wait_for_collection_lock() {
    let root = crate::storage::tests::temp_root("busy-collection");
    let _busy = ROOTS.lock_file(&root).unwrap();
    let other = root.join("independent-collection");
    assert!(matches!(
        search_sharded_until(
            &other,
            ShardSelection {
                project: None,
                cross_project: false,
                domains: &Domain::ALL,
            },
            "model",
            &[1.0],
            1,
            Instant::now() + Duration::from_secs(2)
        ),
        Err(ShardSearchError::NoShards)
    ));
    let result = search_sharded_until(
        &root.join("."),
        ShardSelection {
            project: None,
            cross_project: false,
            domains: &Domain::ALL,
        },
        "model",
        &[1.0],
        1,
        Instant::now() + Duration::from_millis(3),
    );
    assert_eq!(result.err(), Some(ShardSearchError::DeadlineExceeded));
    fs::remove_dir(root).unwrap();
}
