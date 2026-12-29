//! Offline integration tests for `fleet-watch update`. No network is ever touched.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const BIN: &str = env!("CARGO_BIN_EXE_fleet-watch");
static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("fw-update-test-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self) -> &Path {
        &self.0
    }
    fn file(&self, name: &str, data: &[u8]) -> PathBuf {
        let p = self.0.join(name);
        fs::write(&p, data).unwrap();
        p
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run(args: &[&str]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args);
    for (k, _) in std::env::vars() {
        let u = k.to_ascii_uppercase();
        if u.starts_with("T3_") || u.starts_with("FW_") || u.starts_with("FLEET_WATCH") {
            cmd.env_remove(k);
        }
    }
    cmd.output().unwrap()
}
fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}
fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}
fn code(o: &Output) -> i32 {
    o.status.code().unwrap()
}
fn json_of(o: &Output) -> Value {
    serde_json::from_str(&stdout(o)).unwrap_or_else(|e| panic!("bad json {e}: {}", stdout(o)))
}

fn key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}
fn pub_hex(k: &SigningKey) -> String {
    hex::encode(k.verifying_key().to_bytes())
}
fn sha(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}
fn sign(k: &SigningKey, doc: &Value) -> String {
    let bytes = fw_core::signing::signing_bytes_v1(doc).unwrap();
    hex::encode(k.sign(&bytes).to_bytes())
}

const ARTIFACT: &[u8] = b"PK-fake-release-zip-bytes";

fn channel_doc(latest: &str, file: &str) -> Value {
    json!({
        "schema": 1,
        "latest": latest,
        "min_supported": "1.0.0",
        "published": "2026-12-01",
        "notes": "test",
        "full": { "file": file, "sha256": sha(ARTIFACT), "size": ARTIFACT.len() },
        "patches": [],
    })
}

struct Fixture {
    dir: TempDir,
    manifest: PathBuf,
    artifact: PathBuf,
    pubkey: String,
}

fn fixture(doc: Value, signer: &SigningKey) -> Fixture {
    let dir = TempDir::new();
    let mut signed = doc;
    let sig = sign(signer, &signed);
    signed["signature"] = json!(sig);
    let manifest = dir.file("manifest.json", signed.to_string().as_bytes());
    let artifact = dir.file("fw-2.0.0.zip", ARTIFACT);
    Fixture { dir, manifest, artifact, pubkey: pub_hex(signer) }
}

fn verify(f: &Fixture, extra: &[&str]) -> Output {
    let m = f.manifest.to_str().unwrap();
    let mut args = vec!["update", "--verify-manifest", m, "--pubkey", &f.pubkey, "--json"];
    args.extend_from_slice(extra);
    run(&args)
}

#[test]
fn status_json_reports_installed_channel_and_state() {
    let dir = TempDir::new();
    let ledger = dir.path().join("usage-ledger");
    fs::create_dir_all(ledger.join("daemon")).unwrap();
    fs::write(dir.path().join("VERSION"), "1.4.2\n").unwrap();
    fs::write(ledger.join("update_key.pub"), pub_hex(&key(1))).unwrap();
    fs::write(
        ledger.join("config.json"),
        json!({"updates": {"check": true, "channel": "beta", "manifest_url": "https://updates.example.test/m.json"}}).to_string(),
    )
    .unwrap();
    fs::write(
        ledger.join("daemon").join("update_state.json"),
        json!({"last_check": "2026-12-05T10:00:00Z", "status": "available", "latest": "1.5.0", "message": "update 1.5.0 available"}).to_string(),
    )
    .unwrap();
    let out = run(&["update", "--status", "--json", "--skill-dir", ledger.to_str().unwrap()]);
    assert_eq!(code(&out), 0, "{}", stderr(&out));
    let v = json_of(&out);
    assert_eq!(v["ok"], true);
    assert_eq!(v["action"], "status");
    assert_eq!(v["installed"], "1.4.2");
    assert_eq!(v["channel"], "beta");
    assert_eq!(v["checks_enabled"], true);
    assert_eq!(v["manifest_url_configured"], true);
    assert_eq!(v["update_key_present"], true);
    assert_eq!(v["last_check"], "2026-12-05T10:00:00Z");
    assert_eq!(v["last_status"], "available");
    assert_eq!(v["last_latest"], "1.5.0");
}

#[test]
fn status_on_empty_dir_defaults_without_failing() {
    let dir = TempDir::new();
    let out = run(&["update", "--status", "--json", "--skill-dir", dir.path().to_str().unwrap()]);
    assert_eq!(code(&out), 0);
    let v = json_of(&out);
    assert_eq!(v["update_key_present"], true);
    assert_eq!(v["installed"], Value::Null);
    assert_eq!(v["channel"], "stable");
    assert_eq!(v["state_present"], false);
    assert_eq!(v["last_check"], Value::Null);
    let text = run(&["update", "--status", "--skill-dir", dir.path().to_str().unwrap()]);
    assert_eq!(code(&text), 0);
    assert!(stdout(&text).contains("channel"));
}

#[test]
fn valid_signed_manifest_and_artifact_pass() {
    let k = key(7);
    let f = fixture(channel_doc("2.0.0", "fw-2.0.0.zip"), &k);
    let out = verify(&f, &["--artifact", f.artifact.to_str().unwrap(), "--installed", "1.5.0"]);
    assert_eq!(code(&out), 0, "{}", stdout(&out));
    let v = json_of(&out);
    assert_eq!(v["ok"], true);
    assert_eq!(v["signature_valid"], true);
    assert_eq!(v["artifact_checked"], true);
    assert_eq!(v["status"], "available");
    assert_eq!(v["latest"], "2.0.0");
    assert_eq!(v["artifact_sha256"], sha(ARTIFACT));
}

#[test]
fn signature_from_file_and_key_from_file_pass() {
    let k = key(7);
    let mut f = fixture(channel_doc("2.0.0", "fw-2.0.0.zip"), &k);
    // Detached signature over the manifest (minus embedded signature).
    let doc: Value = serde_json::from_slice(&fs::read(&f.manifest).unwrap()).unwrap();
    let sig = sign(&k, &doc);
    let sig_path = f.dir.file("manifest.sig", format!("{sig}\n").as_bytes());
    let key_path = f.dir.file("update_key.pub", format!("# key\n{}\n", f.pubkey).as_bytes());
    f.pubkey = key_path.to_str().unwrap().to_owned();
    let out = verify(&f, &["--signature", sig_path.to_str().unwrap()]);
    assert_eq!(code(&out), 0, "{}", stdout(&out));
    assert_eq!(json_of(&out)["artifact_checked"], false);
}

#[test]
fn tampered_manifest_fails() {
    let k = key(7);
    let f = fixture(channel_doc("2.0.0", "fw-2.0.0.zip"), &k);
    let mut doc: Value = serde_json::from_slice(&fs::read(&f.manifest).unwrap()).unwrap();
    doc["latest"] = json!("9.9.9");
    fs::write(&f.manifest, doc.to_string()).unwrap();
    let out = verify(&f, &[]);
    assert_eq!(code(&out), 1);
    assert_eq!(json_of(&out)["error"]["code"], "signature_invalid");
}

#[test]
fn wrong_key_fails() {
    let f = fixture(channel_doc("2.0.0", "fw-2.0.0.zip"), &key(7));
    let other = pub_hex(&key(8));
    let m = f.manifest.to_str().unwrap();
    let out = run(&["update", "--verify-manifest", m, "--pubkey", &other, "--json"]);
    assert_eq!(code(&out), 1);
    assert_eq!(json_of(&out)["error"]["code"], "signature_invalid");
}

#[test]
fn missing_or_malformed_signature_fails() {
    let k = key(7);
    let f = fixture(channel_doc("2.0.0", "fw-2.0.0.zip"), &k);
    let bad = verify(&f, &["--signature", "deadbeef"]);
    assert_eq!(code(&bad), 1);
    // Unsigned manifest, no detached signature supplied.
    let dir = TempDir::new();
    let unsigned = dir.file("m.json", channel_doc("2.0.0", "fw-2.0.0.zip").to_string().as_bytes());
    let out = run(&["update", "--verify-manifest", unsigned.to_str().unwrap(), "--pubkey", &pub_hex(&k), "--json"]);
    assert_eq!(code(&out), 1);
    assert_eq!(json_of(&out)["error"]["code"], "signature_invalid");
}

#[test]
fn sha256_artifact_mismatch_fails() {
    let k = key(7);
    let f = fixture(channel_doc("2.0.0", "fw-2.0.0.zip"), &k);
    let tampered = f.dir.file("fw-2.0.0.zip", b"PK-fake-release-zip-BYTES");
    let out = verify(&f, &["--artifact", tampered.to_str().unwrap()]);
    assert_eq!(code(&out), 1);
    assert_eq!(json_of(&out)["error"]["code"], "hash_mismatch");
    // Same size, different content is also rejected (hash, not just length).
    assert_eq!(ARTIFACT.len(), b"PK-fake-release-zip-BYTES".len());
}

#[test]
fn artifact_not_listed_in_manifest_fails() {
    let k = key(7);
    let f = fixture(channel_doc("2.0.0", "fw-2.0.0.zip"), &k);
    let other = f.dir.file("unrelated.zip", ARTIFACT);
    let out = verify(&f, &["--artifact", other.to_str().unwrap()]);
    assert_eq!(code(&out), 1);
    assert_eq!(json_of(&out)["error"]["code"], "artifact_not_in_manifest");
}

#[test]
fn path_traversal_in_manifest_file_name_is_rejected() {
    let k = key(7);
    for name in ["../evil.zip", "sub/evil.zip", "..\\evil.zip", "C:evil.zip"] {
        let f = fixture(channel_doc("2.0.0", name), &k);
        let out = verify(&f, &[]);
        assert_eq!(code(&out), 1, "{name}");
        assert_eq!(json_of(&out)["error"]["code"], "path_traversal", "{name}");
    }
}

#[test]
fn path_traversal_in_cli_paths_is_rejected() {
    let k = key(7);
    let f = fixture(channel_doc("2.0.0", "fw-2.0.0.zip"), &k);
    let sneaky = f.dir.path().join("..").join(f.dir.path().file_name().unwrap()).join("manifest.json");
    let out = run(&["update", "--verify-manifest", sneaky.to_str().unwrap(), "--pubkey", &f.pubkey, "--json"]);
    assert_eq!(code(&out), 1);
    assert_eq!(json_of(&out)["error"]["code"], "path_traversal");
    let art = f.dir.path().join("..").join("fw-2.0.0.zip");
    let out = verify(&f, &["--artifact", art.to_str().unwrap()]);
    assert_eq!(code(&out), 1);
    assert_eq!(json_of(&out)["error"]["code"], "path_traversal");
}

#[test]
fn downgrade_is_refused_but_equal_is_up_to_date() {
    let k = key(7);
    let f = fixture(channel_doc("1.2.0", "fw-1.2.0.zip"), &k);
    let out = verify(&f, &["--installed", "1.3.0"]);
    assert_eq!(code(&out), 1);
    assert_eq!(json_of(&out)["error"]["code"], "downgrade");
    let out = verify(&f, &["--installed", "1.2.0"]);
    assert_eq!(code(&out), 0);
    assert_eq!(json_of(&out)["status"], "up-to-date");
    let out = verify(&f, &["--installed", "0.9.0"]);
    assert_eq!(json_of(&out)["status"], "unsupported");
}

#[test]
fn native_bundle_manifest_verifies_and_rejects_non_increasing_version() {
    let k = key(9);
    let target = format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS);
    let native = |version: &str| {
        json!({
            "from_sha256": sha(b"old"), "from_version": "1.0.0", "product": "fleet-watch",
            "schema": 1, "sha256": sha(ARTIFACT), "size": ARTIFACT.len(),
            "target": target, "version": version,
        })
    };
    let ok = fixture(native("1.1.0"), &k);
    let out = verify(&ok, &["--artifact", ok.artifact.to_str().unwrap()]);
    assert_eq!(code(&out), 0, "{}", stdout(&out));
    assert_eq!(json_of(&out)["manifest_kind"], "native");
    let bad = fixture(native("1.0.0"), &k);
    let out = verify(&bad, &[]);
    assert_eq!(code(&out), 1);
    assert_eq!(json_of(&out)["error"]["code"], "downgrade");
}

fn native_doc(from_version: &str, version: &str) -> Value {
    let target = format!("{}-{}", std::env::consts::ARCH, std::env::consts::OS);
    json!({
        "from_sha256": sha(b"old"), "from_version": from_version, "product": "fleet-watch",
        "schema": 1, "sha256": sha(ARTIFACT), "size": ARTIFACT.len(),
        "target": target, "version": version,
    })
}

#[test]
fn native_manifest_unknown_field_rejected() {
    let mut d = native_doc("1.0.0", "1.1.0");
    d["extra"] = json!("x");
    let out = verify(&fixture(d, &key(9)), &[]);
    assert_eq!(code(&out), 1);
    assert_eq!(json_of(&out)["error"]["code"], "manifest_invalid");
}

#[test]
fn native_manifest_same_sha_rejected() {
    let mut d = native_doc("1.0.0", "1.1.0");
    d["from_sha256"] = json!(sha(ARTIFACT));
    let out = verify(&fixture(d, &key(9)), &[]);
    assert_eq!(code(&out), 1);
    assert_eq!(json_of(&out)["error"]["code"], "manifest_invalid");
}

#[test]
fn native_manifest_installed_mismatch_refused() {
    let f = fixture(native_doc("1.0.0", "1.1.0"), &key(9));
    let out = verify(&f, &["--installed", "1.0.5"]);
    assert_eq!(code(&out), 1);
    assert_eq!(json_of(&out)["error"]["code"], "not_applicable");
    let out = verify(&f, &["--installed", "1.0.0"]);
    assert_eq!(code(&out), 0, "{}", stdout(&out));
    assert_eq!(json_of(&out)["status"], "available");
}

#[test]
fn strict_semver_rejects_leading_zero_prerelease_and_whitespace() {
    let k = key(9);
    let out = verify(&fixture(native_doc("1.0.0", "1.1.0-01"), &k), &[]);
    assert_eq!(json_of(&out)["error"]["code"], "manifest_invalid");
    let out = verify(&fixture(native_doc("1.0.0", " 1.1.0"), &k), &[]);
    assert_eq!(json_of(&out)["error"]["code"], "manifest_invalid");
    let f = fixture(native_doc("1.0.0", "1.1.0"), &k);
    let out = verify(&f, &["--installed", " 1.0.0"]);
    assert_eq!(code(&out), 2, "{}", stdout(&out));
}

#[test]
fn invalid_arguments_exit_two() {
    for args in [
        vec!["update"],
        vec!["update", "--status", "--verify-manifest", "m.json"],
        vec!["update", "--verify-manifest"],
        vec!["update", "--bogus"],
        vec!["update", "--status", "--pubkey", "00"],
        vec!["update", "--manifest-url", "https://example.test/m.json"],
    ] {
        let out = run(&args);
        assert_eq!(code(&out), 2, "{args:?}: {}", stdout(&out));
    }
    let out = run(&["update", "--verify-manifest", "m.json"]);
    assert_eq!(code(&out), 2, "--pubkey is required");
    let pk = pub_hex(&key(1));
    let out = run(&["update", "--verify-manifest", "definitely-missing-manifest.json", "--pubkey", &pk, "--json"]);
    assert_eq!(code(&out), 1, "missing file is a refusal, never a network fetch");
    assert_eq!(json_of(&out)["error"]["code"], "file_missing");
}

#[test]
fn oversize_and_invalid_manifest_fail_closed() {
    let dir = TempDir::new();
    let huge = dir.file("huge.json", &vec![b' '; (1 << 20) + 1]);
    let pk = pub_hex(&key(1));
    let out = run(&["update", "--verify-manifest", huge.to_str().unwrap(), "--pubkey", &pk, "--json"]);
    assert_eq!(code(&out), 1);
    let junk = dir.file("junk.json", b"[1,2,3]");
    let out = run(&["update", "--verify-manifest", junk.to_str().unwrap(), "--pubkey", &pk, "--json"]);
    assert_eq!(code(&out), 1);
    assert_eq!(json_of(&out)["error"]["code"], "manifest_invalid");
}

#[test]
fn status_distinguishes_missing_corrupt_and_unreadable_config() {
    let dir = TempDir::new();
    let args = [
        "update",
        "--status",
        "--json",
        "--skill-dir",
        dir.path().to_str().unwrap(),
    ];
    let missing = run(&args);
    assert!(missing.status.success());
    assert!(missing.stderr.is_empty());
    let path = dir.file("config.json", b"{\"private-setting\":");
    let invalid = run(&args);
    assert_eq!(invalid.stdout, missing.stdout);
    assert!(stderr(&invalid).contains("file=config.json reason=parse"));
    assert!(!stderr(&invalid).contains("private-setting"));
    fs::write(&path, vec![b' '; (1 << 20) + 1]).unwrap();
    let oversized = run(&args);
    assert_eq!(oversized.stdout, missing.stdout);
    assert!(stderr(&oversized).contains("reason=read kind=too_large"));
    fs::write(&path, "\u{feff}{\"updates\":{\"channel\":\"beta\"}}").unwrap();
    let valid = run(&args);
    assert!(valid.stderr.is_empty());
    assert_eq!(json_of(&valid)["channel"], "beta");
}
