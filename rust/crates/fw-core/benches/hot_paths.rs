//! cargo bench -p fw-core --bench hot_paths -- --quick
#![forbid(unsafe_code)]

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use fw_core::rag_compact::{cosine_f32, simd_backend};
use fw_core::redact::scrub_for_export_cow;
use fw_core::repetition_guard::{REPEATED_BLOCK_COUNT, RepetitionGuard, TEXT_WINDOW_BYTES};
use std::hint::black_box;

#[path = "support/paths.rs"]
mod paths;
use paths::{TRANSCRIPT_COMPACTION_CHUNK_BYTES, check_parity, compact, fast_lines, scalar_lines};

const ROWS: usize = 2048;
const DIMENSIONS: usize = 768;

fn hot_paths(c: &mut Criterion) {
    let text: String = (0..ROWS)
        .map(|id| format!("{{\"id\":{id},\"message\":\"ready 🦀\"}}\n"))
        .collect();
    check_parity(&text);
    let mut group = c.benchmark_group("hot_paths");
    group.throughput(Throughput::Bytes(text.len() as u64));
    group.bench_function("scalar_jsonl", |b| {
        b.iter(|| {
            scalar_lines(black_box(&text)).for_each(|line| {
                black_box(line);
            })
        })
    });
    group.bench_function("str_jsonl", |b| {
        b.iter(|| {
            fast_lines(black_box(&text)).for_each(|line| {
                black_box(line);
            })
        })
    });
    assert_eq!(scrub_for_export_cow(&text, None), text);
    group.bench_function("redact_clean_jsonl", |b| {
        b.iter(|| scrub_for_export_cow(black_box(&text), None))
    });
    let a = vec![1.0; DIMENSIONS];
    let b = vec![0.5; DIMENSIONS];
    assert_eq!(cosine_f32(&a, &b).unwrap(), 1.0);
    group.throughput(Throughput::Elements(DIMENSIONS as u64));
    group.bench_function(format!("cosine_f32/{}", simd_backend()), |bencher| {
        bencher.iter(|| cosine_f32(black_box(&a), black_box(&b)).unwrap())
    });
    group.finish();

    let mut reader = c.benchmark_group("transcript_reader");
    let oversized = format!(
        "{{\"message\":\"{}\"}}\n",
        "界".repeat(TRANSCRIPT_COMPACTION_CHUNK_BYTES)
    );
    for (name, input) in [("short_records", text), ("oversized_record", oversized)] {
        check_parity(&input);
        reader.throughput(Throughput::Bytes(input.len() as u64));
        reader.bench_function(name, |b| b.iter(|| compact(black_box(input.as_bytes()))));
    }
    reader.finish();
}

fn repetition_guard(c: &mut Criterion) {
    let mut group = c.benchmark_group("repetition_guard");
    let single_line: String = (0..TEXT_WINDOW_BYTES)
        .map(|id| format!("item-{id} "))
        .collect();
    let miss = single_line[..TEXT_WINDOW_BYTES].trim_end();
    let hit = "try the same route again".repeat(REPEATED_BLOCK_COUNT);
    for (name, input) in [
        ("single_line_miss", miss),
        ("ascii_fallback", &format!("{hit} \t")),
        ("unicode_fallback", &format!("{hit}\u{2003}")),
        ("phrase_hit", &hit),
    ] {
        group.bench_function(name, |b| {
            b.iter(|| RepetitionGuard::default().push_text(black_box(input)))
        });
    }
    group.finish();
}

criterion_group!(benches, hot_paths, repetition_guard);
criterion_main!(benches);
