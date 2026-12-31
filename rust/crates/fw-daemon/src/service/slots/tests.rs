use super::*;
use crate::{
    service::tuf_trust::tests as repo,
    storage::tests::{TempDir, create_dir_redirect, remove_dir_redirect},
};
use std::fs;

const BASE_VERSION: &str = "1.0.0";
const PLENTY: Option<u64> = Some(u64::MAX);

fn base_version() -> Version {
    Version::parse(BASE_VERSION).unwrap()
}

/// Writes a complete bundle for `version`; its major number is also the metadata version.
fn bundle(root: &Path, version: &str) -> PathBuf {
    let bundle = root.join(format!("bundle-{version}"));
    fs::create_dir_all(&bundle).unwrap();
    let content = |program: &str| format!("{program} {version}").into_bytes();
    let files: Vec<_> = PROGRAMS.map(|program| (file_name(program), content(program))).into();
    for (name, bytes) in &files {
        fs::write(bundle.join(name), bytes).unwrap();
    }
    let targets: Vec<_> = files
        .iter()
        .map(|(name, bytes)| (format!("{}/{version}/{name}", platform()), &bytes[..]))
        .collect();
    repo::write_metadata(&bundle, Version::parse(version).unwrap().major, &targets);
    bundle
}

fn stage_bundle(dir: &Path, bundle: &Path) -> io::Result<Slot> {
    stage(dir, bundle, &repo::root(), repo::now(), &base_version(), |_| PLENTY)
}

/// Stages `version` as a pending trial and returns the executable of its slot.
pub(in crate::service) fn install(dir: &Path, version: &str) -> PathBuf {
    let slot = stage_bundle(dir, &bundle(dir, version)).unwrap();
    slot.id.dir(dir).join(file_name(DAEMON))
}

fn next(dir: &Path) -> Option<Launch> {
    choose(dir, &base_version()).unwrap()
}

fn trial_of(exe: &Path, version: &str) -> Option<Launch> {
    Some(Launch { exe: exe.to_owned(), trial: Some(version.to_owned()) })
}

fn settled(exe: &Path) -> Option<Launch> {
    Some(Launch { exe: exe.to_owned(), trial: None })
}

#[test]
fn slots_alternate_and_a_rollback_returns_to_the_previous_one() {
    let root = TempDir::new("fw-slots");
    let dir = root.path();
    assert_eq!(next(dir), None, "nothing applied: the installed executable runs");
    assert_eq!(report(dir), Value::Null);

    let two = install(dir, "2.0.0");
    assert!(two.starts_with(dir.join("slots").join("slot-a")));
    assert_eq!(next(dir), trial_of(&two, "2.0.0"));
    commit(dir).unwrap();
    assert_eq!(next(dir), settled(&two));

    let three = install(dir, "3.0.0");
    assert!(three.starts_with(dir.join("slots").join("slot-b")));
    assert_eq!(next(dir), trial_of(&three, "3.0.0"));
    roll_back(dir, "unhealthy").unwrap();
    assert_eq!(next(dir), settled(&two));
    assert_eq!(report(dir)["last_rollback"]["version"], "3.0.0");
    assert_eq!(report(dir)["last_rollback"]["reason"], "unhealthy");
    for slot in [SlotId::A, SlotId::B] {
        verify_dir_no_reparse(&slot.dir(dir)).unwrap();
    }
}

#[test]
fn a_trial_ends_after_too_many_starts() {
    let root = TempDir::new("fw-slots-starts");
    let dir = root.path();
    let exe = install(dir, "2.0.0");
    for _ in 0..MAX_TRIAL_STARTS {
        assert_eq!(next(dir), trial_of(&exe, "2.0.0"));
    }
    assert_eq!(next(dir), None);
    assert_eq!(report(dir)["last_rollback"]["reason"], "too_many_starts");
}

#[test]
fn a_damaged_slot_or_pointer_never_runs() {
    let root = TempDir::new("fw-slots-damaged");
    let dir = root.path();
    let two = install(dir, "2.0.0");
    commit(dir).unwrap();
    let three = install(dir, "3.0.0");
    commit(dir).unwrap();
    // One changed program disqualifies the whole slot.
    fs::write(three.with_file_name(file_name("fw-mcp")), "changed").unwrap();
    assert_eq!(next(dir), settled(&two));
    assert_eq!(report(dir)["active"]["version"], "2.0.0");
    assert_eq!(report(dir)["last_rollback"]["reason"], "damaged_or_superseded");
    assert_eq!(install(dir, "4.0.0"), three);
    roll_back(dir, "unhealthy").unwrap();
    assert_eq!(next(dir), settled(&two));
    fs::write(&two, "changed").unwrap();
    assert_eq!(next(dir), None);

    fs::write(dir.join(POINTER_FILE), "{").unwrap();
    let base = Path::new("/installed/fw-daemon");
    assert_eq!(select(dir, base), Launch { exe: base.to_owned(), trial: None });
    assert!(report(dir)["error"].is_string());
}

#[test]
fn a_newer_installed_executable_wins_over_older_slots() {
    let root = TempDir::new("fw-slots-superseded");
    let dir = root.path();
    install(dir, "2.0.0");
    let newer = Version::parse("2.0.0").unwrap();
    assert_eq!(choose(dir, &newer).unwrap(), None);
    assert_eq!(report(dir)["last_rollback"]["reason"], "damaged_or_superseded");
}

#[test]
fn stage_refuses_bad_bundles_and_leaves_the_pointer_alone() {
    let root = TempDir::new("fw-slots-refuse");
    let dir = root.path();
    let good = bundle(dir, "2.0.0");

    let changed = bundle(dir, "3.0.0");
    fs::write(changed.join(file_name(DAEMON)), "fw-daemon 6.6.6").unwrap();
    assert!(stage_bundle(dir, &changed).is_err(), "content differs from the signed digest");

    let incomplete = dir.join("incomplete");
    let name = format!("{}/4.0.0/{}", platform(), file_name(DAEMON));
    repo::write_metadata(&incomplete, 4, &[(name, b"x")]);
    let error = stage_bundle(dir, &incomplete).unwrap_err();
    assert!(error.to_string().contains("no complete release"), "{error}");

    let old = bundle(dir, "1.0.0");
    assert!(stage_bundle(dir, &old).is_err(), "older metadata and not an upgrade");
    assert_eq!(report(dir), Value::Null);

    let other = TempDir::new("fw-slots-space");
    let full = stage(other.path(), &good, &repo::root(), repo::now(), &base_version(), |_| Some(1));
    assert!(full.is_err(), "no disk space");
    stage_bundle(other.path(), &good).unwrap();
    let pending = stage_bundle(other.path(), &bundle(other.path(), "5.0.0")).unwrap_err();
    assert_eq!(pending.kind(), io::ErrorKind::WouldBlock, "one trial at a time");
}

#[test]
fn a_redirected_slot_directory_is_neither_written_nor_run() {
    let root = TempDir::new("fw-slots-redirect");
    let dir = root.path().join("state");
    let elsewhere = root.path().join("elsewhere");
    let link = SlotId::A.dir(&dir);
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    fs::create_dir_all(&elsewhere).unwrap();
    create_dir_redirect(&link, &elsewhere).unwrap();
    assert!(stage_bundle(&dir, &bundle(root.path(), "2.0.0")).is_err());
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 0, "nothing followed the link");
    remove_dir_redirect(&link);

    install(&dir, "3.0.0");
    commit(&dir).unwrap();
    // Same content behind a link must not run either.
    fs::remove_dir(&elsewhere).unwrap();
    fs::rename(&link, &elsewhere).unwrap();
    create_dir_redirect(&link, &elsewhere).unwrap();
    assert_eq!(next(&dir), None);
    remove_dir_redirect(&link);
}

#[test]
fn apply_needs_a_running_supervisor() {
    let root = TempDir::new("fw-slots-unsupervised");
    let error = apply(root.path(), &bundle(root.path(), "2.0.0")).unwrap_err();
    assert!(error.to_string().contains("--supervise"), "{error}");
    assert_eq!(report(root.path()), Value::Null);
}

fn bundle_with_versions(root: &Path, name: &str, versions: &[&str], meta_version: u64) -> PathBuf {
    let dir = root.join(name);
    fs::create_dir_all(&dir).unwrap();
    let mut owned: Vec<(String, Vec<u8>)> = Vec::new();
    for version in versions {
        for program in PROGRAMS {
            let fname = file_name(program);
            let bytes = format!("{program} {version}").into_bytes();
            fs::write(dir.join(&fname), &bytes).unwrap();
            owned.push((format!("{}/{version}/{fname}", platform()), bytes));
        }
    }
    let targets: Vec<_> = owned
        .iter()
        .map(|(target, bytes)| (target.clone(), bytes.as_slice()))
        .collect();
    repo::write_metadata(&dir, meta_version, &targets);
    dir
}

#[test]
fn channel_policy_selects_stable_over_higher_rc_and_leaves_pointer_on_dev_only() {
    let root = TempDir::new("fw-slots-channel-policy");
    let dir = root.path();

    // Mixed bundle with complete 1.9.0 (stable) and 2.0.0-rc.1 (prerelease) selects 1.9.0.
    let mixed = bundle_with_versions(dir, "mixed", &["1.9.0", "2.0.0-rc.1"], 2);
    let verified_mixed = tuf_trust::verify_bundle(dir, &mixed, &repo::root(), repo::now()).unwrap();
    let (chosen, _) = newest(&verified_mixed).unwrap();
    assert_eq!(chosen, Version::parse("1.9.0").unwrap());

    // Dev/RC-only bundle is rejected and leaves active-slot.json untouched.
    let rc_only = bundle_with_versions(dir, "rc-only", &["2.0.0-rc.1", "2.1.0-alpha.1"], 3);
    let err = stage_bundle(dir, &rc_only).unwrap_err();
    assert!(
        err.to_string().contains("no complete release"),
        "unexpected error: {err}"
    );
    assert_eq!(report(dir), Value::Null);
}
