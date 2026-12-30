use super::*;

#[test]
fn orphaned_unverified_result_requires_idle_provider() {
    let dir = crate::storage::tests::TempDir::new("colab-orphan-result");
    let root = dir.path();
    let lock = root.join("admission.lock");
    let profile = warm_dirs(root).next().unwrap();
    fs::create_dir_all(&profile).unwrap();
    let result = profile.join("last-result.json");
    let original = r#"{"status":"unverified","settled_cu":3}"#;
    fs::write(&result, original).unwrap();
    let clear = |balance| clear_stale_locks(Some(&lock), root, None, &|_| false, &|| balance);
    assert!(matches!(clear(None), Err(ColabError::Conflict(_))));
    assert_eq!(fs::read_to_string(&result).unwrap(), original);
    clear(Some(97.)).unwrap();
    let doc = read_strict_json_object(&result).unwrap().unwrap().0;
    assert_eq!(doc["status"], "cleared");
    assert_eq!(doc["settled_cu"], 3);
}

#[test]
fn orphaned_teardown_marker_requires_idle_provider() {
    let dir = crate::storage::tests::TempDir::new("colab-orphan-marker");
    let root = dir.path();
    let lock = root.join("admission.lock");
    let marker = root.join(TEARDOWN_MARKER);
    fs::write(&marker, "unverified").unwrap();
    let clear = |balance| clear_stale_locks(Some(&lock), root, None, &|_| false, &|| balance);
    for invalid in [None, Some(f64::NAN), Some(-1.)] {
        assert!(matches!(clear(invalid), Err(ColabError::Conflict(_))));
        assert_eq!(fs::read_to_string(&marker).unwrap(), "unverified");
    }
    clear(Some(0.)).unwrap();
    assert!(!marker.exists());
}
