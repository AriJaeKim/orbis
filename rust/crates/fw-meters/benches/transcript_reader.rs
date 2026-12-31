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

mod support;
use support::{RECORD_BYTES, transcript};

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

        // Idle resume: verify the consumed bytes without parsing any new rows.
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
