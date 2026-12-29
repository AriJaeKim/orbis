use super::tests::temp_test_dir;
use super::*;

#[test]
fn config_reader_bounds_and_errors() {
    let dir = temp_test_dir("cfg");
    assert_eq!(read_config(&dir).unwrap(), None);
    std::fs::write(dir.join(runner::CONFIG_FILE), b"{\"meters\": []}").unwrap();
    assert!(read_config(&dir).unwrap().is_some());
    std::fs::write(dir.join(runner::CONFIG_FILE), b"[]").unwrap();
    assert_eq!(read_config(&dir).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
    std::fs::write(dir.join(runner::CONFIG_FILE), b"{not json").unwrap();
    assert_eq!(read_config(&dir).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
    std::fs::write(dir.join(runner::CONFIG_FILE), vec![b' '; (runner::MAX_CONFIG_BYTES + 2) as usize]).unwrap();
    assert_eq!(read_config(&dir).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn config_reader_bom_handling() {
    let dir = temp_test_dir("cfg-bom");
    let cfg_path = dir.join(runner::CONFIG_FILE);

    // Single leading UTF-8 BOM is accepted by both read_config and strict registry loading.
    std::fs::write(&cfg_path, b"\xEF\xBB\xBF{\"providers\": {}}").unwrap();
    assert!(read_config(&dir).unwrap().is_some());
    let bytes = read_config_bytes(&dir).unwrap().unwrap();
    assert!(providers::parse_strict_config(&bytes).is_ok());
    assert!(provider_registry_in(&dir, &|_| false).unwrap().ok);

    // Duplicate keys with a single leading BOM are still rejected by strict parsing.
    std::fs::write(&cfg_path, b"\xEF\xBB\xBF{\"providers\": {}, \"providers\": {}}").unwrap();
    assert_eq!(
        provider_registry_in(&dir, &|_| false).unwrap_err().code,
        ShellErrorCode::ConfigUnreadable
    );

    // Double leading UTF-8 BOM is rejected by both readers.
    std::fs::write(&cfg_path, b"\xEF\xBB\xBF\xEF\xBB\xBF{\"providers\": {}}").unwrap();
    assert_eq!(read_config(&dir).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
    assert_eq!(
        provider_registry_in(&dir, &|_| false).unwrap_err().code,
        ShellErrorCode::ConfigUnreadable
    );

    // Leading BOM counts toward runner::MAX_CONFIG_BYTES.
    let mut oversized = b"\xEF\xBB\xBF{}".to_vec();
    oversized.resize((runner::MAX_CONFIG_BYTES + 1) as usize, b' ');
    std::fs::write(&cfg_path, &oversized).unwrap();
    assert_eq!(read_config(&dir).unwrap_err().code, ShellErrorCode::ConfigUnreadable);

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn config_reader_rejects_non_regular_and_links() {
    let dir = temp_test_dir("cfg-links");
    let cfg_path = dir.join(runner::CONFIG_FILE);

    // Directory at config.json must be rejected before opening.
    std::fs::create_dir(&cfg_path).unwrap();
    assert_eq!(read_config(&dir).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
    std::fs::remove_dir(&cfg_path).unwrap();

    // Symlink / Windows directory junction at config.json must be rejected (both live and dangling).
    let target = dir.join("outside_target");
    #[cfg(windows)]
    {
        std::fs::create_dir(&target).unwrap();
        let status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&cfg_path)
            .arg(&target)
            .status()
            .unwrap();
        assert!(status.success(), "expected Windows junction creation to succeed");
        assert_eq!(read_config(&dir).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
        // Dangling junction must also be rejected (never treated as Ok(None)).
        std::fs::remove_dir(&target).unwrap();
        assert_eq!(read_config(&dir).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
        // Remove junction itself with remove_dir (never recursively through a junction).
        std::fs::remove_dir(&cfg_path).unwrap();

        // Junction at the skill directory itself must fail closed even when config.json is absent.
        let real_skill = dir.join("real_skill");
        let linked_skill = dir.join("linked_skill");
        std::fs::create_dir(&real_skill).unwrap();
        let j_status = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&linked_skill)
            .arg(&real_skill)
            .status()
            .unwrap();
        assert!(j_status.success(), "expected Windows junction creation for skill dir");
        assert_eq!(read_config(&linked_skill).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
        assert_eq!(license_status_in(&linked_skill).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
        std::fs::remove_dir(&linked_skill).unwrap();
    }
    #[cfg(unix)]
    {
        std::fs::write(&target, b"{\"license\": {\"enforce\": false}}").unwrap();
        std::os::unix::fs::symlink(&target, &cfg_path).unwrap();
        assert_eq!(read_config(&dir).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
        // Dangling symlink must also be rejected via O_NOFOLLOW (never treated as Ok(None)).
        std::fs::remove_file(&target).unwrap();
        assert_eq!(read_config(&dir).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
        std::fs::remove_file(&cfg_path).unwrap();

        let real_skill = dir.join("real_skill");
        let linked_skill = dir.join("linked_skill");
        std::fs::create_dir(&real_skill).unwrap();
        std::os::unix::fs::symlink(&real_skill, &linked_skill).unwrap();
        assert_eq!(read_config(&linked_skill).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
        assert_eq!(license_status_in(&linked_skill).unwrap_err().code, ShellErrorCode::ConfigUnreadable);
        std::fs::remove_file(&linked_skill).unwrap();
    }

    // Missing skill directory must fail closed with ConfigUnreadable, not Ok(None).
    assert_eq!(read_config(&dir.join("does_not_exist")).unwrap_err().code, ShellErrorCode::ConfigUnreadable);

    std::fs::remove_dir_all(&dir).unwrap();
}
