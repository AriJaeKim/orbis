#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    Configure {
        collection: Entry,
    },
    Upsert {
        key: Key,
        scope: String,
        digest: String,
        model: Option<String>,
        vector: Vec<f32>,
        #[serde(default)]
        include_personal: bool,
    },
    Search {
        project_id: Option<String>,
        domains: BTreeSet<Domain>,
        #[serde(default)]
        all_projects: bool,
        scope: String,
        vector: Vec<f32>,
        top_k: usize,
        #[serde(default)]
        include_personal: bool,
    },
}

fn valid_key(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= MAX_KEY_BYTES && !value.chars().any(char::is_control)
}

// Never resolve a shared pattern as a foreign document digest.
fn pattern(value: &str) -> bool {
    if value
        .strip_prefix("sanitized:sha256:")
        .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return true;
    }
    matches!(
        value,
        "sanitized:boundary-tests"
            | "sanitized:retry-backoff"
            | "sanitized:validate-input"
            | "sanitized:atomic-write"
    )
}

pub(crate) fn configure_vector_writer(conn: &Connection) -> rusqlite::Result<()> {
    let busy = Duration::from_millis(SQLITE_BUSY_TIMEOUT_MS);
    sqlite_pool::configure(conn, busy, sqlite_pool::Durability::Full)?;
    // A reader may block a legacy shard's switch. Keep FULL until WAL is active.
    if sqlite_pool::enable_wal(conn, busy)? {
        conn.pragma_update(None, "synchronous", "NORMAL")?;
    }
    Ok(())
}

/// The embedding model a managed shard was created with. Legacy shards do not record one.
fn stored_model(conn: &Connection) -> Option<String> {
    conn.query_row(
        "SELECT model FROM collection_info WHERE length(CAST(model AS BLOB)) <= 128",
        [],
        |r| r.get(0),
    )
    .ok()
}

fn upsert(
    root: &Path,
    key: &Key,
    scope: &str,
    digest: &str,
    model: Option<&str>,
    vector: &[f32],
    cap: usize,
) -> Result<()> {
    if model.is_some_and(|m| !valid_key(m)) {
        return Err("invalid_model");
    }
    if key.domain == Domain::MemoryPatterns && !pattern(digest) {
        return Err("invalid_pattern");
    }
    if !valid_key(scope) || !valid_key(digest) {
        return Err("invalid_vector");
    }
    let encoded = QuantizedVector::quantize(vector).map_err(|_| "invalid_vector")?;
    let parts = key.parts(root)?;
    let mut target = None;
    let mut producer = model.map(str::to_owned);
    let deadline = Instant::now() + Duration::from_millis(SQLITE_QUERY_DEADLINE_MS);
    for (part, path) in parts.iter().enumerate() {
        let conn = rag_sqlite::open_readonly_sqlite(path, deadline).ok_or(UNAVAILABLE)?;
        let dimensions: i64 = conn
            .query_row("SELECT dimensions FROM collection_info", [], |r| r.get(0))
            .map_err(|_| "unmanaged_collection")?;
        if dimensions != vector.len() as i64 {
            return Err("dimension_mismatch");
        }
        // Older managed shards contain only dimensions. Never label their
        // existing rows with the model from a single new embedding.
        let stored = stored_model(&conn);
        if let Some(expected) = &producer {
            if stored.as_ref().ok_or("model_unverified")? != expected {
                return Err("model_mismatch");
            }
        } else {
            producer = stored;
        }
        // A replacement must stay in its original partition even when full.
        let present: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM vectors WHERE scope=? AND digest=?)",
                params![scope, digest],
                |r| r.get(0),
            )
            .map_err(|_| UNAVAILABLE)?;
        if present
            || (part + 1 == parts.len()
                && conn
                    .query_row("SELECT count(*) FROM vectors", [], |r| r.get::<_, i64>(0))
                    .map_err(|_| UNAVAILABLE)?
                    < cap as i64)
        {
            target = Some((
                path.clone(),
                rag_sqlite::vector_encoding(&conn).ok_or("invalid_index")?,
            ));
            break;
        }
    }
    let existing = target.is_some();
    let (path, encoding) = match target {
        Some(pair) => pair,
        None => {
            if parts.len() >= MAX_COLLECTIONS {
                return Err("collection_full");
            }
            if producer.is_none() {
                return Err("model_required");
            }
            (key.part_path(root, parts.len())?, "i8")
        }
    };
    ensure_dir_no_reparse(path.parent().ok_or(INVALID)?).map_err(|_| UNAVAILABLE)?;
    if existing && vector_file_stats(&path).ok_or(UNAVAILABLE)?.0 >= MAX_VECTOR_FILE_BYTES {
        return Err("collection_full");
    }
    if regular_exists_no_follow(&path).is_err() || !rag_sqlite::validate_sidecars_no_reparse(&path)
    {
        return Err(UNAVAILABLE);
    }
    let sql = || -> rusqlite::Result<()> {
        let mut conn = Connection::open(&path)?;
        configure_vector_writer(&conn)?;
        let page_size: i64 = conn.pragma_query_value(None, "page_size", |row| row.get(0))?;
        let max_pages = MAX_VECTOR_FILE_BYTES as i64 / page_size;
        conn.pragma_update(None, "max_page_count", max_pages)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Legacy files are readable but belong to their original indexer. Do not
        // mix model data or replace legacy rows in an unowned database.
        if !existing {
            tx.execute_batch(
                "CREATE TABLE vectors(scope TEXT NOT NULL, digest TEXT NOT NULL,
                vec BLOB NOT NULL, scale REAL NOT NULL, PRIMARY KEY(scope,digest)) WITHOUT ROWID;
                CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
                CREATE VIEW collection_info AS SELECT
                    CAST((SELECT value FROM meta WHERE key='dimensions') AS INTEGER) AS dimensions,
                    (SELECT value FROM meta WHERE key='model_id') AS model;",
            )?;
            tx.execute(
                "INSERT INTO meta VALUES ('dimensions',?),('model_id',?),('quantization','i8')",
                params![vector.len().to_string(), producer],
            )?;
        }
        if encoding == "i8" {
            tx.execute(
                "INSERT INTO vectors(scope,digest,vec,scale) VALUES(?,?,?,?)
                ON CONFLICT(scope,digest) DO UPDATE SET vec=excluded.vec,scale=excluded.scale",
                params![
                    scope,
                    digest,
                    encoded
                        .codes()
                        .iter()
                        .map(|&code| code as u8)
                        .collect::<Vec<_>>(),
                    encoded.scale()
                ],
            )?;
        } else {
            let bytes: Vec<u8> = vector.iter().flat_map(|v| v.to_ne_bytes()).collect();
            tx.execute(
                "INSERT INTO vectors(scope,digest,vec) VALUES(?,?,?)
            ON CONFLICT(scope,digest) DO UPDATE SET vec=excluded.vec",
                params![scope, digest, bytes],
            )?;
        }
        tx.commit()
    };
    sql().map_err(|_| UNAVAILABLE)
}

#[derive(Serialize)]
struct Hit<'a> {
    key: &'a Key,
    digest: String,
    score: f32,
}

/// Bounded best-first accumulator shared by every batch of every shard. It never holds more
/// than `limit` hits, and a candidate that cannot enter the list costs no allocation.
/// Ranking: score descending, then collection key, then digest ascending.
struct TopK<'a> {
    limit: usize,
    hits: Vec<Hit<'a>>,
}

impl<'a> TopK<'a> {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            hits: Vec::with_capacity(limit),
        }
    }

    /// `Less` when the candidate ranks strictly ahead of `held`, `Greater` when behind it.
    fn rank(held: &Hit<'_>, key: &Key, digest: &str, score: f32) -> Ordering {
        held.score
            .total_cmp(&score)
            .then_with(|| key.cmp(held.key))
            .then_with(|| digest.cmp(held.digest.as_str()))
    }

    fn offer(&mut self, key: &'a Key, digest: &str, score: f32) {
        let full = self.hits.len() == self.limit;
        if full
            && self
                .hits
                .last()
                .is_none_or(|worst| Self::rank(worst, key, digest, score) != Ordering::Less)
        {
            return;
        }
        // Equal candidates queue behind the ones already held, as a stable sort would.
        let position = self
            .hits
            .partition_point(|held| Self::rank(held, key, digest, score) != Ordering::Less);
        // A full list recycles the evicted hit's digest buffer.
        let mut owned = match full.then(|| self.hits.pop()).flatten() {
            Some(evicted) => evicted.digest,
            None => String::new(),
        };
        owned.clear();
        owned.push_str(digest);
        self.hits.insert(
            position,
            Hit {
                key,
                digest: owned,
                score,
            },
        );
    }
}

fn search<'a>(
    root: &Path,
    entries: &'a [Entry],
    scope: &str,
    vector: &[f32],
    top_k: usize,
    deadline: Instant,
) -> Result<Vec<Hit<'a>>> {
    if !valid_key(scope) || !(1..=MAX_QUERY_TOP_K).contains(&top_k) {
        return Err("invalid_query");
    }
    let query = QuantizedVector::quantize(vector).map_err(|_| "invalid_vector")?;
    let mut best = TopK::new(top_k);
    // Scratch buffers live for the whole search; every batch clears and refills them.
    let mut index = QuantizedIndex::new(query.dimensions()).map_err(|_| "invalid_vector")?;
    let mut digests = String::new();
    let mut digest_ends: Vec<usize> = Vec::with_capacity(SEARCH_BATCH);
    let mut floats: Vec<f32> = Vec::new();
    for entry in entries.iter().filter(|e| e.enabled) {
        for path in entry.key.parts(root)? {
            if Instant::now() >= deadline {
                return Err("scan_limit");
            }
            if vector_file_stats(&path).ok_or(UNAVAILABLE)?.0 > MAX_VECTOR_FILE_BYTES {
                return Err("collection_too_large");
            }
            let conn = rag_sqlite::open_readonly_sqlite(&path, deadline).ok_or(UNAVAILABLE)?;
            // Only some models can be screened by prefix. An unrecorded one is scanned in full.
            let model = stored_model(&conn).unwrap_or_default();
            let compact = rag_sqlite::vector_encoding(&conn).ok_or("invalid_index")? == "i8";
            let width = if compact {
                vector.len()
            } else {
                std::mem::size_of_val(vector)
            };
            let scale = if compact { "scale" } else { "NULL" };
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT CASE WHEN length(CAST(digest AS BLOB)) <= ?1 THEN digest END,
                      CASE WHEN length(vec) = ?2 THEN vec END, {scale}
                      FROM vectors WHERE scope=?3 ORDER BY digest"
                ))
                .map_err(|_| UNAVAILABLE)?;
            let mut rows = stmt
                .query(params![MAX_KEY_BYTES as i64, width as i64, scope])
                .map_err(|_| UNAVAILABLE)?;
            loop {
                index.clear();
                digests.clear();
                digest_ends.clear();
                while digest_ends.len() < SEARCH_BATCH {
                    let Some(row) = rows.next().map_err(|_| UNAVAILABLE)? else {
                        break;
                    };
                    if Instant::now() >= deadline {
                        return Err("scan_limit");
                    }
                    let digest = row
                        .get_ref(0)
                        .map_err(|_| UNAVAILABLE)?
                        .as_str()
                        .map_err(|_| UNAVAILABLE)?;
                    let bytes = row
                        .get_ref(1)
                        .map_err(|_| UNAVAILABLE)?
                        .as_blob()
                        .map_err(|_| UNAVAILABLE)?;
                    if entry.key.domain == Domain::MemoryPatterns && !pattern(digest) {
                        continue;
                    }
                    if !valid_key(digest) || bytes.len() != width {
                        return Err("invalid_index");
                    }
                    if compact {
                        index
                            .push_encoded(bytes, row.get(2).map_err(|_| "invalid_index")?)
                            .map_err(|_| "invalid_index")?;
                    } else {
                        floats.clear();
                        floats.extend(
                            bytes
                                .as_chunks::<{ size_of::<f32>() }>()
                                .0
                                .iter()
                                .map(|&b| f32::from_ne_bytes(b)),
                        );
                        index.push(&floats).map_err(|_| "invalid_index")?;
                    }
                    digests.push_str(digest);
                    digest_ends.push(digests.len());
                }
                if Instant::now() >= deadline {
                    return Err("scan_limit");
                }
                let hits = fw_core::rag_mrl_funnel::search_for_model(&index, &query, top_k, &model)
                    .map_err(|_| UNAVAILABLE)?;
                for hit in hits {
                    let end = digest_ends[hit.row];
                    let start = hit.row.checked_sub(1).map_or(0, |prev| digest_ends[prev]);
                    best.offer(&entry.key, &digests[start..end], hit.score);
                }
                if digest_ends.len() < SEARCH_BATCH {
                    break;
                }
            }
        }
    }
    Ok(best.hits)
}

/// A digest is only meaningful in its originating collection.
pub(crate) struct ShardHit {
    pub(crate) key: Key,
    pub(crate) digest: String,
    pub(crate) score: f32,
}

/// Why a sharded search produced no list; lets callers report an honest fallback.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ShardSearchError {
    /// No enabled, readable shard exists for the requested scope.
    NoShards,
    /// The shard scan hit its deadline.
    DeadlineExceeded,
    Failed,
}

pub(crate) struct ShardSelection<'a> {
    pub project: Option<&'a str>,
    pub cross_project: bool,
    pub domains: &'a [Domain],
}

/// Select exact project shards and optionally sanitized pattern shards before top-K.
pub(crate) fn search_sharded_until(
    root: &Path,
    selection: ShardSelection<'_>,
    scope: &str,
    vector: &[f32],
    top_k: usize,
    deadline: Instant,
) -> std::result::Result<Vec<ShardHit>, ShardSearchError> {
    let ShardSelection {
        project,
        cross_project,
        domains,
    } = selection;
    if project.is_some_and(|id| !slug(id)) {
        return Err(ShardSearchError::NoShards);
    }
    let _guard = ROOTS
        .lock_file_until(root, deadline)
        .map_err(|_| ShardSearchError::Failed)?
        .ok_or(ShardSearchError::DeadlineExceeded)?;
    let catalog = Catalog::load(root).map_err(|_| ShardSearchError::NoShards)?;
    let mut entries = if cross_project {
        catalog.inventory(root)
    } else {
        Ok(catalog.for_project(project))
    }
    .map_err(|_| ShardSearchError::NoShards)?;
    entries.retain(|e| {
        e.enabled
            && domains.contains(&e.key.domain)
            && !matches!(
                e.key.domain,
                Domain::Personal | Domain::MemoryGlobal | Domain::MemoryProject
            )
            && (e.key.project_id.as_deref() == project
                || (cross_project && e.key.domain == Domain::MemoryPatterns))
    });
    entries.sort_by(|a, b| a.key.cmp(&b.key));
    // Missing shard files are the normal "never indexed" case, not a search failure.
    let mut populated = false;
    for entry in &entries {
        if Instant::now() >= deadline {
            return Err(ShardSearchError::DeadlineExceeded);
        }
        if entry.key.parts(root).is_ok_and(|parts| !parts.is_empty()) {
            populated = true;
            break;
        }
    }
    if !populated {
        return Err(ShardSearchError::NoShards);
    }
    search(root, &entries, scope, vector, top_k, deadline)
        .map(|hits| {
            hits.into_iter()
                .map(|hit| ShardHit {
                    key: hit.key.clone(),
                    digest: hit.digest,
                    score: hit.score,
                })
                .collect()
        })
        .map_err(|error| match error {
            _ if Instant::now() >= deadline => ShardSearchError::DeadlineExceeded,
            "scan_limit" => ShardSearchError::DeadlineExceeded,
            UNAVAILABLE | INVALID => ShardSearchError::NoShards,
            _ => ShardSearchError::Failed,
        })
}

/// Write one compact vector through the production upsert path (test fixtures only).
#[cfg(test)]
pub(crate) fn put_for_test(
    root: &Path,
    project: Option<&str>,
    domain: &str,
    scope: &str,
    digest: &str,
    vector: &[f32],
) {
    let key = Key {
        project_id: project.map(str::to_owned),
        domain: serde_json::from_value(json!(domain)).unwrap(),
        id: None,
    };
    upsert(
        root,
        &key,
        scope,
        digest,
        Some("synthetic/golden"),
        vector,
        AUTO_SHARD_VECTOR_CAP,
    )
    .unwrap();
}

#[cfg(test)]
mod funnel_tests {
    use super::*;

    #[test]
    fn prefix_screen_runs_only_when_the_recorded_model_was_trained_for_it() {
        const SCREENED: &str = "nomic-embed-text-v1.5";
        let row = |prefix: f32, tail: f32| [[prefix; 64], [tail; 64]].concat();
        let finds_tail_match = |scope: &str, model: Option<&str>| {
            let root = crate::storage::tests::temp_root("rag-prefix-screen");
            let key = Key {
                project_id: Some("orbis".to_owned()),
                domain: Domain::Docs,
                id: None,
            };
            let put = |digest: &str, vector: &[f32]| {
                let model = Some("synthetic/golden");
                upsert(&root, &key, scope, digest, model, vector, AUTO_SHARD_VECTOR_CAP).unwrap();
            };
            put("tail-only", &row(0.0, 1.0));
            put("best", &row(1.0, 1.0));
            put("filler", &row(1.0, -0.5));
            let conn = Connection::open(key.path(&root).unwrap()).unwrap();
            conn.execute(
                "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<?)
                 INSERT INTO vectors SELECT scope, digest||x, vec, scale FROM vectors, n
                 WHERE digest='filler'",
                [fw_core::rag_mrl_funnel::MIN_FUNNEL_ROWS as i64],
            )
            .unwrap();
            conn.execute("DELETE FROM meta WHERE key='model_id'", []).unwrap();
            if let Some(model) = model {
                conn.execute("INSERT INTO meta VALUES('model_id',?)", [model]).unwrap();
            }
            drop(conn);
            let selection = ShardSelection {
                project: Some("orbis"),
                cross_project: false,
                domains: &[Domain::Docs],
            };
            let deadline = Instant::now() + std::time::Duration::from_secs(5);
            let hits =
                search_sharded_until(&root, selection, scope, &row(1.0, 1.0), 3, deadline).unwrap();
            assert_eq!((hits.len(), hits[0].digest.as_str()), (3, "best"));
            let _ = fs::remove_dir_all(&root);
            hits.iter().any(|hit| hit.digest == "tail-only")
        };
        assert!(!finds_tail_match("default", Some(SCREENED)), "prefix screen");
        assert!(finds_tail_match("default", Some("BAAI/bge-small-en-v1.5")), "full scan");
        // The scope is a caller's label. It never stands in for the recorded model.
        assert!(finds_tail_match(SCREENED, Some("synthetic/golden")), "other model recorded");
        assert!(finds_tail_match(SCREENED, None), "no model recorded");
    }
}
