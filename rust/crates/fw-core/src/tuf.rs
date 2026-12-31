//! Offline verifier for TUF 1.0.31 metadata: `root`, `timestamp`, `snapshot` and `targets`.
//!
//! The caller supplies every file, so this module never opens a file or a connection. The
//! pinned root is trusted because it is compiled in. Every later root must be signed by a
//! threshold of both its predecessor and itself. Delegated targets are refused, not ignored.
//!
//! Signatures cover the canonical JSON that [`crate::signing::signing_bytes_v1`] and
//! `tools/tuf_sign.py` produce. OLPC canonical JSON differs from it only for control
//! characters and non-integer numbers, so metadata that contains either is refused.
use crate::{
    json::{Limits, parse_strict},
    peer_envelope::{decode_hex_exact, encode_hex, sha256_raw},
    signing::{signing_bytes_v1, verify_ed25519},
};
use chrono::{DateTime, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

/// The root metadata compiled into this build.
pub const EMBEDDED_ROOT: &[u8] = include_bytes!("../../../assets/tuf_root.json");
/// Largest accepted metadata file.
pub const MAX_METADATA_BYTES: usize = 256 * 1024;
/// Most root rotations one verification follows.
pub const MAX_ROOT_ROTATIONS: usize = 64;
const MAX_METADATA_DEPTH: usize = 16;
const SPEC_MAJOR: &str = "1";
const EXPIRES_FORMAT: &str = "%Y-%m-%dT%H:%M:%SZ";
const TIMESTAMP_FILE: &str = "timestamp.json";
const SNAPSHOT_FILE: &str = "snapshot.json";
const TARGETS_FILE: &str = "targets.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    Root,
    Timestamp,
    Snapshot,
    Targets,
}

impl Role {
    pub const ALL: [Self; 4] = [Self::Root, Self::Timestamp, Self::Snapshot, Self::Targets];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Timestamp => "timestamp",
            Self::Snapshot => "snapshot",
            Self::Targets => "targets",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TufError {
    /// The pinned root names no keys, so no metadata can be trusted.
    Unprovisioned,
    Malformed { role: Role, reason: &'static str },
    BelowThreshold { role: Role, valid: usize, threshold: usize },
    /// A root chain must advance by exactly one version per file.
    RootGap { expected: u64, offered: u64 },
    Rollback { role: Role, trusted: u64, offered: u64 },
    Expired { role: Role, expires: DateTime<Utc> },
    /// A file is not the one its parent metadata names.
    Mismatch { role: Role, reason: &'static str },
    UnknownTarget(String),
    TargetMismatch(String),
}

impl std::fmt::Display for TufError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unprovisioned => write!(f, "this build has no provisioned TUF root"),
            Self::Malformed { role, reason } => write!(f, "invalid {} metadata: {reason}", role.name()),
            Self::BelowThreshold { role, valid, threshold } => {
                write!(f, "{} metadata has {valid} of {threshold} required signatures", role.name())
            }
            Self::RootGap { expected, offered } => {
                write!(f, "root version {offered} does not follow; expected {expected}")
            }
            Self::Rollback { role, trusted, offered } => {
                write!(f, "{} version {offered} is older than trusted version {trusted}", role.name())
            }
            Self::Expired { role, expires } => {
                write!(f, "{} metadata expired at {}", role.name(), expires.format(EXPIRES_FORMAT))
            }
            Self::Mismatch { role, reason } => {
                write!(f, "{} metadata does not match its parent: {reason}", role.name())
            }
            Self::UnknownTarget(name) => write!(f, "target {name} is not in the signed targets"),
            Self::TargetMismatch(name) => write!(f, "target {name} differs from its signed digest"),
        }
    }
}
impl std::error::Error for TufError {}

impl From<TufError> for io::Error {
    fn from(error: TufError) -> Self {
        Self::new(io::ErrorKind::InvalidData, error)
    }
}

type Result<T> = std::result::Result<T, TufError>;

/// Highest versions this installation has accepted. All zero means a first use.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustedVersions {
    pub root: u64,
    pub timestamp: u64,
    pub snapshot: u64,
    pub targets: u64,
}

/// The files of one repository state, as raw bytes.
#[derive(Debug, Clone, Default)]
pub struct MetadataSet {
    /// Every root after the pinned one, oldest first.
    pub roots: Vec<Vec<u8>>,
    pub timestamp: Vec<u8>,
    pub snapshot: Vec<u8>,
    pub targets: Vec<u8>,
}

impl MetadataSet {
    /// Collects `timestamp.json`, `snapshot.json`, `targets.json` and each `N.root.json`
    /// after the pinned root. `read` returns `None` for a missing file and should refuse
    /// one that is larger than [`MAX_METADATA_BYTES`].
    pub fn load(
        pinned_root: &[u8],
        mut read: impl FnMut(&str) -> io::Result<Option<Vec<u8>>>,
    ) -> io::Result<Self> {
        let mut version = root_version(pinned_root)?;
        let mut roots = Vec::new();
        while roots.len() < MAX_ROOT_ROTATIONS {
            version = version.saturating_add(1);
            let Some(root) = read(&format!("{version}.root.json"))? else {
                break;
            };
            roots.push(root);
        }
        let mut required = |name: &str| {
            read(name)?.ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, format!("missing TUF metadata {name}"))
            })
        };
        Ok(Self {
            roots,
            timestamp: required(TIMESTAMP_FILE)?,
            snapshot: required(SNAPSHOT_FILE)?,
            targets: required(TARGETS_FILE)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetFile {
    pub length: u64,
    pub sha256: [u8; 32],
}

/// Targets whose whole metadata chain verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedTargets {
    /// Persist these before trusting a later metadata set.
    pub versions: TrustedVersions,
    pub targets: BTreeMap<String, TargetFile>,
}

impl VerifiedTargets {
    pub fn check(&self, name: &str, length: u64, sha256: &[u8; 32]) -> Result<()> {
        let expected = self
            .targets
            .get(name)
            .ok_or_else(|| TufError::UnknownTarget(name.to_owned()))?;
        if expected.length != length || expected.sha256 != *sha256 {
            return Err(TufError::TargetMismatch(name.to_owned()));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RoleKeys {
    keys: BTreeMap<String, [u8; 32]>,
    threshold: usize,
}

/// A root whose signatures were already checked, or the compiled-in root.
#[derive(Debug, Clone)]
struct Root {
    version: u64,
    expires: DateTime<Utc>,
    roles: BTreeMap<Role, RoleKeys>,
}

struct Envelope {
    role: Role,
    signed: Map<String, Value>,
    message: Vec<u8>,
    signatures: BTreeMap<String, [u8; 64]>,
}

fn malformed(role: Role, reason: &'static str) -> TufError {
    TufError::Malformed { role, reason }
}

/// Refuses the two inputs whose encodings differ between canonical JSON dialects.
fn canonical_subset(value: &Value) -> bool {
    match value {
        Value::String(s) => !s.chars().any(char::is_control),
        Value::Number(n) => n.as_u64().is_some(),
        Value::Array(items) => items.iter().all(canonical_subset),
        Value::Object(map) => map
            .iter()
            .all(|(k, v)| !k.chars().any(char::is_control) && canonical_subset(v)),
        Value::Null | Value::Bool(_) => true,
    }
}

fn positive(role: Role, map: &Map<String, Value>, key: &str, reason: &'static str) -> Result<u64> {
    map.get(key)
        .and_then(Value::as_u64)
        .filter(|v| *v > 0)
        .ok_or_else(|| malformed(role, reason))
}

fn object<'a>(
    role: Role,
    map: &'a Map<String, Value>,
    key: &str,
    reason: &'static str,
) -> Result<&'a Map<String, Value>> {
    map.get(key)
        .and_then(Value::as_object)
        .ok_or_else(|| malformed(role, reason))
}

fn canonical(role: Role, value: &Value) -> Result<Vec<u8>> {
    signing_bytes_v1(value).map_err(|_| malformed(role, "cannot canonicalize"))
}

impl Envelope {
    fn parse(role: Role, bytes: &[u8]) -> Result<Self> {
        let limits = Limits { max_bytes: MAX_METADATA_BYTES, max_depth: MAX_METADATA_DEPTH };
        let doc = parse_strict(bytes, limits).map_err(|_| malformed(role, "invalid JSON"))?;
        if !canonical_subset(&doc) {
            return Err(malformed(role, "control character or non-integer number"));
        }
        let signed = doc.get("signed").ok_or_else(|| malformed(role, "missing signed"))?;
        // `signing_bytes_v1` drops a top-level `signature` member. Refuse one instead of
        // accepting a field that no signature covers.
        if signed.get("signature").is_some() {
            return Err(malformed(role, "unsigned member in signed"));
        }
        let message = canonical(role, signed)?;
        let signed = signed
            .as_object()
            .cloned()
            .ok_or_else(|| malformed(role, "signed is not an object"))?;
        if signed.get("_type").and_then(Value::as_str) != Some(role.name()) {
            return Err(malformed(role, "wrong _type"));
        }
        let spec = signed.get("spec_version").and_then(Value::as_str).unwrap_or_default();
        if spec.split('.').next() != Some(SPEC_MAJOR) {
            return Err(malformed(role, "unsupported spec_version"));
        }
        let mut signatures = BTreeMap::new();
        for entry in doc
            .get("signatures")
            .and_then(Value::as_array)
            .ok_or_else(|| malformed(role, "missing signatures"))?
        {
            let field = |key| entry.get(key).and_then(Value::as_str);
            let (Some(id), Some(sig)) = (field("keyid"), field("sig")) else {
                return Err(malformed(role, "invalid signature entry"));
            };
            // An unreadable signature never verifies, so one bad signer cannot block the rest.
            let sig = decode_hex_exact::<64>(sig).unwrap_or([0; 64]);
            if signatures.insert(id.to_owned(), sig).is_some() {
                return Err(malformed(role, "duplicate signature keyid"));
            }
        }
        Ok(Self { role, signed, message, signatures })
    }

    fn version(&self) -> Result<u64> {
        positive(self.role, &self.signed, "version", "invalid version")
    }

    fn expires(&self) -> Result<DateTime<Utc>> {
        self.signed
            .get("expires")
            .and_then(Value::as_str)
            .and_then(|s| NaiveDateTime::parse_from_str(s, EXPIRES_FORMAT).ok())
            .map(|t| t.and_utc())
            .ok_or_else(|| malformed(self.role, "invalid expires"))
    }

    fn check_expiry(&self, now: DateTime<Utc>) -> Result<()> {
        not_expired(self.role, self.expires()?, now)
    }

    /// Counts distinct public keys, so one key listed twice cannot meet a threshold alone.
    fn check_signatures(&self, signer: &RoleKeys) -> Result<()> {
        let valid: BTreeSet<[u8; 32]> = signer
            .keys
            .iter()
            .filter(|(id, key)| {
                self.signatures
                    .get(*id)
                    .is_some_and(|sig| verify_ed25519(*key, &self.message, sig))
            })
            .map(|(_, key)| *key)
            .collect();
        if signer.threshold == 0 || valid.len() < signer.threshold {
            return Err(TufError::BelowThreshold {
                role: self.role,
                valid: valid.len(),
                threshold: signer.threshold,
            });
        }
        Ok(())
    }
}

fn not_expired(role: Role, expires: DateTime<Utc>, now: DateTime<Utc>) -> Result<()> {
    if expires <= now {
        return Err(TufError::Expired { role, expires });
    }
    Ok(())
}

fn not_older(role: Role, trusted: u64, offered: u64) -> Result<()> {
    if offered < trusted {
        return Err(TufError::Rollback { role, trusted, offered });
    }
    Ok(())
}

impl Root {
    fn parse(envelope: &Envelope) -> Result<Self> {
        let role = Role::Root;
        let signed = &envelope.signed;
        let mut keys = BTreeMap::new();
        for (id, key) in object(role, signed, "keys", "missing keys")? {
            let text = |k: &str| key.get(k).and_then(Value::as_str);
            let public = key
                .pointer("/keyval/public")
                .and_then(Value::as_str)
                .and_then(|s| decode_hex_exact::<32>(s).ok());
            let (Some("ed25519"), Some("ed25519"), Some(public)) =
                (text("keytype"), text("scheme"), public)
            else {
                return Err(malformed(role, "unsupported key"));
            };
            if encode_hex(&sha256_raw(&canonical(role, key)?)) != *id {
                return Err(malformed(role, "keyid is not the digest of its key"));
            }
            keys.insert(id.clone(), public);
        }
        let listed = object(role, signed, "roles", "missing roles")?;
        if listed.len() != Role::ALL.len() {
            return Err(malformed(role, "root must define exactly four roles"));
        }
        let mut roles = BTreeMap::new();
        for named in Role::ALL {
            let entry = object(role, listed, named.name(), "missing role")?;
            let threshold = positive(role, entry, "threshold", "invalid threshold")?;
            let ids = entry
                .get("keyids")
                .and_then(Value::as_array)
                .ok_or_else(|| malformed(role, "missing keyids"))?;
            let mut signer = BTreeMap::new();
            for id in ids {
                let id = id.as_str().ok_or_else(|| malformed(role, "invalid keyid"))?;
                let key = keys
                    .get(id)
                    .ok_or_else(|| malformed(role, "role names an unknown key"))?;
                if signer.insert(id.to_owned(), *key).is_some() {
                    return Err(malformed(role, "duplicate role keyid"));
                }
            }
            let threshold = usize::try_from(threshold).unwrap_or(usize::MAX);
            // Only an unprovisioned root, which lists no keys at all, may be unsatisfiable.
            if threshold > signer.len() && !keys.is_empty() {
                return Err(malformed(role, "threshold exceeds the role's keys"));
            }
            roles.insert(named, RoleKeys { keys: signer, threshold });
        }
        Ok(Self { version: envelope.version()?, expires: envelope.expires()?, roles })
    }

    fn signer(&self, role: Role) -> &RoleKeys {
        &self.roles[&role]
    }

    fn provisioned(&self) -> bool {
        self.roles.values().all(|r| !r.keys.is_empty())
    }
}

/// True when `root` names keys for every role, so [`verify`] can succeed with it.
pub fn root_is_provisioned(root: &[u8]) -> Result<bool> {
    Ok(Root::parse(&Envelope::parse(Role::Root, root)?)?.provisioned())
}

/// Version of the root in `bytes`. Its signatures are not checked.
pub fn root_version(bytes: &[u8]) -> Result<u64> {
    Envelope::parse(Role::Root, bytes)?.version()
}

/// Follows `metadata.roots` from the pinned root. Returns the newest root and the versions
/// that still bind the other roles.
fn latest_root(
    pinned: &[u8],
    metadata: &MetadataSet,
    mut trusted: TrustedVersions,
) -> Result<(Root, TrustedVersions)> {
    let mut root = Root::parse(&Envelope::parse(Role::Root, pinned)?)?;
    if !root.provisioned() {
        return Err(TufError::Unprovisioned);
    }
    if metadata.roots.len() > MAX_ROOT_ROTATIONS {
        return Err(malformed(Role::Root, "too many root rotations"));
    }
    for bytes in &metadata.roots {
        let envelope = Envelope::parse(Role::Root, bytes)?;
        envelope.check_signatures(root.signer(Role::Root))?;
        let next = Root::parse(&envelope)?;
        envelope.check_signatures(next.signer(Role::Root))?;
        let expected = root.version.saturating_add(1);
        if next.version != expected {
            return Err(TufError::RootGap { expected, offered: next.version });
        }
        // Spec 5.3.11: replacing the timestamp or snapshot keys recovers from a compromised
        // key that signed a huge version. Only a rotation not seen before may do that.
        if next.version > trusted.root
            && [Role::Timestamp, Role::Snapshot]
                .iter()
                .any(|r| next.signer(*r) != root.signer(*r))
        {
            trusted.timestamp = 0;
            trusted.snapshot = 0;
        }
        // A replayed root must never clear the targets rollback floor.
        if next.version > trusted.root
            && next.signer(Role::Targets).keys != root.signer(Role::Targets).keys
        {
            trusted.targets = 0;
        }
        root = next;
    }
    not_older(Role::Root, trusted.root, root.version)?;
    Ok((root, trusted))
}

/// Reads the `meta` entry that pins `file`, and requires `bytes` to match it.
fn check_pin(parent: &Envelope, file: &str, child: Role, bytes: &[u8]) -> Result<u64> {
    let meta = object(parent.role, &parent.signed, "meta", "missing meta")?;
    let entry = object(parent.role, meta, file, "missing meta entry")?;
    let version = positive(parent.role, entry, "version", "invalid meta version")?;
    let digest = entry
        .get("hashes")
        .and_then(|h| h.get("sha256"))
        .and_then(Value::as_str)
        .and_then(|s| decode_hex_exact::<32>(s).ok())
        .ok_or_else(|| malformed(parent.role, "missing sha256 of a pinned file"))?;
    if let Some(length) = entry.get("length")
        && length.as_u64() != Some(bytes.len() as u64)
    {
        return Err(TufError::Mismatch { role: child, reason: "length" });
    }
    if sha256_raw(bytes) != digest {
        return Err(TufError::Mismatch { role: child, reason: "sha256" });
    }
    Ok(version)
}

/// Verifies signatures, version and expiry of a file its parent already pinned.
fn verify_pinned(
    root: &Root,
    role: Role,
    bytes: &[u8],
    pinned: u64,
    trusted: u64,
    now: DateTime<Utc>,
) -> Result<Envelope> {
    let envelope = Envelope::parse(role, bytes)?;
    envelope.check_signatures(root.signer(role))?;
    let version = envelope.version()?;
    if version != pinned {
        return Err(TufError::Mismatch { role, reason: "version" });
    }
    not_older(role, trusted, version)?;
    envelope.check_expiry(now)?;
    Ok(envelope)
}

fn parse_targets(envelope: &Envelope) -> Result<BTreeMap<String, TargetFile>> {
    let role = Role::Targets;
    if envelope.signed.contains_key("delegations") {
        return Err(malformed(role, "delegations are not supported"));
    }
    object(role, &envelope.signed, "targets", "missing targets")?
        .iter()
        .map(|(name, entry)| {
            let sha256 = entry
                .pointer("/hashes/sha256")
                .and_then(Value::as_str)
                .and_then(|s| decode_hex_exact::<32>(s).ok());
            match (entry.get("length").and_then(Value::as_u64), sha256) {
                (Some(length), Some(sha256)) => Ok((name.clone(), TargetFile { length, sha256 })),
                _ => Err(malformed(role, "invalid target entry")),
            }
        })
        .collect()
}

/// Runs the client workflow of TUF 1.0.31 section 5 on files that were already fetched.
///
/// `pinned_root` is trusted as given. `trusted` holds the versions a previous call returned,
/// and `now` is the fixed start time that every expiry is compared with.
pub fn verify(
    pinned_root: &[u8],
    metadata: &MetadataSet,
    trusted: &TrustedVersions,
    now: DateTime<Utc>,
) -> Result<VerifiedTargets> {
    let (root, trusted) = latest_root(pinned_root, metadata, *trusted)?;
    not_expired(Role::Root, root.expires, now)?;

    let timestamp = Envelope::parse(Role::Timestamp, &metadata.timestamp)?;
    timestamp.check_signatures(root.signer(Role::Timestamp))?;
    let timestamp_version = timestamp.version()?;
    not_older(Role::Timestamp, trusted.timestamp, timestamp_version)?;
    timestamp.check_expiry(now)?;

    let snapshot_version = check_pin(&timestamp, SNAPSHOT_FILE, Role::Snapshot, &metadata.snapshot)?;
    let snapshot = verify_pinned(
        &root,
        Role::Snapshot,
        &metadata.snapshot,
        snapshot_version,
        trusted.snapshot,
        now,
    )?;

    let targets_version = check_pin(&snapshot, TARGETS_FILE, Role::Targets, &metadata.targets)?;
    let targets = verify_pinned(
        &root,
        Role::Targets,
        &metadata.targets,
        targets_version,
        trusted.targets,
        now,
    )?;

    Ok(VerifiedTargets {
        versions: TrustedVersions {
            root: root.version,
            timestamp: timestamp_version,
            snapshot: snapshot_version,
            targets: targets_version,
        },
        targets: parse_targets(&targets)?,
    })
}

#[cfg(test)]
mod tests;
