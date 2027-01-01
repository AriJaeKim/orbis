use super::*;
use std::borrow::Cow;

#[test]
fn streaming_snapshot_borrows_matches_and_preserves_changed_bytes() {
    let mut data = vec![b' '; 2 << 20];
    data.extend_from_slice(b"{}");
    let limit = data.len();
    let read = compare(data.as_slice(), limit, Some(&data)).unwrap();
    assert!(matches!(read, Cow::Borrowed(_)));
    assert_eq!(read.as_ptr(), data.as_ptr());
    let mut changed = data.clone();
    changed[limit - 2..].copy_from_slice(b"[]");
    assert_eq!(
        &*compare(changed.as_slice(), limit, Some(&data)).unwrap(),
        changed
    );
    assert_eq!(
        &*compare(&data[..100], limit, Some(&data)).unwrap(),
        &data[..100]
    );
    assert!(compare(data.as_slice(), limit - 1, Some(&data)).is_err());
    let tmp = crate::storage::tests::TempDir::new("snapshot-cap");
    let path = tmp.path().join("export.json");
    std::fs::write(&path, &data).unwrap();
    assert!(legacy(&path, limit - 1).is_err());
    assert_eq!(legacy(&path, limit).unwrap().unwrap(), data);
}
