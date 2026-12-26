//! `fleet-watch update (--status | --verify-manifest PATH ... | --verify-tuf DIR ...) [--json]`
//!
//! Native, strictly offline port of the CLI surface of `usage_update.py` (status and
//! manifest/artifact verification). Nothing here opens a network connection: the
//! manifest, signature, key and artifact are all local files supplied by the caller.
//! Ed25519 verification and canonical signing bytes come from `fw_core::signing`.
//!
//! Two signed manifest shapes are understood (both fail closed):
//! - channel manifest (schema 1, `latest` / `min_supported` / `full` / `patches`), the
//!   shape published for `usage_update.py`;
//! - native bundle manifest (`product` / `target` / `version` / `from_version` /
//!   `sha256` / `size`), the shape consumed by `fw-daemon`'s updater.
//!
//! `--verify-tuf` checks the TUF metadata of a release directory and, with `--artifact` and
//! `--target`, one file against it. It keeps no record of earlier versions, so only the
//! daemon's updater detects a rollback of the whole directory.

use std::path::{Component, Path, PathBuf};

use chrono::{DateTime, Utc};
use fw_core::{signing, tuf};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::json_strict::{self, strict_i64};
use crate::path_safety::{self, ReadErrorKind};
use crate::{
    default_skill_dir, ensure_trailing_newline, has_json_flag, invalid_args, ok_out, take_value,
    CliOutput, BINARY_NAME, CLI_SCHEMA_VERSION, EXIT_ERROR, EXIT_OK, PKG_VERSION,
};

const MAX_MANIFEST_BYTES: usize = 1 << 20;
const MAX_ARTIFACT_BYTES: usize = 64 << 20;
const MAX_SMALL_BYTES: usize = 64 * 1024;
const DEFAULT_CHANNEL: &str = "stable";

/// A refusal carrying a stable machine code and a human message.
#[derive(Debug)]
struct Refusal {
    code: &'static str,
    message: String,
}

fn refuse<T>(code: &'static str, message: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal { code, message: message.into() })
}

// ----- versions (semver 2.0 ordering, identical grammar to usage_update.py) -----

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct VersionKey {
    nums: (u64, u64, u64),
    release: u8,
    pre: Vec<(u8, u64, String)>,
}

fn version_key(s: &str) -> Option<VersionKey> {
    let (core, pre) = match s.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (s, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let mut nums = [0u64; 3];
    for (slot, part) in nums.iter_mut().zip(&parts) {
        let ok = !part.is_empty()
            && part.bytes().all(|b| b.is_ascii_digit())
            && (*part == "0" || !part.starts_with('0'));
        if !ok {
            return None;
        }
        *slot = part.parse().ok()?;
    }
    let nums = (nums[0], nums[1], nums[2]);
    let Some(pre) = pre else {
        return Some(VersionKey { nums, release: 1, pre: Vec::new() });
    };
    let mut ids = Vec::new();
    for id in pre.split('.') {
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return None;
        }
        if id.bytes().all(|b| b.is_ascii_digit()) {
            if id.len() > 1 && id.starts_with('0') {
                return None;
            }
            ids.push((0, id.parse().ok()?, String::new()));
        } else {
            ids.push((1, 0, id.to_owned()));
        }
    }
    Some(VersionKey { nums, release: 0, pre: ids })
}

fn is_hex_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

// ----- path / file helpers -----

fn has_parent_component(path: &Path) -> bool {
    path.components().any(|c| matches!(c, Component::ParentDir))
}

fn read_local(path: &Path, what: &str, max: usize) -> Result<Vec<u8>, Refusal> {
    if has_parent_component(path) {
        return refuse("path_traversal", format!("{what} path must not contain '..' components"));
    }
    path_safety::read_bytes_safe(path, None, max).map_err(|kind| Refusal {
        code: match kind {
            ReadErrorKind::UnsafePath => "path_traversal",
            ReadErrorKind::Missing => "file_missing",
            ReadErrorKind::TooLarge => "file_too_large",
            _ => "file_unreadable",
        },
        message: format!("cannot read {what}: {}", kind.as_code()),
    })
}

/// A manifest-supplied file name must be a plain name: no separators, no dot segments.
fn plain_file_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains(['/', '\\', ':', '\0'])
        && name != "."
        && name != ".."
        && !name.trim_end_matches(['.', ' ']).is_empty()
}

fn hex_exact(text: &str, bytes: usize) -> Option<Vec<u8>> {
    let decoded = hex::decode(text.trim()).ok()?;
    (decoded.len() == bytes).then_some(decoded)
}

/// `--pubkey` is either 64 hex characters or a file holding exactly one hex line.
fn load_pubkey(arg: &str) -> Result<Vec<u8>, Refusal> {
    if let Some(key) = hex_exact(arg, 32) {
        return Ok(key);
    }
    let raw = read_local(Path::new(arg), "public key", MAX_SMALL_BYTES)?;
    let text = std::str::from_utf8(&raw)
        .map_err(|_| Refusal { code: "key_invalid", message: "public key is not UTF-8".into() })?;
    let lines: Vec<&str> =
        text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).collect();
    match lines.as_slice() {
        [one] => hex_exact(one, 32).ok_or(()).or_else(|_| {
            refuse("key_invalid", "public key must be 32 bytes of hex")
        }),
        _ => refuse("key_invalid", "public key file must hold exactly one hex line"),
    }
}

/// `--signature` is either 128 hex characters or a file holding one hex line.
fn load_signature(arg: &str) -> Result<Vec<u8>, Refusal> {
    if let Some(sig) = hex_exact(arg, 64) {
        return Ok(sig);
    }
    let raw = read_local(Path::new(arg), "signature", MAX_SMALL_BYTES)?;
    let text = std::str::from_utf8(&raw).map_err(|_| Refusal {
        code: "signature_invalid",
        message: "signature is not UTF-8".into(),
    })?;
    hex_exact(text, 64).ok_or(()).or_else(|_| {
        refuse("signature_invalid", "signature must be 64 bytes of hex")
    })
}

// ----- manifest verification -----

#[derive(Default)]
struct VerifyOptions {
    manifest: PathBuf,
    signature: Option<String>,
    pubkey: Option<String>,
    artifact: Option<PathBuf>,
    installed: Option<String>,
}

fn str_field<'a>(doc: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    doc.get(key).and_then(Value::as_str)
}

fn check_entry(entry: Option<&Value>, what: &str) -> Result<(String, String, i64), Refusal> {
    let Some(Value::Object(e)) = entry else {
        return refuse("manifest_invalid", format!("manifest {what} is not an object"));
    };
    let file = str_field(e, "file").unwrap_or("");
    if !plain_file_name(file) || !file.to_ascii_lowercase().ends_with(".zip") {
        return refuse(
            "path_traversal",
            format!("manifest {what}.file is not a plain zip file name"),
        );
    }
    let sha = str_field(e, "sha256").unwrap_or("");
    if !is_hex_sha256(sha) {
        return refuse("manifest_invalid", format!("manifest {what}.sha256 is not a 64-hex sha256"));
    }
    match e.get("size").and_then(strict_i64) {
        Some(size) if size >= 0 => Ok((file.to_owned(), sha.to_owned(), size)),
        _ => refuse("manifest_invalid", format!("manifest {what}.size is not a byte count")),
    }
}

fn version_of(doc: &Map<String, Value>, key: &str) -> Result<(String, VersionKey), Refusal> {
    let text = str_field(doc, key).unwrap_or("");
    match version_key(text) {
        Some(k) => Ok((text.trim().to_owned(), k)),
        None => refuse("manifest_invalid", format!("manifest {key} is not a version (X.Y.Z)")),
    }
}

/// One artifact the manifest commits to.
struct Expected {
    file: Option<String>,
    sha256: String,
    size: u64,
}

fn verify_manifest(opts: &VerifyOptions) -> Result<Value, Refusal> {
    let Some(pubkey_arg) = opts.pubkey.as_deref() else {
        return refuse("invalid_arguments", "--pubkey is required with --verify-manifest");
    };
    let raw = read_local(&opts.manifest, "manifest", MAX_MANIFEST_BYTES)?;
    let doc = json_strict::parse_object_strict(&raw)
        .map_err(|_| Refusal { code: "manifest_invalid", message: "manifest is not a strict JSON object".into() })?;
    let pubkey = load_pubkey(pubkey_arg)?;

    let sig_bytes = match opts.signature.as_deref() {
        Some(arg) => load_signature(arg)?,
        None => match str_field(&doc, "signature") {
            Some(embedded) => hex_exact(embedded, 64).ok_or(()).or_else(|_| {
                refuse("signature_invalid", "manifest signature is not 64 bytes of hex")
            })?,
            None => return refuse("signature_invalid", "manifest has no signature"),
        },
    };
    let signed = signing::signing_bytes_v1(&Value::Object(doc.clone()))
        .map_err(|e| Refusal { code: "manifest_invalid", message: e.to_string() })?;
    if !signing::verify_ed25519(&pubkey, &signed, &sig_bytes) {
        return refuse(
            "signature_invalid",
            "manifest signature does not verify with the supplied key; do not install from it",
        );
    }

    let installed = match opts.installed.as_deref() {
        Some(v) => match version_key(v) {
            Some(k) => Some((v.trim().to_owned(), k)),
            None => return refuse("invalid_arguments", "--installed is not a version (X.Y.Z)"),
        },
        None => None,
    };

    let mut result = Map::new();
    let expected: Vec<Expected>;
    let latest: String;
    let mut status = "verified";
    let mut message = String::from("manifest signature verified");

    if doc.contains_key("full") {
        // Channel manifest (usage_update.py schema 1).
        if doc.get("schema").and_then(strict_i64) != Some(1) {
            return refuse("manifest_invalid", "unsupported manifest schema (expected 1)");
        }
        let (latest_text, latest_key) = version_of(&doc, "latest")?;
        let (min_text, min_key) = version_of(&doc, "min_supported")?;
        let (file, sha, size) = check_entry(doc.get("full"), "full")?;
        let mut list = vec![Expected { file: Some(file), sha256: sha, size: size as u64 }];
        match doc.get("patches") {
            None => {}
            Some(Value::Array(patches)) => {
                for (i, p) in patches.iter().enumerate() {
                    let what = format!("patches[{i}]");
                    let (file, sha, size) = check_entry(Some(p), &what)?;
                    for key in ["from", "to"] {
                        let ok = p.get(key).and_then(Value::as_str).and_then(version_key).is_some();
                        if !ok {
                            return refuse("manifest_invalid", format!("manifest {what}.{key} is not a version"));
                        }
                    }
                    list.push(Expected { file: Some(file), sha256: sha, size: size as u64 });
                }
            }
            Some(_) => return refuse("manifest_invalid", "manifest patches is not a list"),
        }
        for key in ["notes", "published"] {
            if doc.get(key).is_some_and(|v| !v.is_string()) {
                return refuse("manifest_invalid", format!("manifest {key} is not a string"));
            }
        }
        if let Some((inst_text, inst_key)) = &installed {
            if latest_key < *inst_key {
                return refuse(
                    "downgrade",
                    format!("published {latest_text} is older than installed {inst_text}; downgrades are never applied"),
                );
            }
            if *inst_key < min_key {
                status = "unsupported";
                message = format!("installed {inst_text} is older than the oldest supported version {min_text}; reinstall from the latest full release");
            } else if latest_key == *inst_key {
                status = "up-to-date";
                message = format!("up to date ({inst_text})");
            } else {
                status = "available";
                message = format!("update {latest_text} available (installed {inst_text})");
            }
        }
        let patch = installed.as_ref().and_then(|(current, _)| {
            doc.get("patches")?.as_array()?.iter().find(|p| {
                p["from"].as_str() == Some(current.as_str()) && p["to"].as_str() == Some(latest_text.as_str())
            })
        });
        let (kind, artifact) = patch.map_or(("full", &doc["full"]), |entry| ("patch", entry));
        result.insert("artifact".into(), json!({
            "kind": kind, "file": artifact["file"], "size": artifact["size"], "sha256": artifact["sha256"]
        }));
        for field in ["channel", "required", "rollback_sha", "published", "notes"] {
            if let Some(value) = doc.get(field) {
                result.insert(field.into(), value.clone());
            }
        }
        result.insert("manifest_kind".into(), json!("channel"));
        result.insert("min_supported".into(), json!(min_text));
        latest = latest_text;
        expected = list;
    } else {
        // Native bundle manifest (fw-daemon updater).
        if doc.get("schema").and_then(strict_i64) != Some(1)
            || str_field(&doc, "product") != Some("fleet-watch")
        {
            return refuse("manifest_invalid", "update product or schema mismatch");
        }
        const NATIVE_FIELDS: [&str; 9] = [
            "from_sha256", "from_version", "product", "schema", "sha256", "signature", "size", "target", "version",
        ];
        if let Some(extra) = doc.keys().find(|k| !NATIVE_FIELDS.contains(&k.as_str())) {
            return refuse("manifest_invalid", format!("native manifest has unknown field {extra:?}"));
        }
        let target = format!("{}-{}", fw_core::windows_host::process_arch().target_name(), std::env::consts::OS);
        if str_field(&doc, "target") != Some(target.as_str()) {
            return refuse("manifest_invalid", "update target platform mismatch");
        }
        let (version_text, version_key_) = version_of(&doc, "version")?;
        let (from_text, from_key) = version_of(&doc, "from_version")?;
        if version_key_ <= from_key {
            return refuse(
                "downgrade",
                format!("update {version_text} must increase on from_version {from_text}"),
            );
        }
        if let Some((inst_text, inst_key)) = &installed {
            if version_key_ < *inst_key {
                return refuse(
                    "downgrade",
                    format!("update {version_text} is older than installed {inst_text}"),
                );
            }
            if *inst_key != from_key && *inst_key != version_key_ {
                return refuse(
                    "not_applicable",
                    format!("installed {inst_text} is neither from_version {from_text} nor target {version_text}; bundle does not apply"),
                );
            }
            status = if version_key_ == *inst_key { "up-to-date" } else { "available" };
            message = format!("update {version_text} for installed {inst_text}: {status}");
        }
        let sha = str_field(&doc, "sha256").unwrap_or("");
        let size = doc.get("size").and_then(strict_i64);
        if !is_hex_sha256(sha) || size.is_none_or(|s| s <= 0) {
            return refuse("manifest_invalid", "manifest sha256 or size is invalid");
        }
        if !str_field(&doc, "from_sha256").is_some_and(is_hex_sha256) {
            return refuse("manifest_invalid", "manifest from_sha256 is not a 64-hex sha256");
        }
        if str_field(&doc, "from_sha256") == Some(sha) {
            return refuse("manifest_invalid", "manifest sha256 equals from_sha256; bundle changes nothing");
        }
        result.insert("manifest_kind".into(), json!("native"));
        result.insert("from_version".into(), json!(from_text));
        latest = version_text;
        expected = vec![Expected { file: None, sha256: sha.to_owned(), size: size.unwrap_or(0) as u64 }];
    }

    let mut artifact_checked = false;
    if let Some(path) = &opts.artifact {
        let bytes = read_local(path, "artifact", MAX_ARTIFACT_BYTES)?;
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let entry = expected
            .iter()
            .find(|e| e.file.as_deref().is_none_or(|f| f == name))
            .ok_or(())
            .or_else(|_| refuse("artifact_not_in_manifest", "artifact file name is not listed in the manifest"))?;
        if bytes.is_empty() || bytes.len() as u64 != entry.size || sha256_hex(&bytes) != entry.sha256 {
            return refuse("hash_mismatch", "artifact differs from the signed manifest (size or SHA-256)");
        }
        artifact_checked = true;
        result.insert("artifact_sha256".into(), json!(entry.sha256));
    }

    result.insert("ok".into(), json!(true));
    result.insert("schema_version".into(), json!(CLI_SCHEMA_VERSION));
    result.insert("action".into(), json!("verify-manifest"));
    result.insert("signature_valid".into(), json!(true));
    result.insert("artifact_checked".into(), json!(artifact_checked));
    result.insert("latest".into(), json!(latest));
    result.insert("status".into(), json!(status));
    result.insert("message".into(), json!(message));
    result.insert("installed".into(), json!(installed.map(|(t, _)| t)));
    Ok(Value::Object(result))
}

// ----- TUF metadata -----

struct TufOptions {
    dir: PathBuf,
    root: Option<PathBuf>,
    artifact: Option<PathBuf>,
    target: Option<String>,
}

fn verify_tuf(opts: &TufOptions, now: DateTime<Utc>) -> Result<Value, Refusal> {
    if opts.artifact.is_some() != opts.target.is_some() {
        return refuse("invalid_arguments", "--artifact and --target belong together with --verify-tuf");
    }
    let pinned = match &opts.root {
        Some(path) => read_local(path, "TUF root", tuf::MAX_METADATA_BYTES)?,
        None => tuf::EMBEDDED_ROOT.to_vec(),
    };
    let refused = |error: String| Refusal { code: "tuf_invalid", message: error };
    if !tuf::root_is_provisioned(&pinned).map_err(|e| refused(e.to_string()))? {
        return Err(refused(tuf::TufError::Unprovisioned.to_string()));
    }
    let set = tuf::MetadataSet::load(&pinned, |name| {
        match read_local(&opts.dir.join(name), name, tuf::MAX_METADATA_BYTES) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(refusal) if refusal.code == "file_missing" => Ok(None),
            Err(refusal) => Err(std::io::Error::other(refusal.message)),
        }
    })
    .map_err(|e| refused(e.to_string()))?;
    let verified = tuf::verify(&pinned, &set, &tuf::TrustedVersions::default(), now)
        .map_err(|e| refused(e.to_string()))?;
    if let (Some(path), Some(target)) = (&opts.artifact, &opts.target) {
        let bytes = read_local(path, "artifact", MAX_ARTIFACT_BYTES)?;
        verified
            .check(target, bytes.len() as u64, &Sha256::digest(&bytes).into())
            .map_err(|e| Refusal { code: "hash_mismatch", message: e.to_string() })?;
    }
    Ok(json!({
        "ok": true,
        "schema_version": CLI_SCHEMA_VERSION,
        "action": "verify-tuf",
        "versions": verified.versions,
        "targets": verified.targets.keys().collect::<Vec<_>>(),
        "artifact_checked": opts.artifact.is_some(),
        "message": "TUF metadata verified",
    }))
}

// ----- status -----

fn read_json_object(path: &Path) -> Option<Map<String, Value>> {
    let raw = path_safety::read_bytes_safe(path, None, MAX_MANIFEST_BYTES).ok()?;
    json_strict::parse_object_strict(&raw).ok()
}

fn read_version_file(dir: &Path) -> Option<(String, PathBuf)> {
    let mut candidates = vec![dir.join("VERSION")];
    if let Some(parent) = dir.parent() {
        candidates.insert(0, parent.join("VERSION"));
    }
    candidates.into_iter().find_map(|p| {
        let raw = path_safety::read_bytes_safe(&p, None, 256).ok()?;
        let text = String::from_utf8(raw).ok()?.trim().to_owned();
        version_key(&text).map(|_| (text, p))
    })
}

fn run_status(dir: &Path, state_path: Option<&Path>) -> Value {
    let version = read_version_file(dir);
    let config = read_json_object(&dir.join("config.json"));
    let updates = config
        .as_ref()
        .and_then(|c| c.get("updates"))
        .and_then(Value::as_object);
    let channel = updates
        .and_then(|u| u.get("channel"))
        .and_then(Value::as_str)
        .filter(|c| !c.is_empty() && c.len() <= 32 && c.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
        .unwrap_or(DEFAULT_CHANNEL);
    let checks_enabled = updates.and_then(|u| u.get("check")).and_then(Value::as_bool);
    let manifest_configured = updates
        .and_then(|u| u.get("manifest_url"))
        .and_then(Value::as_str)
        .is_some_and(|u| u.trim_start().starts_with("https://"));
    let state_file = state_path.map_or_else(|| dir.join("daemon").join("update_state.json"), Path::to_path_buf);
    let state = read_json_object(&state_file);
    let pick = |key: &str| -> Value {
        state
            .as_ref()
            .and_then(|s| s.get(key))
            .filter(|v| v.is_string() || v.is_null())
            .cloned()
            .unwrap_or(Value::Null)
    };
    let key_present = crate::license::installed_update_key(dir).is_ok();
    json!({
        "ok": true,
        "schema_version": CLI_SCHEMA_VERSION,
        "action": "status",
        "binary_version": PKG_VERSION,
        "installed": version.as_ref().map(|(v, _)| v.as_str()),
        "channel": channel,
        "checks_enabled": checks_enabled,
        "manifest_url_configured": manifest_configured,
        "update_key_present": key_present,
        "last_check": pick("last_check"),
        "last_status": pick("status"),
        "last_latest": pick("latest"),
        "last_message": pick("message"),
        "state_present": state.is_some(),
    })
}

fn status_text(v: &Value) -> String {
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("-").to_owned();
    let b = |k: &str| match v.get(k).and_then(Value::as_bool) {
        Some(true) => "on",
        Some(false) => "off",
        None => "unset",
    };
    format!(
        "installed       : {}\nbinary version  : {}\nchannel         : {}\nchecks          : {}\nupdate key      : {}\nlast check      : {}\nlast status     : {}\nlast message    : {}\n",
        s("installed"),
        s("binary_version"),
        s("channel"),
        b("checks_enabled"),
        if v["update_key_present"] == true { "present" } else { "missing" },
        s("last_check"),
        s("last_status"),
        s("last_message"),
    )
}

// ----- command entry -----

fn usage() -> String {
    format!(
        "Usage: {BINARY_NAME} update --status [--json] [--skill-dir DIR] [--state PATH]\n       \
         {BINARY_NAME} update --verify-manifest PATH --pubkey KEY_OR_HEX [--signature SIG_OR_HEX] [--artifact PATH] [--installed VERSION] [--json]\n       \
         {BINARY_NAME} update --verify-tuf DIR [--tuf-root PATH] [--artifact PATH --target NAME] [--json]\n\n\
         Offline update status, Ed25519 manifest and TUF metadata verification. No network access is performed.\n\
         Fails closed on bad signature, hash mismatch, downgrade or path traversal."
    )
}

fn emit(exit_code: i32, value: &Value, text: String, as_json: bool) -> CliOutput {
    if as_json {
        let rendered = json_strict::to_pretty_sorted_json(value).unwrap_or_default();
        return CliOutput { exit_code, stdout: ensure_trailing_newline(rendered), stderr: String::new() };
    }
    if exit_code == EXIT_OK {
        CliOutput { exit_code, stdout: ensure_trailing_newline(text), stderr: String::new() }
    } else {
        CliOutput { exit_code, stdout: String::new(), stderr: ensure_trailing_newline(text) }
    }
}

pub fn run_update_cmd(args: &[String]) -> CliOutput {
    let json_hint = has_json_flag(args);
    let mut as_json = false;
    let mut status = false;
    let mut verify: Option<VerifyOptions> = None;
    let mut skill_dir: Option<PathBuf> = None;
    let mut state_path: Option<PathBuf> = None;
    let mut signature = None;
    let mut pubkey = None;
    let mut artifact = None;
    let mut installed = None;
    let mut tuf_dir: Option<PathBuf> = None;
    let mut tuf_root = None;
    let mut target = None;

    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        let value = match flag {
            "--verify-manifest" | "--signature" | "--pubkey" | "--pub-key" | "--artifact"
            | "--installed" | "--skill-dir" | "--state" | "--verify-tuf" | "--tuf-root"
            | "--target" => match take_value(args, &mut i, flag) {
                Ok(v) => Some(v.to_owned()),
                Err(e) => return invalid_args(&e, json_hint),
            },
            _ => None,
        };
        match (flag, value) {
            ("--json", _) => as_json = true,
            ("--status", _) => status = true,
            ("--verify-manifest", Some(v)) => {
                verify = Some(VerifyOptions { manifest: PathBuf::from(v), ..VerifyOptions::default() })
            }
            ("--signature", v) => signature = v,
            ("--pubkey" | "--pub-key", v) => pubkey = v,
            ("--artifact", Some(v)) => artifact = Some(PathBuf::from(v)),
            ("--installed", v) => installed = v,
            ("--skill-dir", Some(v)) => skill_dir = Some(PathBuf::from(v)),
            ("--state", Some(v)) => state_path = Some(PathBuf::from(v)),
            ("--verify-tuf", Some(v)) => tuf_dir = Some(PathBuf::from(v)),
            ("--tuf-root", Some(v)) => tuf_root = Some(PathBuf::from(v)),
            ("--target", v) => target = v,
            ("-h" | "--help", _) => return ok_out(usage()),
            (other, _) => return invalid_args(&format!("unknown option for update: {other}"), json_hint),
        }
        i += 1;
    }

    if let Some(dir) = tuf_dir {
        let other_action = status || verify.is_some() || skill_dir.is_some() || state_path.is_some();
        if other_action || signature.is_some() || pubkey.is_some() || installed.is_some() {
            return invalid_args("--verify-tuf takes only --tuf-root, --artifact and --target", json_hint);
        }
        let opts = TufOptions { dir, root: tuf_root, artifact, target };
        return finish_verification("verify-tuf", verify_tuf(&opts, Utc::now()), as_json);
    }
    if tuf_root.is_some() || target.is_some() {
        return invalid_args("--tuf-root and --target require --verify-tuf DIR", json_hint);
    }
    match (status, verify) {
        (true, Some(_)) => invalid_args("--status and --verify-manifest are mutually exclusive", json_hint),
        (false, None) => invalid_args("update requires --status, --verify-manifest PATH or --verify-tuf DIR", json_hint),
        (true, None) => {
            if signature.is_some() || pubkey.is_some() || artifact.is_some() || installed.is_some() {
                return invalid_args("verification options require --verify-manifest", json_hint);
            }
            let dir = skill_dir.unwrap_or_else(default_skill_dir);
            let value = run_status(&dir, state_path.as_deref());
            let text = status_text(&value);
            emit(EXIT_OK, &value, text, as_json)
        }
        (false, Some(mut opts)) => {
            if skill_dir.is_some() || state_path.is_some() {
                return invalid_args("--skill-dir and --state apply only to --status", json_hint);
            }
            opts.signature = signature;
            opts.pubkey = pubkey;
            opts.artifact = artifact;
            opts.installed = installed;
            finish_verification("verify-manifest", verify_manifest(&opts), as_json)
        }
    }
}

fn finish_verification(action: &str, result: Result<Value, Refusal>, as_json: bool) -> CliOutput {
    match result {
        Ok(value) => {
            let message = value["message"].as_str().unwrap_or("ok");
            let text = if action == "verify-manifest" {
                format!("update manifest verified: {message}\n")
            } else {
                format!("{message}\n")
            };
            emit(EXIT_OK, &value, text, as_json)
        }
        Err(r) if r.code == "invalid_arguments" => invalid_args(&r.message, as_json),
        Err(r) => {
            let value = json!({
                "ok": false,
                "schema_version": CLI_SCHEMA_VERSION,
                "action": action,
                "error": { "code": r.code, "message": crate::redact::scrub(&r.message, None) },
            });
            let text = format!("{BINARY_NAME}: update refused ({}): {}", r.code, r.message);
            emit(EXIT_ERROR, &value, text, as_json)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_ordering_matches_semver() {
        let k = |s: &str| version_key(s).unwrap();
        assert!(k("1.2.3") < k("1.10.0"));
        assert!(k("1.0.0-rc.1") < k("1.0.0"));
        assert!(k("1.0.0-alpha") < k("1.0.0-alpha.1"));
        assert!(k("1.0.0-alpha.2") < k("1.0.0-alpha.10"));
        assert!(k("1.0.0-1") < k("1.0.0-a"));
        for bad in ["1.2", "01.2.3", "1.2.3.4", "v1.2.3", "1.2.3-", "1.2.-3x!", ""] {
            assert!(version_key(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn plain_file_names() {
        assert!(plain_file_name("fw-1.0.0.zip"));
        for bad in ["", ".", "..", "../x.zip", "a/b.zip", "a\\b.zip", "C:x.zip", "..."] {
            assert!(!plain_file_name(bad), "{bad}");
        }
    }

    #[test]
    fn hex_helpers() {
        assert!(is_hex_sha256(&"a".repeat(64)));
        assert!(!is_hex_sha256(&"A".repeat(64)));
        assert!(!is_hex_sha256("abc"));
        assert!(hex_exact("zz", 1).is_none());
        assert_eq!(hex_exact(" 0a ", 1), Some(vec![10]));
    }

    #[test]
    fn parent_components_rejected() {
        let err = read_local(Path::new("a/../b"), "manifest", 10).unwrap_err();
        assert_eq!(err.code, "path_traversal");
    }

    /// Metadata written by `tools/tuf_sign.py`; it lists only `example/payload`.
    const TUF_FILES: [(&str, &[u8]); 4] = [
        ("root.json", include_bytes!("../../fw-core/src/tuf/fixtures/root.json")),
        ("timestamp.json", include_bytes!("../../fw-core/src/tuf/fixtures/timestamp.json")),
        ("snapshot.json", include_bytes!("../../fw-core/src/tuf/fixtures/snapshot.json")),
        ("targets.json", include_bytes!("../../fw-core/src/tuf/fixtures/targets.json")),
    ];

    /// The caller removes the returned directory.
    fn tuf_repo(name: &str) -> TufOptions {
        let dir = std::env::temp_dir().join(format!("fw-cli-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, bytes) in TUF_FILES {
            std::fs::write(dir.join(name), bytes).unwrap();
        }
        let root = Some(dir.join("root.json"));
        TufOptions { dir, root, artifact: None, target: None }
    }

    #[test]
    fn update_tuf_checks_metadata_and_the_named_artifact() {
        let now: DateTime<Utc> = "2027-01-01T00:00:00Z".parse().unwrap();
        let mut opts = tuf_repo("tuf-check");
        let value = verify_tuf(&opts, now).unwrap();
        assert_eq!(value["targets"], json!(["example/payload"]));
        assert_eq!(value["artifact_checked"], false);

        let artifact = opts.dir.join("payload");
        std::fs::write(&artifact, "example payload").unwrap();
        opts.artifact = Some(artifact.clone());
        assert_eq!(verify_tuf(&opts, now).unwrap_err().code, "invalid_arguments");
        opts.target = Some("example/payload".into());
        assert_eq!(verify_tuf(&opts, now).unwrap()["artifact_checked"], true);
        std::fs::write(&artifact, "changed").unwrap();
        assert_eq!(verify_tuf(&opts, now).unwrap_err().code, "hash_mismatch");

        let late: DateTime<Utc> = "2031-01-01T00:00:00Z".parse().unwrap();
        assert_eq!(verify_tuf(&opts, late).unwrap_err().code, "tuf_invalid");
        std::fs::remove_file(opts.dir.join("snapshot.json")).unwrap();
        assert_eq!(verify_tuf(&opts, now).unwrap_err().code, "tuf_invalid");
        std::fs::remove_dir_all(&opts.dir).unwrap();
    }

    #[test]
    fn update_tuf_options_belong_to_verify_tuf() {
        let run = |args: &[&str]| {
            run_update_cmd(&args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>())
        };
        for args in [
            &["--status", "--tuf-root", "r"][..],
            &["--status", "--target", "t"],
            &["--verify-tuf", "d", "--status"],
            &["--verify-tuf", "d", "--pubkey", "k"],
            &["--verify-tuf", "d", "--target", "t"],
        ] {
            let output = run(args);
            assert_ne!(output.exit_code, EXIT_OK, "{args:?}");
            assert!(!output.stderr.contains("update refused"), "{args:?}: {}", output.stderr);
        }
        // This build ships a root without keys, so it trusts no metadata by itself.
        let opts = tuf_repo("tuf-options");
        let output = run(&["--verify-tuf", opts.dir.to_str().unwrap(), "--json"]);
        assert_eq!(output.exit_code, EXIT_ERROR);
        assert!(output.stdout.contains("tuf_invalid"), "{}", output.stdout);
        std::fs::remove_dir_all(&opts.dir).unwrap();
    }
}
