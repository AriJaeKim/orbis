use super::{Result, UNAVAILABLE, canonical::*, limits::*};
use crate::storage;
use fw_core::signing::{EMBEDDED_UPDATE_KEY, verify_ed25519};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

const FRAME_BYTES: usize = env!("ORBIS_GOLDEN_FRAME").len();
#[used]
static FRAME: [u8; FRAME_BYTES] = *env!("ORBIS_GOLDEN_FRAME").as_bytes().first_chunk().unwrap();

pub fn retain() {
    std::hint::black_box(&FRAME);
}

const SIDECAR: &str = "golden-artifacts.json";
const DAEMON: &str = "fw-daemon";
const CLI: &str = "fw-golden";
const WORKER: &str = "fw-golden-worker";
const MAX_BINARY_BYTES: usize = 512 << 20;
const SIGNATURE_HEX_LEN: usize = 128;
const TARGET: &str = env!("ORBIS_BUILD_TARGET");
const COMMIT: &str = env!("ORBIS_BUILD_COMMIT");

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Artifact {
    file: String,
    bytes: u64,
    sha256: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Signed {
    version: u32,
    kind: String,
    commit_sha: String,
    clean: bool,
    target: String,
    profile: String,
    protocol: u32,
    artifacts: BTreeMap<String, Artifact>,
    signature: String,
}

pub struct Build {
    pub trust: &'static str,
    pub commit: Option<String>,
    pub manifest: Option<String>,
    pub cli: String,
    pub worker: String,
}

pub struct Install {
    pub build: Build,
    #[cfg(target_os = "linux")]
    pub image: Vec<u8>,
}

fn name(bin: &str) -> String {
    format!("{bin}{}", std::env::consts::EXE_SUFFIX)
}

fn verify(raw: &[u8]) -> Result<Signed> {
    let value = trace(raw, MAX_GOLDEN_BODY_BYTES)?;
    let s: Signed = serde_json::from_value(value).map_err(|_| UNAVAILABLE)?;
    if encode(&s)? != raw
        || s.kind != "orbis-golden"
        || s.version != VERSION
        || s.protocol != VERSION
        || !s.clean
        || COMMIT.is_empty()
        || s.commit_sha != COMMIT
        || s.target != TARGET
        || !matches!(
            s.profile.as_str(),
            "headless" | "barebones" | "essential" | "full"
        )
        || !hex_string(&s.signature, SIGNATURE_HEX_LEN)
        || s.artifacts.len() != [DAEMON, CLI, WORKER].len()
    {
        return Err(UNAVAILABLE);
    }
    let pubkey = std::str::from_utf8(EMBEDDED_UPDATE_KEY)
        .map_err(|_| UNAVAILABLE)?
        .trim();
    let key = hex::decode(pubkey).map_err(|_| UNAVAILABLE)?;
    let signature = hex::decode(&s.signature).map_err(|_| UNAVAILABLE)?;
    if !verify_ed25519(&key, &excluding(&s, "signature")?, &signature) {
        return Err(UNAVAILABLE);
    }
    Ok(s)
}

fn read(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let (bytes, permissions) =
        storage::read_with_permissions(path, limit).map_err(|_| UNAVAILABLE)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        const GROUP_OR_WORLD_WRITE: u32 = 0o022;
        if permissions.mode() & GROUP_OR_WORLD_WRITE != 0 {
            return Err(UNAVAILABLE);
        }
    }
    #[cfg(not(unix))]
    let _ = permissions;
    Ok(bytes)
}

fn binary(dir: &Path, bin: &str, signed: Option<&Signed>) -> Result<Vec<u8>> {
    let file = name(bin);
    let bytes = read(&dir.join(&file), MAX_BINARY_BYTES)?;
    // Use the same retained array as the handshake. Avoid a second literal frame.
    // Slice the sentinels at runtime to keep a single copy in stripped binaries.
    let frame = std::hint::black_box(&FRAME[..]);
    let start = frame.iter().position(|&b| b == b'{').ok_or(UNAVAILABLE)?;
    let end = frame.iter().rposition(|&b| b == b'}').ok_or(UNAVAILABLE)?;
    if [frame, &frame[..start], &frame[end + 1..]]
        .iter()
        .any(|needle| memchr::memmem::find_iter(&bytes, needle).count() != 1)
    {
        return Err(UNAVAILABLE);
    }
    if let Some(s) = signed {
        let entry = s.artifacts.get(bin).ok_or(UNAVAILABLE)?;
        if entry.file != file || entry.bytes != bytes.len() as u64 || entry.sha256 != hash(&bytes) {
            return Err(UNAVAILABLE);
        }
    }
    Ok(bytes)
}

pub fn check(local: bool) -> Result<Install> {
    let current = std::env::current_exe().map_err(|_| UNAVAILABLE)?;
    let dir = current.parent().ok_or(UNAVAILABLE)?;
    if current != dir.join(name(CLI)) || local != COMMIT.is_empty() {
        return Err(UNAVAILABLE);
    }
    let (signed, manifest) = if local {
        if dir.join(SIDECAR).try_exists().map_err(|_| UNAVAILABLE)? {
            return Err(UNAVAILABLE);
        }
        (None, None)
    } else {
        let raw = read(&dir.join(SIDECAR), MAX_GOLDEN_BODY_BYTES)?;
        let s = verify(&raw).map_err(|_| UNAVAILABLE)?;
        binary(dir, DAEMON, Some(&s))?;
        (Some(s), Some(hash(&raw)))
    };
    let cli = hash(&binary(dir, CLI, signed.as_ref())?);
    #[cfg(target_os = "linux")]
    {
        use std::io::Read;
        let mut running = Vec::new();
        std::fs::File::open("/proc/self/exe")
            .and_then(|f| {
                f.take(MAX_BINARY_BYTES as u64 + 1)
                    .read_to_end(&mut running)
            })
            .map_err(|_| UNAVAILABLE)?;
        if hash(&running) != cli {
            return Err(UNAVAILABLE);
        }
    }
    let image = binary(dir, WORKER, signed.as_ref())?;
    let build = Build {
        trust: if local {
            "local_unverified"
        } else {
            "verified_install"
        },
        commit: signed.map(|s| s.commit_sha),
        manifest,
        cli,
        worker: hash(&image),
    };
    Ok(Install {
        build,
        #[cfg(target_os = "linux")]
        image,
    })
}

#[cfg(target_os = "linux")]
pub fn handshake() -> &'static [u8] {
    &FRAME
}
