//! Parity of fw_core::compact_log with Python's usage_compact_log.last_usage, plus a
//! benchmark on multi-MB transcripts. Run with `-- --nocapture` to see the timings.
mod common;
use fw_core::compact_log::{
    LastUsage, MAX_TOKENS, ScanOptions, TAIL_BYTES, decide, last_usage, last_usage_with,
};
use serde_json::Value;
use std::{fs, path::Path, time::Instant};

/// Asks the checkout's Python for `last_usage` of each path; `fixed` says whether that
/// module already splits rows on LF only (c70b575), which some fixtures need.
const ORACLE: &str = r#"import inspect,json,time,usage_compact_log as m
req=json.load(sys.stdin)
fixed="split(b'\\n')" in inspect.getsource(m.last_usage)
res=[list(m.last_usage(p)) for p in req['paths']]
bench=[]
for p in req['bench']:
    ts=[]
    for _ in range(req['runs']):
        t=time.perf_counter(); r=m.last_usage(p); ts.append(time.perf_counter()-t)
    ts.sort(); bench.append([list(r), ts[len(ts)//2]])
print(json.dumps({'fixed':fixed,'results':res,'bench':bench}))"#;

fn reply(model: &str, usage: &str) -> String {
    format!(
        r#"{{"type":"assistant","uuid":"u","message":{{"role":"assistant","model":"{model}","content":[{{"type":"text","text":"ok"}}],"usage":{usage}}}}}"#
    )
}
fn usage(a: u64, b: u64, c: u64) -> String {
    format!(
        r#"{{"input_tokens":{a},"cache_creation_input_tokens":{b},"cache_read_input_tokens":{c},"output_tokens":5}}"#
    )
}
fn user(text: &str) -> String {
    format!(r#"{{"type":"user","message":{{"role":"user","content":"{text}"}}}}"#)
}
fn rows(rows: &[&str], sep: &str) -> Vec<u8> {
    let mut s = rows.join(sep);
    s.push_str(sep);
    s.into_bytes()
}

/// A file just over the tail whose tail starts exactly at `first` (whole) or `shift`
/// bytes later (cut): returns the bytes.
fn tail_edge(first: &str, prefix: &str, shift: usize) -> Vec<u8> {
    let filler = user("before the tail");
    let mut head = format!("{filler}\n").repeat(64);
    head.push_str(prefix);
    let mut tail = format!("{first}\n");
    let suffix_row = user("x");
    let room = TAIL_BYTES as usize - tail.len() + shift;
    let mut suffix = format!("{suffix_row}\n").repeat(room / (suffix_row.len() + 1));
    let gap = room - suffix.len();
    suffix.push_str(&" ".repeat(gap)); // JSON whitespace: the last row stays valid
    tail.push_str(&suffix);
    let mut out = head.into_bytes();
    out.extend_from_slice(tail.as_bytes());
    assert!(out.len() as u64 > TAIL_BYTES);
    out
}

/// (name, bytes, needs the LF-only Python fix)
fn fixtures() -> Vec<(&'static str, Vec<u8>, bool)> {
    let old = reply("m-old", &usage(1, 2, 3));
    let new = reply("m-new", &usage(100, 20, 3));
    let bad = |from: &str, to: &str| reply("m-bad", &usage(1, 2, 3).replace(from, to));
    let mut invalid_utf8 = rows(&[&old], "\n");
    invalid_utf8.extend_from_slice(br#"{"type":"assistant","message":{"model":"m"#);
    invalid_utf8.extend_from_slice(&[0xff, 0xe2, 0x82]);
    invalid_utf8.extend_from_slice(format!(r#"x","usage":{}}}}}"#, usage(4, 5, 6)).as_bytes());
    invalid_utf8.push(b'\n');
    let big = |digits: usize| {
        let row = format!(
            r#"{{"type":"assistant","n":{},"message":{{"model":"m-big","usage":{}}}}}"#,
            "7".repeat(digits),
            usage(9, 9, 9)
        );
        rows(&[&old, &row], "\n")
    };
    let sep_row = format!(
        r#"{{"type":"assistant","t":"a{}b{}c{}d","message":{{"model":"m-sep","usage":{}}}}}"#,
        '\u{2028}',
        '\u{2029}',
        '\u{85}',
        usage(7, 0, 0)
    );
    vec![
        ("empty", vec![], false),
        ("blank", b"\n\r\n\n".to_vec(), false),
        ("lf", rows(&[&old, &user("hi"), &new], "\n"), false),
        ("crlf", rows(&[&old, &new, &user("hi")], "\r\n"), false),
        (
            "no-final-newline",
            format!("{old}\n{new}").into_bytes(),
            false,
        ),
        (
            "missing-usage",
            rows(
                &[&old, r#"{"type":"assistant","message":{"model":"m"}}"#],
                "\n",
            ),
            false,
        ),
        (
            "usage-not-object",
            rows(&[&old, &reply("m", "[1,2,3]")], "\n"),
            false,
        ),
        (
            "field-missing",
            rows(&[&old, &reply("m", r#"{"input_tokens":1}"#)], "\n"),
            false,
        ),
        (
            "field-null",
            rows(&[&old, &bad(":2,", ":null,")], "\n"),
            false,
        ),
        (
            "field-bool",
            rows(&[&old, &bad(":2,", ":false,")], "\n"),
            false,
        ),
        (
            "field-float",
            rows(&[&old, &bad(":2,", ":2.0,")], "\n"),
            false,
        ),
        (
            "field-exp",
            rows(&[&old, &bad(":2,", ":2e0,")], "\n"),
            false,
        ),
        (
            "field-negative",
            rows(&[&old, &bad(":2,", ":-2,")], "\n"),
            false,
        ),
        (
            "field-neg-zero",
            rows(&[&old, &bad(":2,", ":-0,")], "\n"),
            false,
        ),
        (
            "field-string",
            rows(&[&old, &bad(":2,", r#":"2","#)], "\n"),
            false,
        ),
        (
            "field-over-max",
            rows(&[&old, &reply("m", &usage(MAX_TOKENS + 1, 0, 0))], "\n"),
            false,
        ),
        (
            "field-at-max",
            rows(&[&old, &reply("m", &usage(MAX_TOKENS, 0, 0))], "\n"),
            false,
        ),
        (
            "sum-over-max",
            rows(&[&old, &reply("m", &usage(MAX_TOKENS, 1, 0))], "\n"),
            false,
        ),
        (
            "field-huge",
            rows(
                &[&old, &bad(":2,", &format!(":{},", "9".repeat(500)))],
                "\n",
            ),
            false,
        ),
        (
            "field-inf",
            rows(&[&old, &bad(":2,", ":1e400,")], "\n"),
            false,
        ),
        (
            "field-nan",
            rows(&[&old, &bad(":2,", ":NaN,")], "\n"),
            false,
        ),
        (
            "dup-key",
            rows(
                &[
                    &old,
                    &reply(
                        "m",
                        r#"{"input_tokens":"x","input_tokens":4,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}"#,
                    ),
                ],
                "\n",
            ),
            false,
        ),
        (
            "model-not-string",
            rows(
                &[
                    &old,
                    r#"{"type":"assistant","message":{"model":5,"usage":{"input_tokens":1,"cache_creation_input_tokens":1,"cache_read_input_tokens":1}}}"#,
                ],
                "\n",
            ),
            false,
        ),
        (
            "synthetic-newer",
            rows(&[&old, &reply("<synthetic>", &usage(0, 0, 0))], "\n"),
            false,
        ),
        (
            "sidechain-newer",
            rows(
                &[
                    &old,
                    r#"{"type":"assistant","isSidechain":true,"message":{"model":"side"}}"#,
                ],
                "\n",
            ),
            false,
        ),
        (
            "sidechain-false",
            rows(
                &[
                    &old,
                    r#"{"type":"assistant","isSidechain":false,"message":{"model":"main"}}"#,
                ],
                "\n",
            ),
            false,
        ),
        (
            "sidechain-one",
            rows(
                &[
                    &old,
                    r#"{"type":"assistant","isSidechain":1,"message":{"model":"main"}}"#,
                ],
                "\n",
            ),
            false,
        ),
        (
            "role-only",
            rows(
                &[
                    &old,
                    r#"{"type":"x","message":{"role":"assistant","model":"r"}}"#,
                ],
                "\n",
            ),
            false,
        ),
        (
            "escaped-assistant",
            rows(
                &[&old, r#"{"type":"assistant","message":{"model":"m-esc"}}"#],
                "\n",
            ),
            false,
        ),
        (
            "escaped-key",
            rows(
                &[&old, r#"{"type":"assistant","message":{"model":"m-k"}}"#],
                "\n",
            ),
            false,
        ),
        ("user-newer", rows(&[&old, &user("later")], "\n"), false),
        (
            "message-not-object",
            rows(&[&old, r#"{"type":"assistant","message":"hi"}"#], "\n"),
            false,
        ),
        (
            "truncated-newest",
            format!("{old}\n{}", &new[..new.len() / 2]).into_bytes(),
            false,
        ),
        (
            "malformed-mix",
            rows(
                &[
                    &old,
                    "garbage",
                    "[1]",
                    "\u{feff}{}",
                    r#"{"n":01}"#,
                    r#"{"n":1.}"#,
                    r#"{"s":"\x"}"#,
                    "{\"c\":\"\u{1}\"}",
                    "null",
                    "{",
                ],
                "\n",
            ),
            false,
        ),
        (
            "nan-elsewhere",
            rows(
                &[
                    &old,
                    &new.replace(
                        r#""uuid":"u""#,
                        r#""a":NaN,"b":-Infinity,"c":Infinity,"d":1E999"#,
                    ),
                ],
                "\n",
            ),
            false,
        ),
        (
            "lone-surrogate-elsewhere",
            rows(
                &[
                    &old,
                    &new.replace(r#""uuid":"u""#, r#""a":"\ud800x\udc00","b":"🎵""#),
                ],
                "\n",
            ),
            false,
        ),
        ("invalid-utf8", invalid_utf8, false),
        ("int-4300-digits", big(4300), false),
        ("int-4301-digits", big(4301), false),
        (
            "deep-but-ok",
            rows(
                &[
                    &old,
                    &new.replace(
                        r#""uuid":"u""#,
                        &format!(r#""d":{}1{}"#, "[".repeat(100), "]".repeat(100)),
                    ),
                ],
                "\n",
            ),
            false,
        ),
        ("tail-aligned", tail_edge(&new, "", 0), false),
        ("tail-cut-by-one", tail_edge(&new, "", 1), false),
        ("line-separators", rows(&[&old, &sep_row], "\r\n"), true),
        ("tail-cut-in-whitespace", tail_edge(&new, "   ", 0), true),
        (
            "tail-cut-leaves-valid-json",
            tail_edge(&format!("  {new}"), "", 2),
            true,
        ),
    ]
}

fn to_pair(u: &LastUsage) -> Value {
    serde_json::json!([u.tokens, u.model])
}

/// Python's algorithm, literally: read the whole tail, split on LF, walk newest first.
fn reference(bytes: &[u8]) -> LastUsage {
    let start = bytes.len().saturating_sub(TAIL_BYTES as usize);
    let cut = start > 0 && bytes[start - 1] != b'\n';
    let mut parts: Vec<&[u8]> = bytes[start..].split(|&b| b == b'\n').collect();
    if cut {
        parts.remove(0);
    }
    parts.into_iter().rev().find_map(decide).unwrap_or_default()
}

/// The last TAIL_BYTES + 1 bytes (one more for the byte-before check), read with a seek
/// like Python, so `reference` sees the same window without reading the whole file.
fn read_tail(path: &Path) -> Vec<u8> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = fs::File::open(path).unwrap();
    let size = f.seek(SeekFrom::End(0)).unwrap();
    f.seek(SeekFrom::Start(size.saturating_sub(TAIL_BYTES + 1)))
        .unwrap();
    let mut out = Vec::new();
    f.read_to_end(&mut out).unwrap();
    out
}

#[test]
fn matches_python_last_usage_on_every_fixture() {
    let temp = common::Temp::new();
    let fixtures = fixtures();
    let mut paths = Vec::new();
    for (i, (name, bytes, _)) in fixtures.iter().enumerate() {
        let path = temp.0.join(format!("{i:02}-{name}.jsonl"));
        fs::write(&path, bytes).unwrap();
        paths.push(path.to_string_lossy().into_owned());
    }
    let req = serde_json::json!({"paths": paths, "bench": [], "runs": 0});
    let out: Value =
        serde_json::from_slice(&common::oracle(ORACLE, &serde_json::to_vec(&req).unwrap()))
            .unwrap();
    let fixed = out["fixed"].as_bool().unwrap();
    let mut compared = 0;
    for (((name, bytes, needs_fix), path), want) in fixtures
        .iter()
        .zip(&paths)
        .zip(out["results"].as_array().unwrap())
    {
        let got = last_usage(Path::new(path));
        assert_eq!(reference(bytes), got, "{name}: reference vs streaming");
        for chunk in [1, 2, 3, 7, 61, 4096] {
            let small = last_usage_with(
                Path::new(path),
                ScanOptions {
                    tail_bytes: TAIL_BYTES,
                    chunk_bytes: chunk,
                },
            );
            assert_eq!(small, got, "{name}: chunk {chunk}");
        }
        if *needs_fix && !fixed {
            continue; // the checkout's Python predates the LF-only split
        }
        assert_eq!(&to_pair(&got), want, "{name}: Rust vs Python");
        compared += 1;
    }
    let skipped = fixtures.len() - compared;
    eprintln!(
        "compact_log parity: {compared} fixtures match Python, {skipped} need the LF-only fix"
    );
    assert_eq!(
        skipped,
        if fixed {
            0
        } else {
            fixtures.iter().filter(|f| f.2).count()
        }
    );
}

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
