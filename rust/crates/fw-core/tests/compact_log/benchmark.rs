/// About `size` bytes of realistic rows; `newest` is appended after `filler_tail` user rows.
fn transcript(size: usize, newest: &str, filler_tail: usize) -> Vec<u8> {
    let text = "Straße naïve 🎵 ".repeat(80);
    let u = user(&text);
    let a = reply("claude-opus-5-5", &usage(1200, 3400, 98_000))
        .replace(r#""text":"ok""#, &format!(r#""text":"{text}""#));
    let mut out = String::with_capacity(size + 4096);
    while out.len() < size.saturating_sub(filler_tail * (u.len() + 2)) {
        out.push_str(&u);
        out.push_str("\r\n");
        out.push_str(&a);
        out.push('\n');
    }
    out.push_str(newest);
    out.push('\n');
    for _ in 0..filler_tail {
        out.push_str(&u);
        out.push('\n');
    }
    out.into_bytes()
}

fn median_secs(runs: usize, mut f: impl FnMut() -> LastUsage) -> (LastUsage, f64) {
    let mut result = LastUsage::default();
    let mut times: Vec<f64> = (0..runs)
        .map(|_| {
            let t = Instant::now();
            result = f();
            t.elapsed().as_secs_f64()
        })
        .collect();
    times.sort_by(f64::total_cmp);
    (result, times[runs / 2])
}

#[test]
fn benchmark_multi_mb_transcripts() {
    const SIZE: usize = 8 << 20;
    const RUNS: usize = 25;
    let temp = common::Temp::new();
    let newest = reply("m-newest", &usage(11, 22, 33));
    let scenarios = [
        (
            "newest reply at EOF",
            transcript(SIZE, &newest, 0),
            Some(66),
        ),
        (
            "reply behind ~100 KiB of user rows",
            transcript(SIZE, &newest, 60),
            Some(66),
        ),
        // A user-only tail: every row in the 512 KiB tail is parsed, nothing decides.
        (
            "no reply in the 512 KiB tail",
            transcript(SIZE, &newest, 400),
            None,
        ),
    ];
    let mut paths = Vec::new();
    for (i, (_, bytes, _)) in scenarios.iter().enumerate() {
        let path = temp.0.join(format!("bench-{i}.jsonl"));
        fs::write(&path, bytes).unwrap();
        paths.push(path.to_string_lossy().into_owned());
    }
    let req = serde_json::json!({"paths": [], "bench": paths, "runs": RUNS});
    let out: Value =
        serde_json::from_slice(&common::oracle(ORACLE, &serde_json::to_vec(&req).unwrap()))
            .unwrap();
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    eprintln!("compact_log benchmark ({profile}, median of {RUNS}, ms per call):");
    for (((name, bytes, tokens), path), py) in scenarios
        .iter()
        .zip(&paths)
        .zip(out["bench"].as_array().unwrap())
    {
        let path = Path::new(path);
        let (stream, t_stream) = median_secs(RUNS, || last_usage(path));
        let (naive, t_naive) = median_secs(RUNS, || reference(&read_tail(path)));
        assert_eq!(stream, naive, "{name}");
        assert_eq!(stream.tokens, *tokens, "{name}");
        assert_eq!(&to_pair(&stream), &py[0], "{name}: Rust vs Python");
        let t_py = py[1].as_f64().unwrap();
        eprintln!(
            "  {name} ({:.1} MiB): rust streaming {:.3} | rust read-all {:.3} | python {:.3} | python/rust {:.1}x",
            bytes.len() as f64 / (1 << 20) as f64,
            t_stream * 1e3,
            t_naive * 1e3,
            t_py * 1e3,
            t_py / t_stream
        );
    }
}
