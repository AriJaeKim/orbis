use super::*;
use crate::PromptCacheSummary;
use crate::ledger::read_ledger_file;
use fw_core::turn_meter::prompt_cache::LARGE_PROMPT_TOKENS as LARGE;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "fw-meters-scan-cache-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn claude(n: u64) -> Value {
    json!({
        "type":"assistant","requestId":format!("req-{n}"),"timestamp":"2026-12-05T00:00:01Z",
        "message":{"id":format!("msg-{n}"),"model":"claude-model",
            "usage":{"input_tokens":n,"output_tokens":1}}
    })
}

fn usage(tokens: u64) -> Value {
    json!({
        "input_tokens":tokens,"cached_input_tokens":0,"cache_write_input_tokens":0,
        "output_tokens":0,"reasoning_output_tokens":0,"total_tokens":tokens
    })
}

fn codex_response(id: &str, tokens: u64) -> Value {
    json!({
        "timestamp":"2026-12-05T00:00:01Z","type":"token_usage_record",
        "payload":{"thread_id":"thread-1","response_id":id,"model":"model-a","usage":usage(tokens)}
    })
}

fn codex_legacy(last: u64, total: u64) -> Value {
    json!({
        "timestamp":"2026-12-05T00:00:02Z","type":"event_msg",
        "payload":{"type":"token_count","info":{
            "last_token_usage":usage(last),"total_token_usage":usage(total)}}
    })
}

fn lines(rows: &[Value]) -> String {
    rows.iter().map(|row| format!("{row}\n")).collect()
}

fn append(path: &Path, text: &str) {
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(text.as_bytes()).unwrap();
}

fn full(path: &Path, format: LedgerFormat) -> Ledger {
    read_ledger_file(path, format).unwrap()
}

fn fresh(path: &Path, format: LedgerFormat) -> IncrementalScan {
    ScanCache::new().scan_file(path, format).unwrap()
}

/// The incremental byte count excludes reads that validate the cache.
#[test]
fn append_only_resume_reads_only_appended_bytes_and_matches_full_rescan() {
    let dir = TempDir::new();
    let path = dir.path("t.jsonl");
    let first = lines(&[claude(1), claude(2), claude(3)]);
    std::fs::write(&path, &first).unwrap();

    let mut cache = ScanCache::new();
    let scan = cache.scan_file(&path, LedgerFormat::Claude).unwrap();
    assert_eq!(scan.resumed_from, 0);
    assert_eq!(scan.bytes_read, first.len() as u64);
    assert_eq!(scan.ledger, full(&path, LedgerFormat::Claude));

    let more = lines(&[claude(4), claude(5)]);
    append(&path, &more);
    let scan = cache.scan_file(&path, LedgerFormat::Claude).unwrap();
    assert_eq!(scan.resumed_from, first.len() as u64);
    assert_eq!(scan.bytes_read, more.len() as u64);
    assert_eq!(scan.ledger, full(&path, LedgerFormat::Claude));
    assert_eq!(scan.ledger, fresh(&path, LedgerFormat::Claude).ledger);
    assert_eq!(scan.ledger.tokens().total(), Some(1 + 2 + 3 + 4 + 5 + 5));

    let idle = cache.scan_file(&path, LedgerFormat::Claude).unwrap();
    assert_eq!(idle.bytes_read, 0);
    assert_eq!(idle.ledger, scan.ledger);
}

#[test]
fn codex_pending_state_survives_resume_through_a_saved_cache() {
    let dir = TempDir::new();
    let path = dir.path("rollout.jsonl");
    let cache_path = dir.path(SCAN_CACHE_FILE_NAME);
    std::fs::write(
        &path,
        lines(&[
            json!({"type":"turn_context","payload":{"model":"requested"}}),
            codex_response("response-1", 100),
        ]),
    )
    .unwrap();
    let mut cache = ScanCache::load(&cache_path);
    assert_eq!(cache.load_status(), CacheLoad::Missing);
    cache.scan_file(&path, LedgerFormat::Codex).unwrap();
    cache.save(&cache_path).unwrap();

    // The legacy count pairs with a response read before the boundary.
    append(
        &path,
        &lines(&[
            codex_legacy(100, 100),
            codex_response("response-2", 40),
            codex_legacy(40, 140),
            codex_legacy(7, 147),
        ]),
    );
    let mut cache = ScanCache::load(&cache_path);
    assert_eq!(cache.load_status(), CacheLoad::Loaded { dropped: 0 });
    let scan = cache.scan_file(&path, LedgerFormat::Codex).unwrap();
    assert!(scan.resumed_from > 0);
    let expected = full(&path, LedgerFormat::Codex);
    assert_eq!(scan.ledger, expected);
    assert_eq!(expected.tokens().total(), Some(147));
}

#[test]
fn prompt_evidence_matches_full_scan_at_every_saved_boundary() {
    let dir = TempDir::new();
    let path = dir.path("rollout.jsonl");
    let cache_path = dir.path(SCAN_CACHE_FILE_NAME);
    let mut warm = codex_response("warm", LARGE);
    warm["payload"]["usage"]["cached_input_tokens"] = json!(LARGE);
    let cold = codex_response("cold", LARGE);
    let mut unknown = codex_response("unknown", LARGE);
    unknown["payload"]["usage"]
        .as_object_mut()
        .unwrap()
        .remove("cached_input_tokens");
    let streamed = |id, cached| {
        let mut row = claude(id);
        row["message"]["usage"] = json!({"input_tokens":LARGE,"output_tokens":1,
            "cache_read_input_tokens":cached,"cache_creation_input_tokens":0});
        row
    };
    let expected = Some(PromptCacheSummary {
        repeated_misses: 1,
        possible_invalidations: 1,
    });
    for (format, rows) in [
        (
            LedgerFormat::Codex,
            vec![
                warm.clone(),
                cold.clone(),
                cold,
                codex_legacy(LARGE, LARGE * 2),
                json!({"type":"compacted"}),
                codex_response("next", LARGE),
                unknown,
                codex_response("a", LARGE),
                codex_response("b", LARGE),
            ],
        ),
        (
            LedgerFormat::Codex,
            vec![
                json!({"type":"turn_context","payload":{"model":"m"}}),
                codex_legacy(LARGE, LARGE),
                codex_legacy(LARGE, LARGE),
                codex_legacy(LARGE, LARGE * 2),
                json!({"type":"compacted"}),
                warm,
                codex_response("last", LARGE),
            ],
        ),
        (
            LedgerFormat::Claude,
            vec![
                streamed(1, 0),
                streamed(2, 0),
                streamed(1, LARGE),
                json!({"type":"system","subtype":"compact_boundary"}),
                streamed(3, 0),
                streamed(4, 0),
            ],
        ),
    ] {
        let mut cache = ScanCache::new();
        std::fs::write(&path, "").unwrap();
        let mut offset = 0;
        for row in rows {
            let body = lines(&[row]);
            append(&path, &body);
            let scan = cache.scan_file(&path, format).unwrap();
            assert_eq!(scan.resumed_from, offset);
            assert_eq!(scan.ledger, full(&path, format));
            offset += body.len() as u64;
            cache.save(&cache_path).unwrap();
            cache = ScanCache::load(&cache_path);
            assert_eq!(cache.load_status(), CacheLoad::Loaded { dropped: 0 });
        }
        assert_eq!(
            cache
                .scan_file(&path, format)
                .unwrap()
                .ledger
                .prompt_cache(),
            expected
        );
    }
}

#[test]
fn truncation_triggers_a_full_rescan() {
    let dir = TempDir::new();
    let path = dir.path("t.jsonl");
    std::fs::write(&path, lines(&[claude(1), claude(2), claude(3)])).unwrap();
    let mut cache = ScanCache::new();
    cache.scan_file(&path, LedgerFormat::Claude).unwrap();

    std::fs::write(&path, lines(&[claude(1)])).unwrap();
    let scan = cache.scan_file(&path, LedgerFormat::Claude).unwrap();
    assert_eq!(scan.resumed_from, 0);
    assert_eq!(scan.ledger, full(&path, LedgerFormat::Claude));
    assert_eq!(scan.ledger.tokens().total(), Some(2));
}

#[test]
fn truncate_and_regrow_with_identical_guard_windows_discards_stale_usage() {
    let dir = TempDir::new();
    let path = dir.path("rollout.jsonl");
    let padding = format!("{}\n", " ".repeat(GUARD_BYTES as usize));
    let transcript = |tokens| {
        let row = codex_response("middle", tokens);
        format!("{padding}{row}\n{padding}")
    };
    std::fs::write(&path, transcript(100)).unwrap();
    let mut cache = ScanCache::new();
    cache.scan_file(&path, LedgerFormat::Codex).unwrap();
    cache.save_dir(&dir.0).unwrap();

    // Reuse the same file and preserve the bytes at both ends of the old offset.
    std::fs::write(&path, transcript(900)).unwrap();
    append(&path, &lines(&[codex_response("new", 20)]));
    let mut cache = ScanCache::load_dir(&dir.0);
    assert_eq!(cache.load_status(), CacheLoad::Loaded { dropped: 0 });
    let scan = cache.scan_file(&path, LedgerFormat::Codex).unwrap();
    assert_eq!(scan.ledger.tokens().total(), Some(920));
    assert_eq!(scan.ledger, full(&path, LedgerFormat::Codex));
    assert_eq!(scan.resumed_from, 0);
    let idle = cache.scan_file(&path, LedgerFormat::Codex).unwrap();
    assert_eq!(idle.bytes_read, 0);
    assert_eq!(idle.ledger, scan.ledger);
}

#[test]
fn same_length_rewrite_of_the_prefix_triggers_a_full_rescan() {
    let dir = TempDir::new();
    let path = dir.path("t.jsonl");
    std::fs::write(&path, lines(&[claude(1), claude(2)])).unwrap();
    let mut cache = ScanCache::new();
    cache.scan_file(&path, LedgerFormat::Claude).unwrap();

    // Same byte length, different counts, then an append.
    std::fs::write(&path, lines(&[claude(8), claude(9), claude(3)])).unwrap();
    let scan = cache.scan_file(&path, LedgerFormat::Claude).unwrap();
    assert_eq!(scan.resumed_from, 0);
    assert_eq!(scan.ledger, full(&path, LedgerFormat::Claude));
    assert_eq!(scan.ledger.tokens().total(), Some(8 + 9 + 3 + 3));
}

#[test]
fn rewrite_past_the_prefix_guard_is_caught_by_the_tail_guard() {
    let dir = TempDir::new();
    let path = dir.path("t.jsonl");
    let rows: Vec<Value> = (10..80).map(claude).collect();
    let original = lines(&rows);
    assert!(original.len() as u64 > 2 * GUARD_BYTES);
    std::fs::write(&path, &original).unwrap();
    let mut cache = ScanCache::new();
    cache.scan_file(&path, LedgerFormat::Claude).unwrap();

    let edited = original.replace("\"input_tokens\":79", "\"input_tokens\":99");
    assert_eq!(edited.len(), original.len());
    std::fs::write(&path, edited).unwrap();
    let scan = cache.scan_file(&path, LedgerFormat::Claude).unwrap();
    assert_eq!(scan.resumed_from, 0);
    assert_eq!(scan.ledger, full(&path, LedgerFormat::Claude));
}

#[test]
fn rotation_to_a_new_file_triggers_a_full_rescan() {
    let dir = TempDir::new();
    let path = dir.path("t.jsonl");
    std::fs::write(&path, lines(&[claude(1), claude(2)])).unwrap();
    let mut cache = ScanCache::new();
    cache.scan_file(&path, LedgerFormat::Claude).unwrap();

    std::fs::rename(&path, dir.path("t.jsonl.1")).unwrap();
    std::fs::write(&path, lines(&[claude(5), claude(6), claude(7)])).unwrap();
    let scan = cache.scan_file(&path, LedgerFormat::Claude).unwrap();
    assert_eq!(scan.resumed_from, 0);
    assert_eq!(scan.ledger.tokens().total(), Some(5 + 6 + 7 + 3));
}

#[test]
fn unterminated_trailing_line_is_held_back_until_its_newline_arrives() {
    let dir = TempDir::new();
    let path = dir.path("t.jsonl");
    let head = lines(&[claude(1), claude(2)]);
    let third = claude(3).to_string();
    let (part_a, part_b) = third.split_at(third.len() / 2);
    std::fs::write(&path, format!("{head}{part_a}")).unwrap();

    let mut cache = ScanCache::new();
    let scan = cache.scan_file(&path, LedgerFormat::Claude).unwrap();
    assert_eq!(scan.ledger.entries().len(), 2);
    assert_eq!(scan.pending_tail_bytes, part_a.len() as u64);

    // Still unterminated: the offset stays at the last newline.
    append(&path, part_b);
    let scan = cache.scan_file(&path, LedgerFormat::Claude).unwrap();
    assert_eq!(scan.resumed_from, head.len() as u64);
    assert_eq!(scan.ledger.entries().len(), 2);
    assert_eq!(scan.pending_tail_bytes, third.len() as u64);

    append(&path, "\n");
    let scan = cache.scan_file(&path, LedgerFormat::Claude).unwrap();
    assert_eq!(scan.resumed_from, head.len() as u64);
    assert_eq!(scan.pending_tail_bytes, 0);
    assert_eq!(scan.ledger, full(&path, LedgerFormat::Claude));
    assert_eq!(scan.ledger.entries().len(), 3);
}

#[test]
fn corrupt_or_wrong_version_cache_falls_back_to_full_rescan() {
    let dir = TempDir::new();
    let path = dir.path("t.jsonl");
    let cache_path = dir.path(SCAN_CACHE_FILE_NAME);
    std::fs::write(&path, lines(&[claude(1), claude(2)])).unwrap();
    let expected = full(&path, LedgerFormat::Claude);

    for contents in [
        "{not json".to_owned(),
        String::new(),
        json!({"version":SCAN_CACHE_VERSION + 1,"files":[]}).to_string(),
        json!({"version":SCAN_CACHE_VERSION,"files":"nope"}).to_string(),
    ] {
        std::fs::write(&cache_path, contents).unwrap();
        let mut cache = ScanCache::load(&cache_path);
        assert_eq!(cache.load_status(), CacheLoad::Discarded);
        assert!(cache.is_empty());
        let scan = cache.scan_file(&path, LedgerFormat::Claude).unwrap();
        assert_eq!(scan.resumed_from, 0);
        assert_eq!(scan.ledger, expected);
    }
}

#[test]
fn tampered_entries_are_dropped_individually_and_rescanned() {
    let dir = TempDir::new();
    let path = dir.path("t.jsonl");
    let cache_path = dir.path(SCAN_CACHE_FILE_NAME);
    std::fs::write(&path, lines(&[claude(1), claude(2)])).unwrap();
    let mut cache = ScanCache::new();
    cache.scan_file(&path, LedgerFormat::Claude).unwrap();
    cache.save(&cache_path).unwrap();
    let saved: Value = serde_json::from_slice(&std::fs::read(&cache_path).unwrap()).unwrap();

    let tamper: [fn(&mut Value); 7] = [
        |entry| {
            entry["state"].as_object_mut().unwrap().remove("evidence");
        },
        |entry| entry["state"]["evidence"]["samples"] = json!([]),
        |entry| entry["prefix_sha256"] = json!("zz"),
        |entry| entry["consumed_sha256"] = json!(""),
        |entry| entry["state"]["entries"][0]["model"] = json!("bad model!"),
        |entry| entry["state"]["identities"][0][2] = json!(42),
        |entry| entry["state"]["entries"][0]["tokens"]["input"] = json!(u64::MAX),
    ];
    for edit in tamper {
        let mut document = saved.clone();
        edit(&mut document["files"][0]);
        std::fs::write(&cache_path, document.to_string()).unwrap();
        let mut cache = ScanCache::load(&cache_path);
        assert_eq!(cache.load_status(), CacheLoad::Loaded { dropped: 1 });
        let scan = cache.scan_file(&path, LedgerFormat::Claude).unwrap();
        assert_eq!(scan.resumed_from, 0);
        assert_eq!(scan.ledger, full(&path, LedgerFormat::Claude));
    }
}

#[test]
fn save_is_atomic_and_round_trips_through_the_versioned_file_name() {
    let dir = TempDir::new();
    let a = dir.path("a.jsonl");
    let b = dir.path("b.jsonl");
    std::fs::write(&a, lines(&[claude(1)])).unwrap();
    std::fs::write(&b, lines(&[claude(2)])).unwrap();
    let mut cache = ScanCache::new();
    cache.scan_file(&a, LedgerFormat::Claude).unwrap();
    cache.scan_file(&b, LedgerFormat::Claude).unwrap();
    cache.save_dir(&dir.0).unwrap();
    cache.save_dir(&dir.0).unwrap();

    let names: Vec<String> = std::fs::read_dir(&dir.0)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert!(names.contains(&SCAN_CACHE_FILE_NAME.to_owned()));
    assert!(
        !names.iter().any(|name| name.contains(".tmp-")),
        "{names:?}"
    );

    let loaded = ScanCache::load_dir(&dir.0);
    assert_eq!(loaded.load_status(), CacheLoad::Loaded { dropped: 0 });
    assert_eq!(loaded.len(), 2);
}

#[test]
fn scan_errors_drop_cached_state_and_formats_are_cached_separately() {
    let dir = TempDir::new();
    let path = dir.path("t.jsonl");
    std::fs::write(&path, lines(&[claude(1)])).unwrap();
    let mut cache = ScanCache::new();
    cache.scan_file(&path, LedgerFormat::Claude).unwrap();
    cache.scan_file(&path, LedgerFormat::Codex).unwrap();
    assert_eq!(cache.len(), 2);

    append(&path, "{broken\n");
    assert_eq!(
        cache.scan_file(&path, LedgerFormat::Claude),
        Err(LedgerError::InvalidRecord)
    );
    assert_eq!(cache.len(), 1);
    cache.forget(&path, LedgerFormat::Codex);
    assert!(cache.is_empty());
    assert_eq!(
        cache.scan_file(&dir.path("missing.jsonl"), LedgerFormat::Claude),
        Err(LedgerError::Unavailable)
    );
}

#[test]
fn leading_bom_is_stripped_only_at_byte_zero() {
    let dir = TempDir::new();
    let path = dir.path("t.jsonl");
    std::fs::write(&path, format!("\u{feff}{}", lines(&[claude(1)]))).unwrap();
    let mut cache = ScanCache::new();
    let scan = cache.scan_file(&path, LedgerFormat::Claude).unwrap();
    assert_eq!(scan.ledger, full(&path, LedgerFormat::Claude));
    append(&path, &lines(&[claude(2)]));
    let scan = cache.scan_file(&path, LedgerFormat::Claude).unwrap();
    assert!(scan.resumed_from > 0);
    assert_eq!(scan.ledger, full(&path, LedgerFormat::Claude));
}

#[test]
fn guard_windows_track_the_first_and_last_guard_bytes() {
    let data: Vec<u8> = (0..3 * GUARD_BYTES as usize + 17)
        .map(|i| (i % 251) as u8)
        .collect();
    let limit = GUARD_BYTES as usize;
    for chunk in [1, 7, 100, limit - 1, limit, limit + 3, data.len()] {
        let mut windows = GuardWindows::default();
        for part in data.chunks(chunk) {
            windows.push(part);
        }
        assert_eq!(windows.prefix, data[..limit]);
        assert_eq!(windows.tail_window(), &data[data.len() - limit..]);
        assert!(windows.tail.len() <= TAIL_BUFFER_MAX_BYTES);
    }
}

/// Record sizes the tail compaction must handle: short records that append,
/// one exactly a window long, and large records that replace the tail.
const SHORT_RECORD_BYTES: [usize; 2] = [80, 256];
const LARGE_RECORD_BYTES: [usize; 3] = [TAIL_HASH_WINDOW_BYTES, TAIL_HASH_WINDOW_BYTES + 1, 5000];

/// A skippable Claude row of exactly `bytes` bytes, newline included.
fn padded(bytes: usize, id: usize) -> String {
    let head = format!("{{\"type\":\"user\",\"id\":{id},\"pad\":\"");
    let tail = "\"}\n";
    let pad = bytes
        .checked_sub(head.len() + tail.len())
        .expect("record too short for its header");
    format!("{head}{}{tail}", "x".repeat(pad))
}

/// Padded rows of `record_bytes` interleaved with real usage rows, so the
/// ledger stays non-trivial, until the text passes `min_bytes`.
fn padded_lines(record_bytes: usize, first_id: usize, min_bytes: usize) -> String {
    let mut text = String::new();
    let mut id = first_id;
    while text.len() < min_bytes {
        text.push_str(&padded(record_bytes, id));
        text.push_str(&format!("{}\n", claude(id as u64)));
        id += 1;
    }
    text
}

fn cached(cache: &ScanCache, path: &Path) -> CachedFile {
    cache.files[&(path.to_path_buf(), LedgerFormat::Claude)].clone()
}

/// The cached tail guard must equal the hash of the window that ends at the
/// cached offset on disk, which is what the next resume recomputes.
fn assert_tail_guard_matches_disk(cache: &ScanCache, path: &Path) {
    let entry = cached(cache, path);
    let bytes = std::fs::read(path).unwrap();
    let end = entry.offset as usize;
    let window = &bytes[end.saturating_sub(TAIL_HASH_WINDOW_BYTES)..end];
    assert_eq!(entry.consumed_sha256, sha256_hex(&bytes[..end]));
    assert_eq!(entry.tail_sha256, sha256_hex(window));
    assert_eq!(
        entry.prefix_sha256,
        sha256_hex(&bytes[..end.min(TAIL_HASH_WINDOW_BYTES)])
    );
}

#[test]
fn compacted_tail_window_matches_a_naive_window_for_every_record_mix() {
    let sizes: Vec<usize> = SHORT_RECORD_BYTES
        .into_iter()
        .chain(LARGE_RECORD_BYTES)
        .collect();
    // Each size alone, then short and large records interleaved both ways.
    let mut mixes: Vec<Vec<usize>> = sizes.iter().map(|&size| vec![size]).collect();
    mixes.push(sizes.clone());
    mixes.push(sizes.iter().rev().copied().collect());
    for mix in mixes {
        let mut windows = GuardWindows::default();
        let mut consumed = Vec::new();
        for (step, &size) in mix
            .iter()
            .cycle()
            .take(6 * TAIL_BUFFER_MAX_BYTES / 80)
            .enumerate()
        {
            let record = padded(size, step);
            windows.push(record.as_bytes());
            consumed.extend_from_slice(record.as_bytes());
            let end = consumed.len();
            assert_eq!(
                windows.tail_window(),
                &consumed[end.saturating_sub(TAIL_HASH_WINDOW_BYTES)..]
            );
            assert_eq!(windows.prefix, consumed[..end.min(TAIL_HASH_WINDOW_BYTES)]);
            assert!(
                windows.tail.len() <= TAIL_BUFFER_MAX_BYTES,
                "mix {mix:?} step {step}"
            );
            if size >= TAIL_HASH_WINDOW_BYTES {
                assert_eq!(windows.tail.len(), TAIL_HASH_WINDOW_BYTES);
            }
        }
    }
}

#[test]
fn resume_across_tail_compaction_matches_a_full_rescan_for_each_record_size() {
    for size in SHORT_RECORD_BYTES.into_iter().chain(LARGE_RECORD_BYTES) {
        let dir = TempDir::new();
        let path = dir.path("t.jsonl");
        // Past several buffer caps so compaction runs more than once per scan.
        let first = padded_lines(size, 0, 3 * TAIL_BUFFER_MAX_BYTES);
        std::fs::write(&path, &first).unwrap();
        let mut cache = ScanCache::new();
        let scan = cache.scan_file(&path, LedgerFormat::Claude).unwrap();
        assert_eq!(scan.ledger, full(&path, LedgerFormat::Claude));
        assert_tail_guard_matches_disk(&cache, &path);

        let more = padded_lines(size, 1_000, TAIL_BUFFER_MAX_BYTES + 1);
        append(&path, &more);
        let scan = cache.scan_file(&path, LedgerFormat::Claude).unwrap();
        assert_eq!(scan.resumed_from, first.len() as u64, "size {size}");
        assert_eq!(scan.bytes_read, more.len() as u64);
        assert_eq!(scan.ledger, full(&path, LedgerFormat::Claude));
        assert_eq!(scan.ledger, fresh(&path, LedgerFormat::Claude).ledger);
        assert_tail_guard_matches_disk(&cache, &path);

        // A cache saved after compaction still resumes from a fresh process.
        cache.save_dir(&dir.0).unwrap();
        let mut reloaded = ScanCache::load_dir(&dir.0);
        let idle = reloaded.scan_file(&path, LedgerFormat::Claude).unwrap();
        assert_eq!(idle.resumed_from, (first.len() + more.len()) as u64);
        assert_eq!(idle.bytes_read, 0);
        assert_eq!(idle.ledger, scan.ledger);
    }
}

#[test]
fn rewrite_inside_the_compacted_tail_window_triggers_a_full_rescan() {
    for size in SHORT_RECORD_BYTES.into_iter().chain(LARGE_RECORD_BYTES) {
        let dir = TempDir::new();
        let path = dir.path("t.jsonl");
        let original = padded_lines(size, 0, 3 * TAIL_BUFFER_MAX_BYTES);
        std::fs::write(&path, &original).unwrap();
        let mut cache = ScanCache::new();
        cache.scan_file(&path, LedgerFormat::Claude).unwrap();

        // Same length, one byte changed in the newest window, past the prefix.
        let mut edited = original.clone().into_bytes();
        let at = edited.len() - TAIL_HASH_WINDOW_BYTES / 2;
        assert!(at > TAIL_HASH_WINDOW_BYTES);
        let target = at + edited[at..].iter().position(|&b| b == b'x').unwrap();
        assert!(
            edited.len() - target <= TAIL_HASH_WINDOW_BYTES,
            "size {size}"
        );
        edited[target] = b'y';
        std::fs::write(&path, &edited).unwrap();
        let scan = cache.scan_file(&path, LedgerFormat::Claude).unwrap();
        assert_eq!(scan.resumed_from, 0, "size {size}");
        assert_eq!(scan.ledger, full(&path, LedgerFormat::Claude));
    }
}

#[test]
fn partial_line_after_tail_compaction_is_held_back_until_its_newline() {
    for size in SHORT_RECORD_BYTES.into_iter().chain(LARGE_RECORD_BYTES) {
        let dir = TempDir::new();
        let path = dir.path("t.jsonl");
        let head = padded_lines(size, 0, 3 * TAIL_BUFFER_MAX_BYTES);
        let next = padded(size, 9_999);
        let (part_a, part_b) = next.split_at(next.len() / 2);
        std::fs::write(&path, format!("{head}{part_a}")).unwrap();

        let mut cache = ScanCache::new();
        let scan = cache.scan_file(&path, LedgerFormat::Claude).unwrap();
        assert_eq!(scan.pending_tail_bytes, part_a.len() as u64);
        assert_eq!(cached(&cache, &path).offset, head.len() as u64);
        assert_tail_guard_matches_disk(&cache, &path);

        append(&path, part_b);
        let scan = cache.scan_file(&path, LedgerFormat::Claude).unwrap();
        assert_eq!(scan.resumed_from, head.len() as u64, "size {size}");
        assert_eq!(scan.pending_tail_bytes, 0);
        assert_eq!(scan.ledger, full(&path, LedgerFormat::Claude));
        assert_tail_guard_matches_disk(&cache, &path);
    }
}

#[test]
fn stale_writer_preserves_newer_envelope_at_the_same_path() {
    let dir = TempDir::new();
    let path = dir.path(SCAN_CACHE_FILE_NAME);
    let stale = ScanCache::load_dir(&dir.0);
    let future = json!({"version": SCAN_CACHE_VERSION + 1, "history": ["retained"]}).to_string();
    std::fs::write(&path, &future).unwrap();

    assert_eq!(
        stale.save_dir(&dir.0).unwrap_err().kind(),
        io::ErrorKind::Unsupported
    );
    assert_eq!(std::fs::read(&path).unwrap(), future.as_bytes());
}

#[test]
fn versioned_cache_files_can_coexist() {
    let dir = TempDir::new();
    let newer_path = dir.path(&format!(
        "usage-scan-cache-v{}.json",
        SCAN_CACHE_VERSION + 1
    ));
    let future = json!({"version": SCAN_CACHE_VERSION + 1}).to_string();
    std::fs::write(&newer_path, &future).unwrap();
    ScanCache::new().save_dir(&dir.0).unwrap();

    assert_eq!(std::fs::read(newer_path).unwrap(), future.as_bytes());
    assert_eq!(
        ScanCache::load_dir(&dir.0).load_status(),
        CacheLoad::Loaded { dropped: 0 }
    );
}

#[test]
fn streaming_cache_enforces_size_and_trailing_data_on_load_and_save() {
    let tmp = TempDir::new();
    let path = tmp.path("cache.json");
    let mut json = vec![b' '; 2 << 20];
    json.extend_from_slice(br#"{"version":2,"files":[]}"#);
    std::fs::write(&path, &json).unwrap();
    assert_eq!(ScanCache::load(&path).load_status(), CacheLoad::Loaded { dropped: 0 });
    append(&path, "x");
    assert_eq!(ScanCache::load(&path).load_status(), CacheLoad::Discarded);
    File::options().write(true).open(&path).unwrap().set_len(MAX_CACHE_BYTES + 1).unwrap();
    assert_eq!(ScanCache::load(&path).load_status(), CacheLoad::Discarded);
    assert_eq!(ScanCache::new().save(&path).unwrap_err().kind(), io::ErrorKind::InvalidData);
}
