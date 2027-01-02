#[test]
fn diagnostics_export_builds_redacted_bounded_zip_without_secrets_or_personal_paths() {
    let root = temp_dir("diagnostics-export");
    let skill = root.join("skill");
    std::fs::create_dir_all(skill.join("daemon")).unwrap();

    let pem = concat!(
        "-----BEGIN ",
        "PRIVATE KEY-----\nMIIBVQIBADANBgkqhkiG9w0\n-----END ",
        "PRIVATE KEY-----"
    );
    let fake_sk = concat!("sk-", "secret1234567890abcdef");
    let fake_ghp1 = concat!("ghp_", "1234567890abcdef123456");
    let fake_ghp2 = concat!("ghp_", "abcdef1234567890abcdef");
    let fake_bearer = concat!("Bearer ", "topsecretbearertoken999");
    let fake_win_home = format!(r"C:\Users\{}\Documents\secret.txt", "example");
    let fake_unix_home = format!("/home/{}/.config/fleet-watch", "example");
    let fake_mac_home = format!("/Users/{}/Library/Application Support", "example");
    let mut cfg_obj = Map::new();
    cfg_obj.insert("meters".into(), json!(["claude"]));
    cfg_obj.insert(concat!("api", "_key").into(), json!(fake_sk));
    cfg_obj.insert("auth_header".into(), json!(fake_bearer));
    cfg_obj.insert("pem".into(), json!(pem));
    cfg_obj.insert("home_win".into(), json!(fake_win_home));
    cfg_obj.insert("home_unix".into(), json!(fake_unix_home));
    cfg_obj.insert("home_mac".into(), json!(fake_mac_home));
    cfg_obj.insert(
        "tailnet".into(),
        json!("devbox.tailnet-example.ts.net 100.64.12.34"),
    );
    std::fs::write(
        skill.join("config.json"),
        Value::Object(cfg_obj).to_string(),
    )
    .unwrap();
    std::fs::write(
        skill.join("daemon/status.json"),
        json!({
            "version": "0.9.1",
            "note": format!("installed at {} with {fake_ghp1}", skill.display()),
        })
        .to_string(),
    )
    .unwrap();
    // Oversized install.json must be skipped_too_large.
    std::fs::write(
        skill.join("daemon/install.json"),
        vec![b' '; DIAGNOSTICS_MAX_FILE_BYTES + 16],
    )
    .unwrap();
    // Events tail with secret token.
    std::fs::write(
        skill.join("daemon/events.jsonl"),
        format!("{{\"event\":\"poll\",\"token\":\"{fake_ghp2}\"}}\n"),
    )
    .unwrap();
    std::fs::write(skill.join("VERSION"), b"0.9.1\n").unwrap();

    let services = LiveServices::new().with_skill_dir(&skill);
    let (status, providers) = (json!({"version": "0.9.1"}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let token = BearerToken::new(TOKEN).unwrap();
    let now = Utc::now();

    let resp = route_with_live_services(
        &http_post(DIAGNOSTICS_EXPORT_PATH, b"{}", &auth_hdr()),
        &snap,
        Some(&services),
        Some(&token),
        now,
    );
    assert_eq!(resp.status, 200);
    let payload: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(payload["schema_version"], SCHEMA_VERSION);
    assert_eq!(payload["ok"], true);
    assert_eq!(payload["schema"], DIAGNOSTICS_SCHEMA_VERSION);
    assert_eq!(payload["included_count"], 4);
    assert_eq!(payload["skipped_count"], 1);
    assert_eq!(payload["missing_count"], 0);
    assert!(payload["redactions"].as_u64().unwrap() > 0);

    let b64 = payload["zip_base64"].as_str().unwrap();
    // Decode base64 and verify length + SHA-256 + PKZIP magic header.
    let zip_bytes = decode_test_base64(b64);
    assert_eq!(
        zip_bytes.len() as u64,
        payload["zip_bytes"].as_u64().unwrap()
    );
    assert_eq!(
        hex::encode(Sha256::digest(&zip_bytes)),
        payload["sha256"].as_str().unwrap()
    );
    assert!(zip_bytes.starts_with(b"PK\x03\x04"));

    // Decompress every member in the ZIP and verify zero secrets/personal paths leaked.
    let decompressed = extract_test_zip_members(&zip_bytes);
    assert!(decompressed.contains_key("files/config.json"));
    assert!(decompressed.contains_key("files/daemon/status.json"));
    assert!(decompressed.contains_key("files/daemon/events.jsonl"));
    assert!(decompressed.contains_key("files/VERSION"));
    assert!(decompressed.contains_key("metadata.json"));
    assert!(decompressed.contains_key("manifest.json"));
    assert!(!decompressed.contains_key("files/daemon/install.json"));

    let all_text: String = decompressed
        .values()
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .collect::<Vec<_>>()
        .join("\n");
    for forbidden in [
        fake_sk,
        "topsecretbearertoken999",
        "MIIBVQIBADANBgkqhkiG9w0",
        concat!("PRIVATE ", "KEY"),
        "example",
        "tailnet-example.ts.net",
        "100.64.12.34",
        fake_ghp1,
        fake_ghp2,
        &skill.to_string_lossy(),
    ] {
        assert!(
            !all_text.contains(forbidden),
            "diagnostics zip leaked forbidden substring: {forbidden}"
        );
    }

    let _ = std::fs::remove_dir_all(&root);
}

fn decode_test_base64(s: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0u32;
    for b in s.bytes() {
        if b == b'=' {
            break;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => panic!("invalid base64 byte {b}"),
        };
        acc = (acc << 6) | u32::from(val);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

fn extract_test_zip_members(archive: &[u8]) -> BTreeMap<String, Vec<u8>> {
    use flate2::read::DeflateDecoder;
    let mut members = BTreeMap::new();
    let mut pos = 0usize;
    while pos + 30 <= archive.len() {
        let sig = u32::from_le_bytes(archive[pos..pos + 4].try_into().unwrap());
        if sig != ZIP_LOCAL_FILE_HEADER_SIG {
            break;
        }
        let comp_len = u32::from_le_bytes(archive[pos + 18..pos + 22].try_into().unwrap()) as usize;
        let name_len = u16::from_le_bytes(archive[pos + 26..pos + 28].try_into().unwrap()) as usize;
        let extra_len =
            u16::from_le_bytes(archive[pos + 28..pos + 30].try_into().unwrap()) as usize;
        let name_start = pos + 30;
        let data_start = name_start + name_len + extra_len;
        let name = String::from_utf8(archive[name_start..name_start + name_len].to_vec()).unwrap();
        let comp = &archive[data_start..data_start + comp_len];
        let mut plain = Vec::new();
        match u16::from_le_bytes(archive[pos + 8..pos + 10].try_into().unwrap()) {
            0 => plain.extend_from_slice(comp),
            8 => drop(DeflateDecoder::new(comp).read_to_end(&mut plain).unwrap()),
            other => panic!("unexpected zip method {other}"),
        }
        members.insert(name, plain);
        pos = data_start + comp_len;
    }
    members
}

#[test]
fn diagnostics_export_uses_fw_core_deterministic_zip_contract() {
    use fw_core::diagnostics as core;
    assert_eq!(DIAGNOSTICS_SCHEMA_VERSION, core::SCHEMA_VERSION);
    assert_eq!(DIAGNOSTICS_METADATA_SCHEMA_VERSION, core::METADATA_SCHEMA_VERSION);
    assert_eq!(DIAGNOSTICS_MAX_FILE_BYTES, core::DEFAULT_MAX_FILE_BYTES);
    assert_eq!(DIAGNOSTICS_MAX_TAIL_BYTES, core::DEFAULT_EVENTS_TAIL_BYTES);
    assert_eq!(DIAGNOSTICS_MAX_TAIL_LINES, core::DEFAULT_EVENTS_TAIL_LINES);

    let root = temp_dir("diagnostics-zip-contract");
    let skill = root.join("skill");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("VERSION"), "1.2.3\n").unwrap();
    std::fs::write(skill.join("config.json"), "{\"meters\":[\"claude\"]}").unwrap();
    let services = LiveServices::new().with_skill_dir(&skill);
    let (status, providers) = (json!({"version": "1.2.3"}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let token = BearerToken::new(TOKEN).unwrap();
    let export = || {
        let response = route_with_live_services(
            &http_post(DIAGNOSTICS_EXPORT_PATH, b"{}", &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(response.status, 200);
        let payload: Value = serde_json::from_slice(&response.body).unwrap();
        decode_test_base64(payload["zip_base64"].as_str().unwrap())
    };
    let archive = export();
    let members = extract_test_zip_members(&archive);
    assert!(members.contains_key("manifest.json") && members.contains_key("files/VERSION"));

    // Rebuilding the archive from its own members must give the same bytes.
    let mut rebuilt = Vec::new();
    core::write_stored_zip(&mut rebuilt, &members).unwrap();
    assert!(rebuilt == archive, "the export must use the fw-core archive format");
    let field = |at: usize| u16::from_le_bytes(archive[at..at + 2].try_into().unwrap());
    assert_eq!((field(8), (field(10), field(12))), (0, core::dos_date_time()));
    let crc = u32::from_le_bytes(archive[14..18].try_into().unwrap());
    assert_eq!(crc, core::crc32(members.values().next().unwrap()));
    std::fs::remove_dir_all(root).unwrap();
}
