mod tests {
    use super::*;
    use crate::storage::tests::TempDir;

    fn seed(root: &Path, revision: u64) -> Config {
        let config = json!(SyncableConfigSnapshot::project(&Default::default()));
        let snapshot = Config::seal(config, revision, 42, &"a".repeat(32)).unwrap();
        let bytes = serde_json::to_vec(&json!({"schema_version":1,"snapshot":snapshot})).unwrap();
        storage::atomic_private(&root.join("config-sync.json"), &bytes).unwrap();
        snapshot
    }

    #[test]
    fn signed_archive_round_trip_preserves_settings_and_previews_older_revision_as_stale() {
        let temp = TempDir::new("archive-round-trip");
        let root = temp.path();
        let snapshot = seed(root, 1);
        assert!(pack(root, 42).is_none());
        HostKeyStore::load_or_create(root, "host.example", 42).unwrap();
        let live = LiveServices::new().with_daemon_dir(root);
        let bearer = "0123456789abcdef0123456789abcdef";
        let token = crate::http::BearerToken::new(bearer).unwrap();
        let post = |path: &str, body: &str| {
            let request = format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {bearer}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let empty = json!({});
            let snap = Snapshot {
                status: &empty,
                providers: &empty,
            };
            crate::http::route_with_live_services(
                request.as_bytes(),
                &snap,
                Some(&live),
                Some(&token),
                Utc::now(),
            )
        };
        let response = post(EXPORT_INFO_PATH, r#"{"sections":["config_archive"]}"#);
        assert_eq!(response.status, 200);
        let download: Value = serde_json::from_slice(&response.body).unwrap();
        let content = download["content"].as_str().unwrap();
        let response = post(IMPORT_SERVICE_PATH, content);
        assert_eq!(
            post(IMPORT_SERVICE_PATH, &" ".repeat(MAX_EXPORT_BODY_BYTES + 1)).status,
            413
        );
        assert_eq!(response.status, 200);
        let value: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(value["config"], snapshot.config);
        assert_eq!(value["applied"], false);
        assert_eq!(value["stale"], false);
        assert_eq!(value["current_revision"], 1);
        seed(root, 2);
        let stored = storage::read(&root.join("config-sync.json"), MAX_BYTES).unwrap();
        let response = post(IMPORT_SERVICE_PATH, content);
        assert_eq!(response.status, 200);
        let value: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(value["stale"], true);
        assert_eq!(value["revision"], 1);
        assert_eq!(value["current_revision"], 2);
        assert_eq!(value["applied"], false);
        assert_eq!(value["config"], snapshot.config);
        assert_eq!(
            storage::read(&root.join("config-sync.json"), MAX_BYTES).unwrap(),
            stored
        );
    }

    #[test]
    fn an_empty_sync_snapshot_previews_like_a_missing_store() {
        let temp = TempDir::new("archive-empty-snapshot");
        let root = temp.path();
        HostKeyStore::load_or_create(root, "host.example", 42).unwrap();
        let snapshot = seed(root, 1);
        let content = pack(root, 42).unwrap();
        let empty = serde_json::to_vec(&json!({"schema_version":1,"snapshot":null})).unwrap();
        storage::atomic_private(&root.join("config-sync.json"), &empty).unwrap();
        let preview = restore(root, serde_json::from_str(&content).unwrap()).unwrap();
        assert_eq!(preview.snapshot, snapshot);
        assert_eq!(preview.current_revision, None);
        assert!(!preview.stale);
        assert!(pack(root, 42).is_none(), "there is nothing to export");
    }

    #[test]
    fn modified_payload_digest_signature_and_other_host_fail_closed() {
        let temp = TempDir::new("archive-tamper");
        let root = temp.path();
        HostKeyStore::load_or_create(root, "host.example", 42).unwrap();
        seed(root, 1);
        let content = pack(root, 42).unwrap();
        for field in ["zstd_hex", "sha256", "signature", "nonce"] {
            let mut archive: Value = serde_json::from_str(&content).unwrap();
            let mut bytes = hex::decode(archive[field].as_str().unwrap()).unwrap();
            bytes[0] ^= 1;
            archive[field] = json!(hex::encode(bytes));
            assert!(restore(root, serde_json::from_value(archive).unwrap()).is_none());
        }
        let other = TempDir::new("archive-other");
        HostKeyStore::load_or_create(other.path(), "host.example", 42).unwrap();
        assert!(restore(other.path(), serde_json::from_str(&content).unwrap()).is_none());
    }
}
