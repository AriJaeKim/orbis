//! Run with cargo bench -p fw-meters --bench transcript_reader -- --quick.
//! Times incremental transcript scans through the public `ScanCache` API.
//! Fixtures are synthetic JSONL files written once per record size; only the
//! scans are timed.
#![forbid(unsafe_code)]

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use fw_meters::LedgerFormat;
use fw_meters::transcript_reader::ScanCache;
use std::hint::black_box;
use std::path::{Path, PathBuf};

const KIB: usize = 1024;
const MIB: usize = KIB * KIB;
/// Transcript size scanned per iteration.
const TRANSCRIPT_BYTES: usize = MIB;
/// Short records exercise tail compaction; 4096 B replaces the whole tail.
const RECORD_BYTES: [usize; 3] = [80, 256, 4 * KIB];
/// One real usage row per this many padded rows, so the ledger is not empty.
const USAGE_ROW_EVERY: usize = 64;

/// A Claude user row of exactly `bytes` bytes, newline included. The ledger
/// reader skips these without a JSON parse, as it does most transcript lines.
fn padded(bytes: usize, id: usize) -> String {
    let head = format!("{{\"type\":\"user\",\"id\":{id},\"pad\":\"");
    let tail = "\"}\n";
    let pad = bytes
        .checked_sub(head.len() + tail.len())
        .expect("record too short for its header");
    format!("{head}{}{tail}", "x".repeat(pad))
}

fn usage_row(id: usize) -> String {
    format!(
        concat!(
            r#"{{"type":"assistant","requestId":"req-{id}","timestamp":"2026-12-05T00:00:01Z","#,
            r#""message":{{"id":"msg-{id}","model":"claude-model","#,
            r#""usage":{{"input_tokens":{id},"output_tokens":1}}}}}}"#,
            "\n"
        ),
        id = id
    )
}

fn transcript(record_bytes: usize) -> String {
    let mut text = String::with_capacity(TRANSCRIPT_BYTES + record_bytes);
    let mut id = 0;
    while text.len() < TRANSCRIPT_BYTES {
        if id % USAGE_ROW_EVERY == 0 {
            text.push_str(&usage_row(id));
        } else {
            text.push_str(&padded(record_bytes, id));
        }
        id += 1;
    }
    text
}

/// Removes the fixture directory even if a benchmark panics.
struct Fixtures(PathBuf);

impl Fixtures {
    fn new() -> Self {
        let dir =
            std::env::temp_dir().join(format!("fw-meters-transcript-bench-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn write(&self, record_bytes: usize) -> (PathBuf, usize) {
        let path = self.0.join(format!("records-{record_bytes}.jsonl"));
        let text = transcript(record_bytes);
        std::fs::write(&path, &text).unwrap();
        (path, text.len())
    }
}

impl Drop for Fixtures {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn full_scan(path: &Path) -> u64 {
    let scan = ScanCache::new()
        .scan_file(path, LedgerFormat::Claude)
        .unwrap();
    scan.bytes_read
}

fn transcript_reader(c: &mut Criterion) {
    let fixtures = Fixtures::new();
    let mut group = c.benchmark_group("transcript_reader");
    for record_bytes in RECORD_BYTES {
        let (path, bytes) = fixtures.write(record_bytes);
        assert_eq!(full_scan(&path), bytes as u64);

        // Cold scan from byte 0: line split, skip filter, and guard windows.
        group.throughput(Throughput::Bytes(bytes as u64));
        group.bench_function(BenchmarkId::new("full_scan", record_bytes), |b| {
            b.iter(|| full_scan(black_box(&path)))
        });

        // Idle resume: identity check plus both guard hashes, no new bytes.
        let mut cache = ScanCache::new();
        cache.scan_file(&path, LedgerFormat::Claude).unwrap();
        group.throughput(Throughput::Elements(1));
        group.bench_function(BenchmarkId::new("idle_resume", record_bytes), |b| {
            b.iter(|| {
                let scan = cache
                    .scan_file(black_box(&path), LedgerFormat::Claude)
                    .unwrap();
                assert_eq!(scan.bytes_read, 0);
                scan.resumed_from
            })
        });
    }
    group.finish();
}

criterion_group!(benches, transcript_reader);
criterion_main!(benches);
