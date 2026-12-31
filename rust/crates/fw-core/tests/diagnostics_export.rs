use crate::common;
use fw_core::diagnostics::*;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const STAMP: &str = "2026-01-02T03:04:05+00:00";

// Fixtures are assembled at runtime so no credential or home path appears literally in source.
fn fake_anthropic() -> String {
    ["sk-", "ant-api03-A1b2C3d4E5f6G7h8I9j0"].concat()
}
fn fake_gh() -> String {
    ["ghp_", "Z9y8X7w6V5u4T3s2R1q0P9o8"].concat()
}
fn fake_bearer() -> String {
    ["Bearer", "AbCdEfGhIjKlMnOpQrStUv"].concat()
}
fn fake_password() -> String {
    ["Super", "SecretPassword99!"].concat()
}
fn fake_session() -> String {
    ["0f8fad5b-d9cb", "-469f-a165-70867728950e"].concat()
}
fn fake_email() -> String {
    ["fixture.person", "@example.com"].concat()
}
fn fake_pem() -> String {
    let marker = ["PRIVATE", " KEY"].concat();
    format!(
        "-----BEGIN {marker}-----\nMIIBVgIBADANBgkqhkiG9w0BAQEFAASCAUAwggE8AgEAAkEAq7\n-----END {marker}-----"
    )
}
fn fake_win_home() -> String {
    ["C:", "Users", "Fixture Person"].join("\\")
}
fn fake_unix_home() -> String {
    ["", "home", "fixture"].join("/")
}
fn secrets() -> Vec<String> {
    vec![
        fake_anthropic(),
        fake_gh(),
        fake_bearer(),
        fake_password(),
        fake_session(),
        fake_email(),
        "MIIBVgIBADANBgkqhkiG9w0BAQEFAASCAUAwggE8AgEAAkEAq7".to_owned(),
        "Fixture Person".to_owned(),
        fake_unix_home(),
    ]
}

fn opts() -> ExportOptions {
    ExportOptions {
        exported_at: Some(STAMP.to_owned()),
        home: Some(fake_win_home()),
        ..ExportOptions::default()
    }
}

fn make_skill(base: &Path) -> PathBuf {
    let skill = base.join("skill");
    let daemon = skill.join("daemon");
    fs::create_dir_all(&daemon).unwrap();
    let config = serde_json::json!({
        "interval_s": 120,
        "token_count": 42,
        "api_key": fake_anthropic(),
        "token": fake_gh(),
        "password": fake_password(),
        "headers": {"Authorization": fake_bearer(), "x-api-key": fake_anthropic()},
        "private_key_pem": fake_pem(),
        "owner_email": fake_email(),
        "session_id": fake_session(),
        "workspace_path": format!("{}\\Documents\\fleet-watch", fake_win_home()),
        "unix_path": format!("{}/.claude/settings.json", fake_unix_home()),
        "note": format!("contact {} with {}", fake_email(), fake_gh()),
    });
    fs::write(
        skill.join("config.json"),
        serde_json::to_vec_pretty(&config).unwrap(),
    )
    .unwrap();
    let status = serde_json::json!({
        "version": "2.4.1-test",
        "updated_at": "2026-01-02T03:00:00+00:00",
        "interval_s": 120,
        "last_error": format!("auth failed for {}", fake_anthropic()),
    });
    fs::write(
        daemon.join("status.json"),
        serde_json::to_vec(&status).unwrap(),
    )
    .unwrap();
    fs::write(
        daemon.join("install.json"),
        br#"{"installed": true, "path": "relative/dir"}"#,
    )
    .unwrap();
    let mut events = String::new();
    for seq in 0..5 {
        events.push_str(&format!(
            "{{\"seq\": {seq}, \"msg\": \"Authorization: {}\"}}\r\n",
            fake_bearer()
        ));
    }
    events.push_str(&format!("plain line token={}\n", fake_gh()));
    fs::write(daemon.join("events.jsonl"), events).unwrap();
    fs::write(skill.join("VERSION"), "2.4.1-test\r\n").unwrap();
    // Never collected: not on the allowlist.
    fs::write(
        skill.join(".credentials.json"),
        format!("{{\"k\": \"{}\"}}", fake_anthropic()),
    )
    .unwrap();
    fs::write(daemon.join("daemon.lock"), "lock").unwrap();
    skill
}

struct ZipEntry {
    name: String,
    data: Vec<u8>,
    time: u16,
    date: u16,
    external_attr: u32,
    made_by: u16,
}
fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(b[i..i + 4].try_into().unwrap())
}
/// Independent reader: walks the central directory and cross-checks every local header and CRC.
fn read_zip(bytes: &[u8]) -> Vec<ZipEntry> {
    let end = bytes.len() - 22;
    assert_eq!(u32_at(bytes, end), 0x0605_4b50, "end of central directory");
    let count = u16_at(bytes, end + 10) as usize;
    assert_eq!(u16_at(bytes, end + 8) as usize, count);
    let cd_size = u32_at(bytes, end + 12) as usize;
    let mut p = u32_at(bytes, end + 16) as usize;
    assert_eq!(p + cd_size, end, "central directory placement");
    let mut out = Vec::new();
    for _ in 0..count {
        assert_eq!(u32_at(bytes, p), 0x0201_4b50);
        let made_by = u16_at(bytes, p + 4);
        let method = u16_at(bytes, p + 10);
        let time = u16_at(bytes, p + 12);
        let date = u16_at(bytes, p + 14);
        let crc = u32_at(bytes, p + 16);
        let csize = u32_at(bytes, p + 20) as usize;
        let usize_ = u32_at(bytes, p + 24) as usize;
        let nlen = u16_at(bytes, p + 28) as usize;
        let elen = u16_at(bytes, p + 30) as usize;
        let clen = u16_at(bytes, p + 32) as usize;
        let external_attr = u32_at(bytes, p + 38);
        let lofs = u32_at(bytes, p + 42) as usize;
        let name = String::from_utf8(bytes[p + 46..p + 46 + nlen].to_vec()).unwrap();
        assert_eq!(method, 0);
        assert_eq!(csize, usize_);
        assert_eq!(u32_at(bytes, lofs), 0x0403_4b50);
        assert_eq!(u16_at(bytes, lofs + 10), time);
        assert_eq!(u16_at(bytes, lofs + 12), date);
        assert_eq!(u32_at(bytes, lofs + 14), crc);
        let lnlen = u16_at(bytes, lofs + 26) as usize;
        let lelen = u16_at(bytes, lofs + 28) as usize;
        assert_eq!(&bytes[lofs + 30..lofs + 30 + lnlen], name.as_bytes());
        let start = lofs + 30 + lnlen + lelen;
        let data = bytes[start..start + csize].to_vec();
        assert_eq!(crc32(&data), crc, "CRC for {name}");
        out.push(ZipEntry {
            name,
            data,
            time,
            date,
            external_attr,
            made_by,
        });
        p += 46 + nlen + elen + clen;
    }
    out
}
fn zip_map(path: &Path) -> BTreeMap<String, String> {
    read_zip(&fs::read(path).unwrap())
        .into_iter()
        .map(|e| (e.name, String::from_utf8(e.data).unwrap()))
        .collect()
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in fs::read_dir(&dir).unwrap() {
            let e = e.unwrap();
            let ft = e.file_type().unwrap();
            let rel = e.path().strip_prefix(root).unwrap().to_path_buf();
            if ft.is_dir() && !ft.is_symlink() {
                out.insert(rel, b"<dir>".to_vec());
                stack.push(e.path());
            } else if ft.is_file() {
                out.insert(rel, fs::read(e.path()).unwrap());
            } else {
                out.insert(rel, b"<link>".to_vec());
            }
        }
    }
    out
}
fn status_of<'a>(s: &'a ExportSummary, source: &str) -> &'a str {
    &s.entries
        .iter()
        .find(|e| e.source == source)
        .unwrap()
        .status
}

#[test]
fn crc32_and_dos_timestamp_are_standard() {
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    assert_eq!(crc32(b""), 0);
    // 2020-01-01 00:00:00, as Python's ZIP_FIXED_DATE_TIME.
    assert_eq!(dos_date_time(), (0, (40 << 9) | (1 << 5) | 1));
}

#[test]
fn redacts_secrets_tokens_and_home_paths() {
    let t = common::Temp::new();
    let skill = make_skill(&t.0);
    let before = snapshot(&skill);
    let out = t.0.join("out").join("bundle.zip");
    let s = export_diagnostics(&skill, &out, &opts()).unwrap();
    assert_eq!(snapshot(&skill), before, "skill folder must stay untouched");
    assert_eq!(s.schema, SCHEMA_VERSION);
    assert_eq!(s.included.len(), 5);
    assert!(s.skipped.is_empty() && s.missing.is_empty());
    assert!(
        s.redacted_count >= 12,
        "redacted_count={}",
        s.redacted_count
    );

    let raw = fs::read(&out).unwrap();
    assert_eq!(s.zip_bytes, raw.len() as u64);
    assert_eq!(s.sha256, format!("{:x}", Sha256::digest(&raw)));
    let files = zip_map(&out);
    let names: Vec<_> = files.keys().cloned().collect();
    assert_eq!(
        names,
        [
            "files/VERSION",
            "files/config.json",
            "files/daemon/events.jsonl",
            "files/daemon/install.json",
            "files/daemon/status.json",
            "manifest.json",
            "metadata.json",
        ]
    );
    for (name, body) in &files {
        for secret in secrets() {
            assert!(!body.contains(&secret), "leaked {secret:?} in {name}");
        }
        assert!(!body.contains('\r'), "{name} must use LF");
    }
    let cfg: serde_json::Value = serde_json::from_str(&files["files/config.json"]).unwrap();
    assert_eq!(cfg["interval_s"], 120);
    assert_eq!(cfg["token_count"], 42);
    for key in ["api_key", "token", "password", "private_key_pem"] {
        assert_eq!(cfg[key], "<redacted>", "{key}");
    }
    assert_eq!(cfg["headers"]["Authorization"], "<redacted>");
    assert_eq!(cfg["headers"]["x-api-key"], "<redacted>");
    assert_eq!(cfg["owner_email"], "<email>");
    assert_eq!(cfg["session_id"], "<session>");
    assert_eq!(
        cfg["workspace_path"],
        r"%USERPROFILE%\Documents\fleet-watch"
    );
    assert_eq!(cfg["unix_path"], "~/.claude/settings.json");
    assert!(
        files["files/config.json"].starts_with("{\n  \"api_key\""),
        "sorted, 2-space JSON"
    );
    assert_eq!(files["files/VERSION"], "2.4.1-test\n");
    let events: Vec<_> = files["files/daemon/events.jsonl"].lines().collect();
    assert_eq!(events.len(), 6);
    assert_eq!(events[0], r#"{"msg":"Authorization: <redacted>","seq":0}"#);
    assert_eq!(events[5], "plain line token=<redacted>");

    let meta: serde_json::Value = serde_json::from_str(&files["metadata.json"]).unwrap();
    assert_eq!(meta["schema"], METADATA_SCHEMA_VERSION);
    assert_eq!(meta["telemetry"], "disabled");
    assert_eq!(meta["fleet_watch_version"], "2.4.1-test");
    assert_eq!(meta["watcher_state"], "running");
    assert_eq!(meta["exported_at"], STAMP);
    let manifest: serde_json::Value = serde_json::from_str(&files["manifest.json"]).unwrap();
    assert_eq!(manifest["read_only"], true);
    assert_eq!(manifest["entries"].as_array().unwrap().len(), 5);
    assert_eq!(manifest["limits"]["max_file_bytes"], DEFAULT_MAX_FILE_BYTES);
}

#[test]
fn two_runs_are_byte_identical() {
    let t = common::Temp::new();
    let skill = make_skill(&t.0);
    let a = export_diagnostics(&skill, &t.0.join("a.zip"), &opts()).unwrap();
    let b = export_diagnostics(&skill, &t.0.join("b").join("b.zip"), &opts()).unwrap();
    assert_eq!(a.sha256, b.sha256);
    assert_eq!(
        fs::read(t.0.join("a.zip")).unwrap(),
        fs::read(t.0.join("b").join("b.zip")).unwrap()
    );
    // Re-exporting over an existing bundle replaces it with the same bytes.
    let c = export_diagnostics(&skill, &t.0.join("a.zip"), &opts()).unwrap();
    assert_eq!(c.sha256, a.sha256);
    for e in read_zip(&fs::read(t.0.join("a.zip")).unwrap()) {
        assert_eq!((e.time, e.date), dos_date_time(), "{}", e.name);
        assert_eq!(e.external_attr, 0o644 << 16);
        assert_eq!(e.made_by >> 8, 3);
    }
}

#[test]
fn python_zipfile_reads_the_bundle() {
    let t = common::Temp::new();
    let skill = make_skill(&t.0);
    let out = t.0.join("py.zip");
    export_diagnostics(&skill, &out, &opts()).unwrap();
    let script = "import json,sys,zipfile\n\
        z=zipfile.ZipFile(sys.argv[1])\n\
        assert z.testzip() is None\n\
        print(json.dumps([[i.filename,list(i.date_time),i.external_attr,len(z.read(i))] for i in z.infolist()]))";
    let exe = if cfg!(windows) { "python" } else { "python3" };
    let Ok(output) = Command::new(exe)
        .args(["-I", "-B", "-c", script])
        .arg(&out)
        .output()
    else {
        eprintln!("python unavailable; Rust-side ZIP checks still apply");
        return;
    };
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows: Vec<(String, Vec<u16>, u32, usize)> = serde_json::from_slice(&output.stdout).unwrap();
    let expected = zip_map(&out);
    assert_eq!(rows.len(), expected.len());
    for ((name, dt, attr, len), (ename, ebody)) in rows.iter().zip(&expected) {
        assert_eq!(name, ename);
        assert_eq!(dt, &[2020, 1, 1, 0, 0, 0]);
        assert_eq!(*attr, 0o644 << 16);
        assert_eq!(*len, ebody.len());
    }
}

#[test]
fn oversized_files_skipped_and_events_tail_bounded() {
    let t = common::Temp::new();
    let skill = make_skill(&t.0);
    fs::write(
        skill.join("config.json"),
        format!("{{\"pad\": \"{}\"}}", "x".repeat(4096)),
    )
    .unwrap();
    let mut events = String::new();
    for seq in 0..250 {
        let pad = "a".repeat(80);
        events.push_str(&format!(
            "{{\"seq\": {seq}, \"msg\": \"seq={seq} Bearer {} {pad}\"}}\n",
            fake_bearer()
        ));
    }
    fs::write(skill.join("daemon").join("events.jsonl"), &events).unwrap();
    let o = ExportOptions {
        max_file_bytes: 1024,
        max_tail_bytes: 2048,
        max_tail_lines: 10,
        ..opts()
    };
    let out = t.0.join("o.zip");
    let s = export_diagnostics(&skill, &out, &o).unwrap();
    assert_eq!(status_of(&s, "config.json"), "skipped_too_large");
    assert!(
        s.skipped
            .iter()
            .any(|k| k.source == "config.json" && k.status == "skipped_too_large")
    );
    assert_eq!(status_of(&s, "daemon/status.json"), "included");
    let ev = s
        .entries
        .iter()
        .find(|e| e.source == "daemon/events.jsonl")
        .unwrap();
    assert_eq!(ev.truncated, Some(true));
    assert_eq!(ev.included_lines, Some(10));
    assert_eq!(ev.original_bytes, Some(events.len() as u64));
    let files = zip_map(&out);
    assert!(!files.contains_key("files/config.json"));
    let lines: Vec<_> = files["files/daemon/events.jsonl"].lines().collect();
    assert_eq!(lines.len(), 10);
    assert!(lines[9].contains("seq=249"));
    assert!(!files["files/daemon/events.jsonl"].contains(&fake_bearer()));
}

#[test]
fn total_byte_cap_is_enforced() {
    let t = common::Temp::new();
    let skill = make_skill(&t.0);
    let o = ExportOptions {
        max_total_bytes: 600,
        ..opts()
    };
    let s = export_diagnostics(&skill, &t.0.join("cap.zip"), &o).unwrap();
    let kept: u64 = s.entries.iter().filter_map(|e| e.included_bytes).sum();
    assert!(kept <= 600, "kept {kept}");
    assert!(s.skipped.iter().any(|k| k.status == "skipped_total_cap"));
    let files = zip_map(&t.0.join("cap.zip"));
    assert!(files.contains_key("manifest.json") && files.contains_key("metadata.json"));
    let err = export_diagnostics(
        &skill,
        &t.0.join("z.zip"),
        &ExportOptions {
            max_total_bytes: 0,
            ..opts()
        },
    )
    .unwrap_err();
    assert_eq!(err.kind(), ExportErrorKind::InvalidOptions);
}

include!("diagnostics_export/filesystem.rs");
