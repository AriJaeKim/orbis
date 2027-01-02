use super::*;
use crate::{
    storage::tests::TempDir,
    threads::{DelegateState, NewDelegate, ThreadStore},
};
use std::{
    fs,
    path::Path,
    time::{Duration, Instant, SystemTime},
};

fn get(svc: &SessionService, path: &str) -> Response {
    const TOKEN: &str = "0123456789abcdef0123456789abcdef";
    let raw = format!(
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\
         Accept-Encoding: gzip\r\n\r\n"
    );
    let empty = json!({});
    route_with_sessions(
        raw.as_bytes(),
        &Snapshot {
            status: &empty.clone().into(),
            providers: &empty,
        },
        Some(svc),
        Some(&BearerToken::new(TOKEN).unwrap()),
        Utc::now(),
    )
}

fn body(svc: &SessionService, path: &str) -> Value {
    let response = get(svc, path);
    assert_eq!(response.status, 200, "{path}");
    if response.header("Content-Encoding") == Some("gzip") {
        return serde_json::from_reader(flate2::read::GzDecoder::new(&response.body[..])).unwrap();
    }
    serde_json::from_slice(&response.body).unwrap()
}

fn ids(rows: &Value) -> Vec<&str> {
    let rows = rows.as_array().unwrap();
    rows.iter().map(|row| row["id"].as_str().unwrap()).collect()
}

fn thread(store: &ThreadStore, id: &str) {
    let row = NewThread {
        id: Some(id.into()),
        title: format!("Thread {id}"),
        provider: "codex".into(),
        model: "test".into(),
        project_id: None,
    };
    store.create_thread(row, Utc::now()).unwrap();
}

/// One finished run with a long summary, then `count` runs of the same shape.
/// Files are copied, not written through the store, to keep the setup short.
fn delegates(store: &ThreadStore, parent: &str, count: usize, running: usize) {
    let new = |id: &str| NewDelegate {
        id: Some(id.into()),
        parent_thread_id: parent.into(),
        provider: "codex".into(),
        model: "test".into(),
        worktree: None,
    };
    let now = "2026-01-01T00:00:00Z".parse().unwrap();
    store.create_delegate(new("run-seed"), now).unwrap();
    let run = fs::read_to_string(store.delegates_dir().join("run-seed.json")).unwrap();
    store.create_delegate(new("done-seed"), now).unwrap();
    store
        .transition_delegate("done-seed", DelegateState::Working, None, now)
        .unwrap();
    let summary = Some("SUMMARY_SENTINEL ".repeat(200));
    store
        .transition_delegate("done-seed", DelegateState::Completed, summary, now)
        .unwrap();
    let done = fs::read_to_string(store.delegates_dir().join("done-seed.json")).unwrap();
    let stamp = store.get_delegate("done-seed").unwrap().updated_at;
    for i in 0..count {
        let (seed, text) = if i < running {
            ("run-seed", &run)
        } else {
            ("done-seed", &done)
        };
        let at = now + chrono::TimeDelta::seconds(i as i64 + 1);
        let id = format!("d{i:05}");
        // Different words per run, so a compressed size is not flattered.
        let words: String = (0..40)
            .map(|n| format!("{:05} ", (i * 40 + n + 1) * 48_271 % 99_991))
            .collect();
        let text = text
            .replacen("SUMMARY_SENTINEL ", &words, 1)
            .replace(seed, &id)
            .replace(&stamp, &at.to_rfc3339());
        fs::write(store.delegates_dir().join(format!("{id}.json")), text).unwrap();
    }
    for seed in ["run-seed", "done-seed"] {
        fs::remove_file(store.delegates_dir().join(format!("{seed}.json"))).unwrap();
    }
}

/// Backdate every file, as in a store that has been idle.
fn settle(dir: &Path) {
    let old = SystemTime::now() - Duration::from_secs(60);
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            settle(&path);
        } else {
            fs::OpenOptions::new()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(old)
                .unwrap();
        }
    }
}

#[test]
fn delegate_list_is_slim_and_pages_through_every_run() {
    let root = TempDir::new("delegate-pages");
    let store = ThreadStore::open(root.path()).unwrap();
    thread(&store, "parent");
    delegates(&store, "parent", 7, 2);
    let svc = SessionService::without_runner(store.clone());

    let first = body(&svc, "/v1/delegates?limit=3");
    assert_eq!(ids(&first["delegates"]), ["d00006", "d00005", "d00004"]);
    assert_eq!(first["total"], 7);
    assert_eq!(first["has_more"], true);
    let row = &first["delegates"][0];
    assert_eq!(row["state"], "completed");
    assert_eq!(row["parent_thread_id"], "parent");
    assert_eq!(row["summary_truncated"], true);
    assert_eq!(row["summary"].as_str().unwrap().chars().count(), 240);
    // The whole text stays on the run and on an explicit full list.
    let whole = body(&svc, "/v1/delegates/d00006");
    assert!(whole["delegate"]["summary"].as_str().unwrap().len() > 3000);
    let full = body(&svc, "/v1/delegates?view=full&limit=3");
    assert_eq!(full["delegates"][0], whole["delegate"]);

    let mut seen = 3;
    let mut page = first;
    while let Some(cursor) = page["next_cursor"].as_str() {
        page = body(&svc, &format!("/v1/delegates?limit=3&cursor={cursor}"));
        seen += page["delegates"].as_array().unwrap().len();
    }
    assert_eq!(seen, 7);
    assert_eq!(page["has_more"], false);
    assert_eq!(ids(&page["delegates"]), ["d00000"]);

    // Update and delete show on the next read.
    let now = Utc::now();
    store
        .transition_delegate("d00000", DelegateState::Working, None, now)
        .unwrap();
    fs::remove_file(store.delegates_dir().join("d00006.json")).unwrap();
    let next = body(&svc, "/v1/delegates");
    assert_eq!(next["total"], 6);
    assert_eq!(ids(&next["delegates"])[..2], ["d00000", "d00005"]);
    assert_eq!(next["delegates"][0]["state"], "working");

    for (query, code) in [
        ("limit=0", "invalid_limit"),
        ("limit=501", "invalid_limit"),
        ("limit=%2B5", "invalid_limit"),
        ("limit=1&limit=2", "duplicate_query_parameter"),
        ("cursor=nope", "invalid_delegate_list_cursor"),
        ("view=all", "invalid_view"),
        ("offset=1", "unknown_query_parameter"),
        ("limit", "invalid_query"),
    ] {
        let response = get(&svc, &format!("/v1/delegates?{query}"));
        assert_eq!(response.status, 400, "{query}");
        assert!(
            String::from_utf8_lossy(&response.body).contains(code),
            "{query}"
        );
    }
}

#[test]
fn thread_returns_counts_with_running_and_newest_subthreads_only() {
    let root = TempDir::new("subthread-pages");
    let store = ThreadStore::open(root.path()).unwrap();
    thread(&store, "parent");
    thread(&store, "idle");
    delegates(&store, "parent", 60, 3);
    let svc = SessionService::without_runner(store);

    let page = body(&svc, "/v1/threads/parent");
    assert_eq!(page["subthread_total"], 60);
    assert_eq!(page["subthread_running"], 3);
    let rows = ids(&page["delegates"]);
    // All three running ones, though they are the oldest, and the newest 20.
    assert_eq!(rows.len(), 23);
    assert_eq!(rows[..4], ["d00002", "d00001", "d00000", "d00059"]);
    assert_eq!(page["subthreads_has_more"], true);

    let mut seen: Vec<String> = rows.into_iter().map(String::from).collect();
    let mut next = page["subthreads_next_cursor"].as_str().map(String::from);
    while let Some(cursor) = next {
        let path =
            format!("/v1/threads/parent?preview=1&subthreads_limit=15&subthreads_cursor={cursor}");
        let older = body(&svc, &path);
        assert_eq!(older["subthread_total"], 60);
        seen.extend(ids(&older["delegates"]).into_iter().map(String::from));
        next = older["subthreads_next_cursor"].as_str().map(String::from);
    }
    assert_eq!(seen.len(), 60);
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen.len(), 60);

    let list = body(&svc, "/v1/threads");
    let row = |id: &str| {
        let rows = list["threads"].as_array().unwrap();
        rows.iter().find(|row| row["id"] == id).unwrap().clone()
    };
    assert_eq!(row("parent")["subthread_total"], 60);
    assert_eq!(row("parent")["subthread_running"], 3);
    assert_eq!(row("idle")["subthread_total"], 0);
    assert!(row("parent").get("delegates").is_none());

    for (query, code) in [
        ("subthreads_limit=0", "invalid_subthreads_limit"),
        ("subthreads_limit=101", "invalid_subthreads_limit"),
        ("subthreads_cursor=nope", "invalid_subthreads_cursor"),
        (
            "subthreads_limit=5&include_delegates=0",
            "invalid_query_parameter",
        ),
    ] {
        let response = get(&svc, &format!("/v1/threads/parent?{query}"));
        assert_eq!(response.status, 400, "{query}");
        assert!(
            String::from_utf8_lossy(&response.body).contains(code),
            "{query}"
        );
    }
}

/// Microbenchmark. `ORBIS_BENCH_DELEGATES=9333` measures the reported store size.
#[test]
fn lists_stay_fast_and_small_with_hundreds_of_threads() {
    const THREADS: usize = 600;
    let count = std::env::var("ORBIS_BENCH_DELEGATES")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(1000);
    let root = TempDir::new("list-bench");
    let store = ThreadStore::open(root.path()).unwrap();
    // One real thread with a 48 KiB message, then copies of its files.
    let seed = NewThread {
        id: Some("seed-thread".into()),
        title: "Synthetic".into(),
        provider: "codex".into(),
        model: "test".into(),
        project_id: None,
    };
    let text = "BODY_SENTINEL ".repeat(3500);
    store
        .create_thread_with_user_message(seed, &text, false, Utc::now())
        .unwrap();
    let dir = root.path().join("sessions/threads");
    let record = fs::read_to_string(dir.join("seed-thread.json")).unwrap();
    let log = fs::read(dir.join("seed-thread.messages.jsonl")).unwrap();
    for i in 1..THREADS {
        let id = format!("bench-{i:04}");
        fs::write(
            dir.join(format!("{id}.json")),
            record.replace("seed-thread", &id),
        )
        .unwrap();
        fs::write(dir.join(format!("{id}.messages.jsonl")), &log).unwrap();
    }
    // Open the service first. Startup recovery would otherwise announce every
    // synthetic run as a new completion; live runs were announced long ago.
    let svc = SessionService::without_runner(store.clone());
    delegates(&store, "seed-thread", count, 12);
    get(&svc, "/v1/threads");
    settle(&root.path().join("sessions"));

    let mut timings = Vec::new();
    for path in [
        "/v1/threads",
        "/v1/threads?view=summary&limit=40",
        "/v1/delegates",
        "/v1/threads/seed-thread?preview=1&subthreads_limit=20",
    ] {
        let started = Instant::now();
        let response = get(&svc, path);
        let cold = started.elapsed();
        assert_eq!(response.status, 200, "{path}");
        let mut samples: Vec<_> = (0..25)
            .map(|_| {
                let started = Instant::now();
                assert_eq!(get(&svc, path).status, 200);
                started.elapsed()
            })
            .collect();
        samples.sort_unstable();
        eprintln!(
            "{path}: first {cold:?}, best {:?}, median {:?}, {} bytes gzip",
            samples[0],
            samples[12],
            response.body.len()
        );
        assert!(
            response.body.len() < 25 * 1024,
            "{path}: {}",
            response.body.len()
        );
        timings.push((path, samples));
        assert!(!String::from_utf8_lossy(&response.body).contains("BODY_SENTINEL"));
    }
    let started = Instant::now();
    let full = get(&svc, "/v1/threads?view=full");
    let full_time = started.elapsed();
    eprintln!("view=full: {full_time:?}, {} bytes gzip", full.body.len());
    // The best sample ignores other load on the machine. Work that grows with
    // message or summary bytes would raise every sample towards `view=full`,
    // which is timed here so that slow builds and busy machines scale both.
    let bound = Duration::from_millis(25).max(full_time / 10);
    for (path, samples) in timings {
        assert!(samples[0] < bound, "{path}: {bound:?} {samples:?}");
    }
    // Every thread, Main Console and the newest 100 delegate links.
    assert_eq!(body(&svc, "/v1/threads")["total"], THREADS + 1 + 100);
}
