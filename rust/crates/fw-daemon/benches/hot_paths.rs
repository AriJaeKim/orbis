//! Run with cargo bench -p fw-daemon --bench hot_paths -- --quick.
//! All fixtures are synthetic. Only processing, not construction, is timed.
use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use fw_core::rag_compact::{QuantizedIndex, QuantizedVector, cosine_f32};
use fw_core::rag_mrl_funnel::{
    DEFAULT_MRL_OVERSAMPLE_FACTOR, DEFAULT_MRL_PREFIX_DIMS, MrlPrefixFunnel,
};
use fw_daemon::{wake_router::body_mentions, web_host_routes::gzip_compress};
use sha2::{Digest, Sha256};
use std::{fmt::Write, hint::black_box};

const KIB: usize = 1024;
const MIB: usize = KIB * KIB;
const HTML_BYTES: usize = 4 * MIB;
const LIVE_KIB: [usize; 3] = [10, 113, 200];
const DIM: usize = 384;
const ROW_COUNTS: [usize; 2] = [1_000, 10_000];
const LOG_MIB: [usize; 2] = [1, 10];
const HASH_BYTES: [usize; 3] = [4 * KIB, 64 * KIB, MIB];

// Pad between complete records so HTML and JSON stay valid at exact byte sizes.
fn payload(bytes: usize, html: bool) -> String {
    let (start, end) = if html {
        ("<!doctype html><body>", "</body>")
    } else {
        ("{\"sessions\":[", "]}")
    };
    let mut text = String::with_capacity(bytes);
    text.push_str(start);
    for id in 0.. {
        let before = text.len();
        if html {
            write!(
                text,
                r#"<article id="session-{id}"><span>Running</span><output>{id}</output></article>"#
            )
            .unwrap();
        } else {
            if id != 0 {
                text.push(',');
            }
            write!(text, r#"{{"id":"session-{id}","state":"running","input_tokens":{id},"provider":"local"}}"#).unwrap();
        }
        if text.len() + end.len() > bytes {
            text.truncate(before);
            break;
        }
    }
    text.extend(std::iter::repeat_n(' ', bytes - text.len() - end.len()));
    text.push_str(end);
    text
}

fn compression(c: &mut Criterion) {
    use fw_daemon::web_host_routes::zstd_compress;

    for (name, compress) in [
        (
            "gzip",
            gzip_compress as fn(&[u8]) -> std::io::Result<Vec<u8>>,
        ),
        ("zstd", zstd_compress),
    ] {
        let mut group = c.benchmark_group(name);
        for (kind, bytes) in [("html", HTML_BYTES)]
            .into_iter()
            .chain(LIVE_KIB.map(|n| ("live_json", n * KIB)))
        {
            let data = payload(bytes, kind == "html");
            eprintln!(
                "{name}/{kind}/{bytes}: {} bytes",
                compress(data.as_bytes()).unwrap().len()
            );
            group.throughput(Throughput::Bytes(bytes as u64));
            group.bench_function(BenchmarkId::new(kind, bytes), |b| {
                b.iter(|| compress(black_box(data.as_bytes())).unwrap())
            });
        }
    }
}

fn rag(c: &mut Criterion) {
    let mut group = c.benchmark_group("rag");
    // Unit vectors make the f32 dot product equal to cosine similarity.
    // Generate deterministic components without a random-number dependency.
    let mut vectors = vec![0.0_f32; (ROW_COUNTS.into_iter().max().unwrap() + 1) * DIM];
    for (i, row) in vectors.as_chunks_mut::<DIM>().0.iter_mut().enumerate() {
        for (block, chunk) in row.chunks_mut(Sha256::output_size()).enumerate() {
            let digest = Sha256::digest(format!("{i}/{block}"));
            for (value, byte) in chunk.iter_mut().zip(digest) {
                *value = (byte as i8) as f32;
            }
        }
        let norm = row.iter().map(|x| x * x).sum::<f32>().sqrt();
        for x in row {
            *x /= norm;
        }
    }
    let (query, corpus) = vectors.split_at(DIM);
    let compact_query = QuantizedVector::quantize(query).unwrap();
    for rows in ROW_COUNTS {
        let data = &corpus[..rows * DIM];
        group.throughput(Throughput::Bytes(size_of_val(data) as u64));
        group.bench_function(BenchmarkId::new("f32_top1", rows), |b| {
            b.iter(|| {
                let q = black_box(query);
                black_box(data)
                    .as_chunks::<DIM>()
                    .0
                    .iter()
                    .map(|row| row.iter().zip(q).map(|(x, y)| x * y).sum::<f32>())
                    .fold(f32::NEG_INFINITY, f32::max)
            })
        });

        // Keep the normalized scalar dot above as a baseline for the full cosine.
        group.bench_function(BenchmarkId::new("f32_cosine_top1", rows), |b| {
            b.iter(|| {
                let q = black_box(query);
                black_box(data)
                    .as_chunks::<DIM>()
                    .0
                    .iter()
                    .map(|row| cosine_f32(row, q).unwrap())
                    .fold(f32::NEG_INFINITY, f32::max)
            })
        });

        // dynamic_rag consumes scores. The production compact index scans i8 codes.
        let mut index = QuantizedIndex::new(DIM).unwrap();
        for row in data.as_chunks::<DIM>().0 {
            index.push(row).unwrap();
        }
        group.throughput(Throughput::Bytes((rows * DIM) as u64));
        group.bench_function(BenchmarkId::new("compact_top1", rows), |b| {
            b.iter(|| {
                black_box(&index)
                    .search(black_box(&compact_query), 1)
                    .unwrap()
            })
        });
        let mrl_funnel = MrlPrefixFunnel::from_index(&index, DEFAULT_MRL_PREFIX_DIMS).unwrap();
        let rerank_rows = DEFAULT_MRL_OVERSAMPLE_FACTOR.min(rows);
        group.throughput(Throughput::Bytes(
            mrl_funnel.byte_size() + (rerank_rows * DIM) as u64,
        ));
        group.bench_function(BenchmarkId::new("mrl_prefix64_top1", rows), |b| {
            b.iter(|| {
                black_box(&mrl_funnel)
                    .search(
                        black_box(&index),
                        black_box(&compact_query),
                        1,
                        DEFAULT_MRL_OVERSAMPLE_FACTOR,
                    )
                    .unwrap()
            })
        });
    }
}

fn logs(c: &mut Criterion) {
    const RECORD: &str =
        "{\"type\":\"message\",\"role\":\"assistant\",\"content\":\"Reading local history\"}\r\n";
    const BODY: &str = "### [Local] 2026-01-01T00:00:00Z | STATUS\n@Team completed the review.\n> @Target quoted\n";
    const DELIMITER: &[u8] = b"\r\n";
    let mut group = c.benchmark_group("logs");
    for mib in LOG_MIB {
        let bytes = mib * MIB;
        let transcript = RECORD.repeat(bytes.div_ceil(RECORD.len()));
        let body = BODY.repeat(bytes.div_ceil(BODY.len()));
        group.throughput(Throughput::Bytes(bytes as u64));
        group.bench_function(BenchmarkId::new("transcript_crlf", mib), |b| {
            // Repeat the provider_ingest CRLF search across the entire buffer.
            b.iter(|| {
                let mut rest = black_box(&transcript.as_bytes()[..bytes]);
                let mut lines = 0;
                while let Some(pos) = rest.windows(DELIMITER.len()).position(|w| w == DELIMITER) {
                    lines += 1;
                    rest = &rest[pos + DELIMITER.len()..];
                }
                lines
            })
        });
        // Quoted mentions are ignored, forcing a full token scan.
        assert!(!body_mentions(&body[..bytes], "Target"));
        group.bench_function(BenchmarkId::new("collab_mention", mib), |b| {
            b.iter(|| body_mentions(black_box(&body[..bytes]), "Target"))
        });
    }

    let plain = "The team completed the review and sent a follow-up.\n".repeat(80);
    let early = format!("@Target completed the review.\n{plain}");
    let mixed = BODY.repeat(49);
    for (name, body, expected) in [
        ("no_at_sign", plain.as_str(), false),
        ("quoted_mention", mixed.as_str(), false),
        ("early_mention", early.as_str(), true),
    ] {
        assert_eq!(body_mentions(body, "Target"), expected);
        group.throughput(Throughput::Bytes(body.len() as u64));
        group.bench_function(BenchmarkId::new("collab_mention_small", name), |b| {
            b.iter(|| body_mentions(black_box(body), "Target"))
        });
    }
}

fn hashing(c: &mut Criterion) {
    let mut group = c.benchmark_group("sha256");
    for bytes in HASH_BYTES {
        let data = payload(bytes, false);
        group.throughput(Throughput::Bytes(bytes as u64));
        group.bench_function(bytes.to_string(), |b| {
            b.iter(|| Sha256::digest(black_box(data.as_bytes())))
        });
    }
}

criterion_group!(hot_paths, compression, rag, logs, hashing);
criterion_main!(hot_paths);
