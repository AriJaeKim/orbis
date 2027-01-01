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
pub(crate) const MAX_BINARY_BYTES: usize = 512 << 20;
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

fn verify(raw: &[u8], commit: &str, public_key: &[u8]) -> Result<Signed> {
    let value = trace(raw, MAX_GOLDEN_BODY_BYTES)?;
    let s: Signed = serde_json::from_value(value).map_err(|_| UNAVAILABLE)?;
    if encode(&s)? != raw
        || s.kind != "orbis-golden"
        || s.version != VERSION
        || s.protocol != VERSION
        || !s.clean
        || commit.is_empty()
        || s.commit_sha != commit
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
    let pubkey = std::str::from_utf8(public_key)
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

// Derive both markers at runtime. Extra marker literals in the executable
// would invalidate the release verifier's uniqueness check.
pub(crate) fn frame_markers() -> (&'static [u8], &'static [u8]) {
    let frame = std::hint::black_box(&FRAME[..]);
    let start = frame.iter().position(|&b| b == b'{').expect("build frame");
    let end = frame.iter().rposition(|&b| b == b'}').expect("build frame");
    (&frame[..start], &frame[end + 1..])
}

fn binary(dir: &Path, bin: &str, signed: Option<&Signed>) -> Result<Vec<u8>> {
    let file = name(bin);
    let bytes = read(&dir.join(&file), MAX_BINARY_BYTES)?;
    let (start, end) = frame_markers();
    if [std::hint::black_box(&FRAME[..]), start, end]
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
        if storage::regular_exists_no_follow(&dir.join(SIDECAR)).map_err(|_| UNAVAILABLE)? {
            return Err(UNAVAILABLE);
        }
        (None, None)
    } else {
        let raw = read(&dir.join(SIDECAR), MAX_GOLDEN_BODY_BYTES)?;
        let s = verify(&raw, COMMIT, EMBEDDED_UPDATE_KEY).map_err(|_| UNAVAILABLE)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use std::fs;

    const REV: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn fixture() -> Signed {
        let artifacts = [DAEMON, CLI, WORKER]
            .into_iter()
            .map(|bin| {
                let bytes = [bin.as_bytes(), &FRAME].concat();
                (
                    bin.to_owned(),
                    Artifact {
                        file: name(bin),
                        bytes: bytes.len() as u64,
                        sha256: hash(&bytes),
                    },
                )
            })
            .collect();
        Signed {
            version: VERSION,
            kind: "orbis-golden".into(),
            commit_sha: REV.into(),
            clean: true,
            target: TARGET.into(),
            profile: "full".into(),
            protocol: VERSION,
            artifacts,
            signature: String::new(),
        }
    }

    fn sign(doc: &mut Signed, key: &SigningKey) -> Vec<u8> {
        let sig = key.sign(&excluding(doc, "signature").unwrap());
        doc.signature = hex::encode(sig.to_bytes());
        encode(doc).unwrap()
    }

    #[test]
    fn signature_covers_canonical_sidecar_and_all_artifacts() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let public = hex::encode(key.verifying_key().as_bytes());
        let check = |raw: &[u8]| verify(raw, REV, public.as_bytes());
        let mut doc = fixture();
        let mut raw = sign(&mut doc, &key);
        assert!(check(&raw).is_ok());
        raw.push(b'\n');
        assert!(check(&raw).is_err());
        doc.artifacts.get_mut(WORKER).unwrap().bytes += 1;
        assert!(check(&encode(&doc).unwrap()).is_err());
        assert!(check(&sign(&mut doc, &SigningKey::from_bytes(&[8; 32]))).is_err());
    }

    #[test]
    fn valid_signature_cannot_override_build_identity_or_profile_policy() {
        let key = SigningKey::from_bytes(&[9; 32]);
        let public = hex::encode(key.verifying_key().as_bytes());
        let mut doc = fixture();
        let raw = sign(&mut doc, &key);
        assert!(verify(&raw, &"b".repeat(40), public.as_bytes()).is_err());
        assert!(verify(&raw, "", public.as_bytes()).is_err());
        doc.target.push_str("-wrong");
        assert!(verify(&sign(&mut doc, &key), REV, public.as_bytes()).is_err());
        doc.target = TARGET.into();
        doc.profile = "unknown".into();
        assert!(verify(&sign(&mut doc, &key), REV, public.as_bytes()).is_err());
    }

    #[test]
    fn binary_requires_one_frame_and_matching_signed_bytes() {
        let dir = storage::tests::temp_root("golden-image");
        let path = dir.join(name(CLI));
        let doc = fixture();
        let image = [CLI.as_bytes(), &FRAME].concat();
        fs::write(&path, &image).unwrap();
        assert_eq!(binary(&dir, CLI, Some(&doc)).unwrap(), image);
        for bad in [b"no frame".to_vec(), FRAME.repeat(2)] {
            fs::write(&path, bad).unwrap();
            assert!(binary(&dir, CLI, None).is_err());
        }
        // Same size and valid frame, different executable bytes.
        let swapped = [DAEMON.as_bytes(), &FRAME].concat();
        assert_eq!(swapped.len(), image.len());
        fs::write(&path, swapped).unwrap();
        assert!(binary(&dir, CLI, None).is_ok());
        assert!(binary(&dir, CLI, Some(&doc)).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
