use super::*;
use chrono::TimeZone;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::json;

const PAYLOAD: &[u8] = b"example payload";
const PAYLOAD_NAME: &str = "example/payload";
const FRESH: &str = "2030-01-01T00:00:00Z";
const STALE: &str = "2026-01-01T00:00:00Z";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2027, 1, 1, 0, 0, 0).unwrap()
}

fn key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

fn key_object(key: &SigningKey) -> Value {
    json!({"keytype":"ed25519","scheme":"ed25519","keyval":{"public":encode_hex(key.verifying_key().as_bytes())}})
}

fn key_id(key: &SigningKey) -> String {
    encode_hex(&sha256_raw(&signing_bytes_v1(&key_object(key)).unwrap()))
}

fn sign(signed: Value, seeds: &[u8]) -> Vec<u8> {
    let message = signing_bytes_v1(&signed).unwrap();
    let signatures: Vec<_> = seeds
        .iter()
        .map(|s| json!({"keyid":key_id(&key(*s)),"sig":encode_hex(&key(*s).sign(&message).to_bytes())}))
        .collect();
    serde_json::to_vec(&json!({"signed":signed,"signatures":signatures})).unwrap()
}

/// Root with a 2-of-3 root role. Seed 10 signs timestamp and snapshot, 20 and 21 sign targets.
fn root_signed(version: u64, root_seeds: [u8; 3], online: u8, expires: &str) -> Value {
    let ids = |seeds: &[u8]| seeds.iter().map(|s| key_id(&key(*s))).collect::<Vec<_>>();
    let keys: Map<String, Value> = root_seeds
        .iter()
        .chain(&[online, 20, 21])
        .map(|s| (key_id(&key(*s)), key_object(&key(*s))))
        .collect();
    json!({"_type":"root","spec_version":"1.0.31","version":version,"expires":expires,
        "consistent_snapshot":false,"keys":keys,"roles":{
            "root":{"keyids":ids(&root_seeds),"threshold":2},
            "timestamp":{"keyids":ids(&[online]),"threshold":1},
            "snapshot":{"keyids":ids(&[online]),"threshold":1},
            "targets":{"keyids":ids(&[20, 21]),"threshold":2}}})
}

fn pinned() -> Vec<u8> {
    sign(root_signed(1, [1, 2, 3], 10, FRESH), &[1, 2])
}

struct Repo {
    versions: [u64; 3],
    expires: [&'static str; 3],
    online: u8,
    target_seeds: &'static [u8],
}

impl Default for Repo {
    fn default() -> Self {
        Self { versions: [5, 4, 3], expires: [FRESH; 3], online: 10, target_seeds: &[20, 21] }
    }
}

fn pin(name: &str, version: u64, bytes: &[u8]) -> Value {
    json!({name:{"version":version,"length":bytes.len(),"hashes":{"sha256":encode_hex(&sha256_raw(bytes))}}})
}

impl Repo {
    fn build(&self) -> MetadataSet {
        let [timestamp_v, snapshot_v, targets_v] = self.versions;
        let base = |role: &str, version: u64, expires: &str| {
            json!({"_type":role,"spec_version":"1.0.31","version":version,"expires":expires})
        };
        let mut targets = base("targets", targets_v, self.expires[2]);
        targets["targets"] = json!({PAYLOAD_NAME:{"length":PAYLOAD.len(),"hashes":{"sha256":encode_hex(&sha256_raw(PAYLOAD))}}});
        let targets = sign(targets, self.target_seeds);
        let mut snapshot = base("snapshot", snapshot_v, self.expires[1]);
        snapshot["meta"] = pin("targets.json", targets_v, &targets);
        let snapshot = sign(snapshot, &[self.online]);
        let mut timestamp = base("timestamp", timestamp_v, self.expires[0]);
        timestamp["meta"] = pin("snapshot.json", snapshot_v, &snapshot);
        let timestamp = sign(timestamp, &[self.online]);
        MetadataSet { roots: vec![], timestamp, snapshot, targets }
    }
}

fn trusted(root: u64, timestamp: u64, snapshot: u64, targets: u64) -> TrustedVersions {
    TrustedVersions { root, timestamp, snapshot, targets }
}

fn check(metadata: &MetadataSet, versions: TrustedVersions) -> Result<VerifiedTargets> {
    verify(&pinned(), metadata, &versions, now())
}

#[test]
fn tuf_accepts_a_valid_repository_and_checks_target_bytes() {
    let verified = check(&Repo::default().build(), TrustedVersions::default()).unwrap();
    assert_eq!(verified.versions, trusted(1, 5, 4, 3));
    let digest = sha256_raw(PAYLOAD);
    let length = PAYLOAD.len() as u64;
    assert_eq!(verified.check(PAYLOAD_NAME, length, &digest), Ok(()));
    assert_eq!(verified.check(PAYLOAD_NAME, length + 1, &digest), Err(TufError::TargetMismatch(PAYLOAD_NAME.into())));
    assert_eq!(verified.check(PAYLOAD_NAME, length, &[0; 32]), Err(TufError::TargetMismatch(PAYLOAD_NAME.into())));
    assert_eq!(verified.check("other", length, &digest), Err(TufError::UnknownTarget("other".into())));
    // The same state again is not a rollback.
    assert!(check(&Repo::default().build(), verified.versions).is_ok());
}

#[test]
fn tuf_rejects_expired_metadata_of_every_role() {
    for (index, role) in [Role::Timestamp, Role::Snapshot, Role::Targets].into_iter().enumerate() {
        let mut repo = Repo::default();
        repo.expires[index] = STALE;
        let error = check(&repo.build(), TrustedVersions::default()).unwrap_err();
        assert!(matches!(error, TufError::Expired { role: r, .. } if r == role), "{error}");
    }
    let old_root = sign(root_signed(1, [1, 2, 3], 10, STALE), &[1, 2]);
    let error = verify(&old_root, &Repo::default().build(), &TrustedVersions::default(), now()).unwrap_err();
    assert!(matches!(error, TufError::Expired { role: Role::Root, .. }));
}

#[test]
fn tuf_rejects_rollback_of_timestamp_snapshot_and_targets() {
    for (versions, role) in [
        (trusted(1, 6, 4, 3), Role::Timestamp),
        (trusted(1, 5, 5, 3), Role::Snapshot),
        (trusted(1, 5, 4, 4), Role::Targets),
    ] {
        let error = check(&Repo::default().build(), versions).unwrap_err();
        assert!(matches!(error, TufError::Rollback { role: r, .. } if r == role), "{error}");
    }
    let error = check(&Repo::default().build(), trusted(2, 0, 0, 0)).unwrap_err();
    assert_eq!(error, TufError::Rollback { role: Role::Root, trusted: 2, offered: 1 });
}

#[test]
fn tuf_rejects_mix_and_match_of_individually_valid_files() {
    let old = Repo::default().build();
    let new = Repo { versions: [6, 5, 4], ..Repo::default() }.build();
    let snapshot = MetadataSet { snapshot: old.snapshot.clone(), ..new.clone() };
    let targets = MetadataSet { targets: old.targets.clone(), ..new };
    for (set, role) in [(snapshot, Role::Snapshot), (targets, Role::Targets)] {
        let error = check(&set, TrustedVersions::default()).unwrap_err();
        assert_eq!(error, TufError::Mismatch { role, reason: "sha256" });
    }
}

#[test]
fn tuf_rejects_signatures_below_the_threshold() {
    let error = check(&Repo { target_seeds: &[20], ..Repo::default() }.build(), TrustedVersions::default()).unwrap_err();
    assert_eq!(error, TufError::BelowThreshold { role: Role::Targets, valid: 1, threshold: 2 });
    // A key from another role does not count.
    let error = check(&Repo { target_seeds: &[20, 1], ..Repo::default() }.build(), TrustedVersions::default()).unwrap_err();
    assert_eq!(error, TufError::BelowThreshold { role: Role::Targets, valid: 1, threshold: 2 });
    let error = check(&Repo { target_seeds: &[20, 20], ..Repo::default() }.build(), TrustedVersions::default()).unwrap_err();
    assert_eq!(error, TufError::Malformed { role: Role::Targets, reason: "duplicate signature keyid" });
}

#[test]
fn tuf_rejects_metadata_changed_after_signing() {
    let mut set = Repo::default().build();
    let mut doc: Value = serde_json::from_slice(&set.timestamp).unwrap();
    doc["signed"]["version"] = json!(99);
    set.timestamp = serde_json::to_vec(&doc).unwrap();
    let error = check(&set, TrustedVersions::default()).unwrap_err();
    assert_eq!(error, TufError::BelowThreshold { role: Role::Timestamp, valid: 0, threshold: 1 });
}

#[test]
fn tuf_accepts_a_two_of_three_root_rotation() {
    // Key 3 leaves and key 4 joins. Keys 1 and 2 meet the old and the new threshold.
    let mut set = Repo { online: 11, ..Repo::default() }.build();
    set.roots = vec![sign(root_signed(2, [1, 2, 4], 11, FRESH), &[1, 2])];
    let verified = check(&set, trusted(1, 0, 0, 0)).unwrap();
    assert_eq!(verified.versions.root, 2);
    // Two rotations in one step, with an expired root in the middle.
    set.roots = vec![
        sign(root_signed(2, [1, 2, 4], 10, STALE), &[1, 2]),
        sign(root_signed(3, [1, 4, 5], 11, FRESH), &[1, 4]),
    ];
    assert_eq!(check(&set, trusted(1, 0, 0, 0)).unwrap().versions.root, 3);
}

#[test]
fn tuf_root_rotation_needs_both_thresholds_and_the_next_version() {
    let mut set = Repo::default().build();
    let below = |valid| TufError::BelowThreshold { role: Role::Root, valid, threshold: 2 };
    for (version, roots, seeds, expected) in [
        (2, [1, 2, 4], &[1, 4][..], below(1)), // old root: only key 1 counts
        (2, [1, 4, 5], &[1, 2][..], below(1)), // new root: only key 1 counts
        (3, [1, 2, 3], &[1, 2][..], TufError::RootGap { expected: 2, offered: 3 }),
        (1, [1, 2, 3], &[1, 2][..], TufError::RootGap { expected: 2, offered: 1 }),
    ] {
        set.roots = vec![sign(root_signed(version, roots, 10, FRESH), seeds)];
        assert_eq!(check(&set, TrustedVersions::default()).unwrap_err(), expected);
    }
}

#[test]
fn tuf_only_a_new_rotation_of_online_keys_resets_their_versions() {
    let mut set = Repo { online: 11, ..Repo::default() }.build();
    set.roots = vec![sign(root_signed(2, [1, 2, 3], 11, FRESH), &[1, 2])];
    // A stolen online key signed version 900. Replacing it recovers.
    assert!(check(&set, trusted(1, 900, 900, 3)).is_ok());
    // The same rotation cannot reset versions a second time.
    let error = check(&set, trusted(2, 900, 900, 3)).unwrap_err();
    assert!(matches!(error, TufError::Rollback { role: Role::Timestamp, .. }));
    // A rotation that keeps the online keys resets nothing.
    let mut same = Repo::default().build();
    same.roots = vec![sign(root_signed(2, [1, 2, 4], 10, FRESH), &[1, 2])];
    assert!(check(&same, trusted(1, 900, 900, 3)).is_err());
}

#[test]
fn tuf_only_a_new_targets_key_rotation_resets_the_targets_version() {
    let mut root = root_signed(2, [1, 2, 3], 10, FRESH);
    let replacement = key_id(&key(22));
    root["keys"][&replacement] = key_object(&key(22));
    root["roles"]["targets"]["keyids"][1] = json!(replacement);
    let mut set = Repo { target_seeds: &[20, 22], ..Repo::default() }.build();
    set.roots = vec![sign(root, &[1, 2])];
    assert!(check(&set, trusted(1, 5, 4, 900)).is_ok());
    let error = check(&set, trusted(2, 5, 4, 900)).unwrap_err();
    assert!(matches!(error, TufError::Rollback { role: Role::Targets, .. }));
    let error = check(&set, trusted(1, 5, 900, 3)).unwrap_err();
    assert!(matches!(error, TufError::Rollback { role: Role::Snapshot, .. }));
}

#[test]
fn tuf_refuses_ambiguous_or_unsupported_documents() {
    let resign = |edit: &dyn Fn(&mut Value)| {
        let mut signed = root_signed(1, [1, 2, 3], 10, FRESH);
        edit(&mut signed);
        root_version(&sign(signed, &[1, 2]))
    };
    assert_eq!(resign(&|_| {}), Ok(1));
    assert!(resign(&|s| s["spec_version"] = json!("2.0.0")).is_err());
    assert!(resign(&|s| s["_type"] = json!("targets")).is_err());
    assert!(resign(&|s| s["version"] = json!(0)).is_err());
    assert!(resign(&|s| s["note"] = json!("line\nbreak")).is_err());
    assert!(resign(&|s| s["note"] = json!(1.5)).is_err());
    assert!(resign(&|s| s["signature"] = json!("x")).is_err());
    assert!(root_version(br#"{"signed":{},"signed":{},"signatures":[]}"#).is_err());
    // A keyid must be the digest of its key.
    let mut signed = root_signed(1, [1, 2, 3], 10, FRESH);
    let keys = signed["keys"].as_object_mut().unwrap();
    let (_, moved) = keys.iter().next().map(|(k, v)| (k.clone(), v.clone())).unwrap();
    keys.insert("00".repeat(32), moved);
    assert!(root_is_provisioned(&sign(signed, &[1, 2])).is_err());
}

#[test]
fn tuf_verifies_metadata_written_by_the_python_signer() {
    let set = MetadataSet {
        roots: vec![],
        timestamp: include_bytes!("fixtures/timestamp.json").to_vec(),
        snapshot: include_bytes!("fixtures/snapshot.json").to_vec(),
        targets: include_bytes!("fixtures/targets.json").to_vec(),
    };
    let root = include_bytes!("fixtures/root.json");
    let verified = verify(root, &set, &TrustedVersions::default(), now()).unwrap();
    assert_eq!(verified.versions, trusted(1, 5, 4, 3));
    let digest = sha256_raw(PAYLOAD);
    assert_eq!(verified.check(PAYLOAD_NAME, PAYLOAD.len() as u64, &digest), Ok(()));
    // The pinned root's own signatures also hold, so the tool can rotate from it.
    let envelope = Envelope::parse(Role::Root, root).unwrap();
    let parsed = Root::parse(&envelope).unwrap();
    assert_eq!(envelope.check_signatures(parsed.signer(Role::Root)), Ok(()));
}

#[test]
fn tuf_embedded_root_without_keys_fails_closed() {
    assert!(!root_is_provisioned(EMBEDDED_ROOT).unwrap());
    let error = verify(EMBEDDED_ROOT, &Repo::default().build(), &TrustedVersions::default(), now()).unwrap_err();
    assert_eq!(error, TufError::Unprovisioned);
}

#[test]
fn tuf_load_reads_the_root_chain_and_requires_the_other_roles() {
    let mut set = Repo { online: 11, ..Repo::default() }.build();
    set.roots = vec![
        sign(root_signed(2, [1, 2, 4], 10, FRESH), &[1, 2]),
        sign(root_signed(3, [1, 4, 5], 11, FRESH), &[1, 4]),
    ];
    let mut files = BTreeMap::from([
        ("2.root.json", set.roots[0].clone()),
        ("3.root.json", set.roots[1].clone()),
        // Not reachable without version 4.
        ("5.root.json", set.roots[1].clone()),
        ("timestamp.json", set.timestamp.clone()),
        ("snapshot.json", set.snapshot.clone()),
        ("targets.json", set.targets.clone()),
    ]);
    let loaded = MetadataSet::load(&pinned(), |name| Ok(files.get(name).cloned())).unwrap();
    assert_eq!(loaded.roots.len(), 2);
    assert_eq!(check(&loaded, TrustedVersions::default()).unwrap().versions.root, 3);
    files.remove("snapshot.json");
    let error = MetadataSet::load(&pinned(), |name| Ok(files.get(name).cloned())).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
}
