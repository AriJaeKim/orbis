mod tests {
    use super::*;
    use crate::storage::tests::TempDir;

    fn seed(root: &Path, revision: u64) -> Config {
        let config = json!(SyncableConfigSnapshot::project(&Default::default()));
        let snapshot = Config::seal(config, revision, 42, &"a".repeat(32)).unwrap();
        store(root, json!(snapshot));
        snapshot
    }

    fn store(root: &Path, snapshot: Value) {
        let state = json!({
            "schema_version":1, "node_id":"a".repeat(32), "role":"main", "peers":{},
            "snapshot":snapshot, "last_sync_at_ms":null
        });
        let bytes = serde_json::to_vec(&state).unwrap();
        storage::atomic_private(&root.join("config-sync.json"), &bytes).unwrap();
    }

    #[test]
    fn an_incomplete_sync_store_is_rejected_not_read_as_empty() {
        let temp = TempDir::new("archive-incomplete");
        let root = temp.path();
        HostKeyStore::load_or_create(root, "host.example", 42).unwrap();
        seed(root, 1);
        let content = pack(root, 42).unwrap();
        storage::atomic_private(&root.join("config-sync.json"), br#"{"schema_version":1}"#)
            .unwrap();
        assert!(current(root).is_none());
        assert!(restore(root, serde_json::from_str(&content).unwrap()).is_none());
        assert_eq!(pack(root, 42), Err(UNAVAILABLE));
        // An otherwise complete store is still incomplete without the field.
        let partial = json!({
            "schema_version":1, "node_id":"a".repeat(32), "role":"main", "peers":{},
            "last_sync_at_ms":null
        });
        let bytes = serde_json::to_vec(&partial).unwrap();
        storage::atomic_private(&root.join("config-sync.json"), &bytes).unwrap();
        assert!(current(root).is_none());
        assert!(restore(root, serde_json::from_str(&content).unwrap()).is_none());
    }

    #[test]
    fn an_oversized_archive_is_reported_as_too_large() {
        let temp = TempDir::new("archive-too-large");
        let root = temp.path();
        HostKeyStore::load_or_create(root, "host.example", 42).unwrap();
        let mut config = json!(SyncableConfigSnapshot::project(&Default::default()));
        // Names that do not compress well.
        let mut seed = 1u64;
        let mut next = || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            seed >> 32
        };
        for _ in 0..1_500 {
            let name = format!("m-{:08x}{:08x}", next(), next());
            config["pace_models"][name] = json!(true);
        }
        store(root, json!(Config::seal(config, 1, 42, &"a".repeat(32)).unwrap()));
        assert_eq!(pack(root, 42), Err(TOO_LARGE));
    }

    #[test]
    fn signed_archive_round_trip_preserves_settings_and_previews_older_revision_as_stale() {
        let temp = TempDir::new("archive-round-trip");
        let root = temp.path();
        let snapshot = seed(root, 1);
        assert!(pack(root, 42).is_err());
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
                status: &empty.clone().into(),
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
        store(root, Value::Null);
        let preview = restore(root, serde_json::from_str(&content).unwrap()).unwrap();
        assert_eq!(preview.snapshot, snapshot);
        assert_eq!(preview.current_revision, None);
        assert!(!preview.stale);
        assert!(pack(root, 42).is_err(), "there is nothing to export");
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
