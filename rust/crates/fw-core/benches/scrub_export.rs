//! cargo bench -p fw-core --locked --offline --bench scrub_export -- --quick
#![forbid(unsafe_code)]

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use fw_core::redact::scrub_for_export_cow;
use std::borrow::Cow;
use std::hint::black_box;

const HOME: &str = r"C:\Workspace\Example";
const SINGLE_LINE: usize = 1;
const BATCH_LINES: usize = 128;

fn scrub_export(c: &mut Criterion) {
    let mut group = c.benchmark_group("scrub_for_export_cow");
    let clean = "daemon ready for the next request\n";
    let bearer = ["Bearer ", "synthetic-example\n"].concat();
    for (scenario, line, expected, home) in [
        ("clean", clean, clean, None),
        ("bearer", bearer.as_str(), "Bearer <redacted>\n", None),
        (
            "mixed_separators",
            "open c:/workspace\\EXAMPLE/logs\n",
            "open %USERPROFILE%/logs\n",
            Some(HOME),
        ),
    ] {
        for lines in [SINGLE_LINE, BATCH_LINES] {
            let input = line.repeat(lines);
            let output = scrub_for_export_cow(&input, home);
            assert_eq!(output, expected.repeat(lines));
            assert_eq!(matches!(output, Cow::Borrowed(_)), line == expected);

            group.throughput(Throughput::Bytes(input.len() as u64));
            group.bench_function(BenchmarkId::new(scenario, lines), |b| {
                b.iter(|| scrub_for_export_cow(black_box(&input), black_box(home)))
            });
        }
    }
    group.finish();
}

criterion_group!(benches, scrub_export);
criterion_main!(benches);
