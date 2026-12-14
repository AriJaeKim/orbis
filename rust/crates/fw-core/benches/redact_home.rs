//! Focused A/B benchmark for `fw_core::redact::scrub_for_export_cow` with `Some(home)`.
//!
//! Run with: `cargo bench -p fw-core --bench redact_home`
#![forbid(unsafe_code)]

use fw_core::redact::scrub_for_export_cow;
use regex::RegexBuilder;
use std::borrow::Cow;
use std::hint::black_box;
use std::time::Instant;

const ROUNDS: usize = 9;
const ITERS_PER_ROUND: usize = 500;
const HOME: &str = r"C:\Users\Fixture";

/// Exact pre-optimization `home` regex compilation step applied to `scrub_for_export_cow(text, None)`.
fn baseline_scrub_with_home_regex<'a>(text: &'a str, home: &str) -> Cow<'a, str> {
    let mut out = scrub_for_export_cow(text, None);
    let h = home.trim_end_matches(['\\', '/']);
    if h.len() >= 4 {
        let needs_sep = h.contains(['\\', '/']);
        if !needs_sep || text.contains(['\\', '/']) {
            let parts = h.split(['\\', '/']).map(regex::escape).collect::<Vec<_>>();
            if let Ok(re) = RegexBuilder::new(&parts.join(r"[\\/]+"))
                .case_insensitive(true)
                .build()
                && let Cow::Owned(replaced) = re.replace_all(&out, "%USERPROFILE%")
            {
                out = Cow::Owned(replaced);
            }
        }
    }
    out
}

fn median_ns(mut samples: Vec<f64>) -> f64 {
    samples.sort_by(f64::total_cmp);
    samples[samples.len() / 2]
}

fn run_scenario(name: &str, inputs: &[&str], iters: usize) {
    for &input in inputs {
        let base = baseline_scrub_with_home_regex(input, HOME);
        let opt = scrub_for_export_cow(input, Some(HOME));
        assert_eq!(base.as_ref(), opt.as_ref(), "parity mismatch in {name}");
    }

    let mut base_samples = Vec::with_capacity(ROUNDS);
    let mut opt_samples = Vec::with_capacity(ROUNDS);

    for round in 0..ROUNDS {
        let run_base = || {
            let t0 = Instant::now();
            let mut acc = 0usize;
            for _ in 0..iters {
                for &input in inputs {
                    let s = baseline_scrub_with_home_regex(black_box(input), black_box(HOME));
                    acc = acc.wrapping_add(s.len());
                }
            }
            black_box(acc);
            t0.elapsed().as_nanos() as f64 / (iters * inputs.len()) as f64
        };
        let run_opt = || {
            let t0 = Instant::now();
            let mut acc = 0usize;
            for _ in 0..iters {
                for &input in inputs {
                    let s = scrub_for_export_cow(black_box(input), Some(black_box(HOME)));
                    acc = acc.wrapping_add(s.len());
                }
            }
            black_box(acc);
            t0.elapsed().as_nanos() as f64 / (iters * inputs.len()) as f64
        };

        // Alternate A/B vs B/A order across rounds to cancel frequency/cache drift.
        if round % 2 == 0 {
            base_samples.push(run_base());
            opt_samples.push(run_opt());
        } else {
            opt_samples.push(run_opt());
            base_samples.push(run_base());
        }
    }

    let base_med = median_ns(base_samples);
    let opt_med = median_ns(opt_samples);
    let speedup = base_med / opt_med.max(1e-9);
    let reduction_pct = (1.0 - opt_med / base_med.max(1e-9)) * 100.0;
    println!(
        "{name}: baseline={base_med:.1} ns/call  optimized={opt_med:.1} ns/call  speedup={speedup:.1}x  (-{reduction_pct:.2}%)"
    );
}

fn main() {
    let rag_miss = [
        "rust/crates/fw-daemon/src/live_routes/rag.rs",
        "rust/crates/fw-core/src/redact.rs",
        "docs/ARCHITECTURE_MAP.md",
        "src/components/TokenEconomicsPanel.tsx",
    ];
    let home_hit = [
        r"C:\Users\Fixture\Documents\orbis\rust\crates\fw-core\src\redact.rs",
        "c:/users/fixture/Documents/orbis/docs/FEATURE_CATALOG.md",
        r"open C:\Users\Fixture\.fleet-watch\index\docs.sqlite3 (read-only)",
        r"diff C:\Users\Fixture\a.rs -> C:/Users/Fixture/b.rs",
    ];
    let mixed_batch = [
        "rust/crates/fw-daemon/src/live_routes/rag.rs",
        "rust/crates/fw-core/src/redact.rs",
        "docs/ARCHITECTURE_MAP.md",
        "2026-12-14T09:00:00Z status=ok latency_ms=15.5",
        r"C:\Users\Fixture\Documents\orbis\src\main.rs",
        "https://api.example.com/v1/health",
        "tests/redaction_adversarial.rs",
        r"C:/Users/Fixture/.fleet-watch/backlog-queue.json",
    ];

    run_scenario("rag_path_miss", &rag_miss, ITERS_PER_ROUND);
    run_scenario("home_path_hit", &home_hit, ITERS_PER_ROUND);
    run_scenario("mixed_batch_8", &mixed_batch, ITERS_PER_ROUND);
}
