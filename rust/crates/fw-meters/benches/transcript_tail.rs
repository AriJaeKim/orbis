//! cargo bench -p fw-meters --locked --offline --bench transcript_tail -- --quick
//! Measure JSONL projection and guard maintenance separately from file I/O.
#![forbid(unsafe_code)]

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use fw_meters::{LedgerFormat, read_ledger};
use std::hint::black_box;

// Compile the reader's private buffer directly without exposing a benchmark API.
#[path = "../src/transcript_reader/guards.rs"]
mod guards;
mod support;
use guards::{GUARD_BYTES, GuardWindows};
use support::{RECORD_BYTES, USAGE_ROW_EVERY, transcript};

fn accumulate(records: &[&[u8]]) -> GuardWindows {
    let mut windows = GuardWindows::default();
    for record in records {
        windows.push(record);
    }
    windows
}

fn transcript_tail(c: &mut Criterion) {
    let mut group = c.benchmark_group("transcript_tail");
    for record_bytes in RECORD_BYTES {
        let text = transcript(record_bytes);
        let bytes = text.as_bytes();
        let records: Vec<_> = bytes.split_inclusive(|&b| b == b'\n').collect();
        let ledger = read_ledger(bytes, LedgerFormat::Claude).unwrap();
        assert_eq!(
            ledger.tokens().output,
            records.len().div_ceil(USAGE_ROW_EVERY) as u64
        );

        let windows = accumulate(&records);
        let guard = GUARD_BYTES as usize;
        assert_eq!(windows.prefix, &bytes[..guard]);
        assert_eq!(windows.tail_window(), &bytes[bytes.len() - guard..]);

        group.throughput(Throughput::Bytes(bytes.len() as u64));
        group.bench_function(BenchmarkId::new("parse_jsonl", record_bytes), |b| {
            b.iter(|| read_ledger(black_box(bytes), LedgerFormat::Claude).unwrap())
        });
        group.bench_function(BenchmarkId::new("guard_windows", record_bytes), |b| {
            b.iter(|| accumulate(black_box(&records)))
        });
    }
    group.finish();
}

criterion_group!(benches, transcript_tail);
criterion_main!(benches);
