use super::*;
use crate::storage::tests::TempDir;

const CONTEXT: &str = "test/one";
const SECRET: &[u8] = b"synthetic-vault-canary";

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

#[test]
fn wrap_round_trips_without_plaintext_and_never_repeats() {
    let root = TempDir::new("vault-round-trip");
    let vault = SecretKeyVault::new(root.path());
    let wrapped = vault.wrap(CONTEXT, SECRET).unwrap();
    assert!(wrapped.starts_with(MAGIC));
    assert!(!contains(&wrapped, SECRET));
    assert_eq!(&**vault.decrypt(CONTEXT, &wrapped).unwrap(), SECRET);
    assert_ne!(vault.wrap(CONTEXT, SECRET).unwrap(), wrapped);
    assert!(
        vault
            .decrypt(CONTEXT, &vault.wrap(CONTEXT, b"").unwrap())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn open_rejects_another_context_and_any_changed_or_missing_byte() {
    let root = TempDir::new("vault-tamper");
    let vault = SecretKeyVault::new(root.path());
    let wrapped = vault.wrap(CONTEXT, SECRET).unwrap();
    assert!(vault.decrypt("test/two", &wrapped).is_err());
    // The magic selects the format, so tampering starts after it.
    for index in MAGIC.len()..wrapped.len() {
        let mut changed = wrapped.clone();
        changed[index] ^= 1;
        assert!(vault.decrypt(CONTEXT, &changed).is_err(), "byte {index}");
    }
    for len in MAGIC.len()..wrapped.len() {
        assert!(
            vault.decrypt(CONTEXT, &wrapped[..len]).is_err(),
            "length {len}"
        );
    }
}

#[test]
fn header_and_context_are_authenticated_without_the_key_source() {
    let key: DataKey = Zeroizing::new([9; KEY_BYTES]);
    let wrapped = seal(Source::StateFile, b"abc", &key, CONTEXT, SECRET).unwrap();
    let decrypt = |bytes: &[u8], context| Envelope::parse(bytes)?.decrypt(&key, context);
    assert_eq!(&**decrypt(&wrapped, CONTEXT).unwrap(), SECRET);
    assert!(decrypt(&wrapped, "test/two").is_err());
    for index in [MAGIC.len(), PREFIX_BYTES, PREFIX_BYTES + 3] {
        let mut changed = wrapped.clone();
        changed[index] ^= 1;
        assert!(decrypt(&changed, CONTEXT).is_err(), "byte {index}");
    }
}

#[cfg(windows)]
#[test]
fn dpapi_requires_matching_entropy_and_still_reads_old_blobs() {
    let root = TempDir::new("vault-dpapi");
    let sealed = dpapi::protect(SECRET, &dpapi::entropy(CONTEXT)).unwrap();
    assert!(dpapi::unprotect(&sealed, &[]).is_err());
    assert!(dpapi::unprotect(&sealed, &dpapi::entropy("test/two")).is_err());
    let old = SecretKeyVault::old_format(SECRET);
    let vault = SecretKeyVault::new(root.path());
    assert_eq!(&**vault.decrypt(CONTEXT, &old).unwrap(), SECRET);
    assert!(
        vault.decrypt(CONTEXT, SECRET).is_err(),
        "plaintext is not a DPAPI blob"
    );
}

#[cfg(not(windows))]
#[test]
fn open_reads_owner_only_plaintext_from_older_builds() {
    let root = TempDir::new("vault-plaintext");
    let vault = SecretKeyVault::new(root.path());
    assert_eq!(&**vault.decrypt(CONTEXT, SECRET).unwrap(), SECRET);
    assert!(!root.path().join("vault").exists());
}

#[test]
fn master_key_files_are_created_once_validated_and_never_replaced() {
    let root = TempDir::new("vault-master");
    let (source, key) = master_key::for_wrap(root.path(), None).unwrap();
    assert_eq!(source, Source::StateFile);
    assert_eq!(master_key::for_wrap(root.path(), None).unwrap().1, key);
    assert_eq!(
        master_key::for_open(root.path(), source, None).unwrap(),
        key
    );
    assert_ne!(
        master_key::derive(&key, CONTEXT),
        master_key::derive(&key, "test/two")
    );

    let named = root.path().join("named.key");
    assert!(master_key::for_wrap(root.path(), Some(&named)).is_err());
    assert!(!named.exists(), "a missing named key must not be created");
    assert!(master_key::for_open(root.path(), Source::NamedFile, None).is_err());
    crate::storage::atomic_private(&named, format!("{}\n", hex::encode(*key)).as_bytes()).unwrap();
    assert_eq!(
        *master_key::for_wrap(root.path(), Some(&named)).unwrap().1,
        *key
    );
    for bad in [
        &b""[..],
        b"short",
        &[b'z'; KEY_BYTES * 2],
        &[0; KEY_BYTES * 2 + 3],
    ] {
        crate::storage::atomic_private(&named, bad).unwrap();
        assert!(master_key::for_wrap(root.path(), Some(&named)).is_err());
    }

    // A lost key is an error, not a reason to make a new one.
    std::fs::remove_file(root.path().join("vault").join("master.key")).unwrap();
    assert!(master_key::for_open(root.path(), source, None).is_err());
}

#[cfg(unix)]
#[test]
fn master_key_file_must_be_private() {
    use std::os::unix::fs::PermissionsExt;
    let root = TempDir::new("vault-mode");
    let named = root.path().join("named.key");
    std::fs::write(&named, [1; KEY_BYTES]).unwrap();
    for (mode, ok) in [(0o644, false), (0o640, false), (0o600, true), (0o400, true)] {
        std::fs::set_permissions(&named, std::fs::Permissions::from_mode(mode)).unwrap();
        assert_eq!(
            master_key::for_wrap(root.path(), Some(&named)).is_ok(),
            ok,
            "{mode:o}"
        );
    }
}
