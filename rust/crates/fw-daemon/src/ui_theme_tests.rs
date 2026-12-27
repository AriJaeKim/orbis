use super::*;
use serde_json::Value;

fn temp_dir(label: &str) -> PathBuf {
    crate::storage::tests::temp_root(label)
}

fn decode_body(resp: Response) -> (u16, Value) {
    let val: Value = serde_json::from_slice(&resp.body).expect("json response");
    (resp.status, val)
}

#[test]
fn stale_desktop_change_cannot_replace_web_gallery() {
    let tmp = temp_dir("ui-theme-conflict");
    let web = br#"{"interface_style":"gallery"}"#;
    let desktop = br#"{"interface_style":"material","expected_revision":0}"#;
    assert_eq!(respond_ui_theme_patch(&tmp, web).status, 200);
    assert_eq!(respond_ui_theme_patch(&tmp, desktop).status, 409);
    let (_, saved) = decode_body(respond_ui_theme_get(&tmp));
    assert_eq!(saved["revision"], 1);
    assert_eq!(saved["interface_style"], "gallery");
}

#[test]
fn get_returns_defaults_before_first_write() {
    let tmp = temp_dir("ui-theme-defaults");
    let (status, body) = decode_body(respond_ui_theme_get(&tmp));
    assert_eq!(status, 200);
    assert_eq!(body["ok"], true);
    assert_eq!(body["revision"], 0);
    assert_eq!(body["theme_preset"], DEFAULT_THEME_PRESET);
    assert_eq!(body["interface_style"], DEFAULT_INTERFACE_STYLE);
    assert_eq!(body["sidebar_rows"]["density"], DEFAULT_SIDEBAR_DENSITY);
    assert_eq!(body["sidebar_rows"]["show_snippet"], true);
    assert_eq!(body["sidebar_rows"]["show_meta"], true);
    assert_eq!(body["sidebar_rows"]["show_badges"], true);
    assert_eq!(body["sidebar_rows"]["show_status_dot"], true);
}

#[test]
fn patch_merges_partial_updates_and_persists_across_reads() {
    let tmp = temp_dir("ui-theme-patch");
    let patch1 = br#"{"theme_preset":"midnight-neon","sidebar_rows":{"density":"compact","show_snippet":false}}"#;
    let (status, body) = decode_body(respond_ui_theme_patch(&tmp, patch1));
    assert_eq!(status, 200);
    assert_eq!(body["revision"], 1);
    assert_eq!(body["theme_preset"], "midnight-neon");
    assert_eq!(body["interface_style"], "glass");
    assert_eq!(body["sidebar_rows"]["density"], "compact");
    assert_eq!(body["sidebar_rows"]["show_snippet"], false);
    assert_eq!(body["sidebar_rows"]["show_meta"], true);
    assert!(body["updated_at"].as_str().is_some());

    let patch2 = br#"{"interface_style":"instrument","sidebar_rows":{"show_badges":false}}"#;
    let (status, body) = decode_body(respond_ui_theme_patch(&tmp, patch2));
    assert_eq!(status, 200);
    assert_eq!(body["revision"], 2);
    assert_eq!(body["theme_preset"], "midnight-neon");
    assert_eq!(body["interface_style"], "instrument");
    assert_eq!(body["sidebar_rows"]["density"], "compact");
    assert_eq!(body["sidebar_rows"]["show_snippet"], false);
    assert_eq!(body["sidebar_rows"]["show_badges"], false);

    let (status, read_back) = decode_body(respond_ui_theme_get(&tmp));
    assert_eq!(status, 200);
    assert_eq!(read_back, body);
}

#[test]
fn patch_reset_restores_defaults_and_increments_revision() {
    let tmp = temp_dir("ui-theme-reset");
    let _ = respond_ui_theme_patch(
        &tmp,
        br#"{"theme_preset":"alabaster","interface_style":"gallery","sidebar_rows":{"density":"spacious","show_meta":false}}"#,
    );
    let (status, body) = decode_body(respond_ui_theme_patch(&tmp, br#"{"reset":true}"#));
    assert_eq!(status, 200);
    assert_eq!(body["revision"], 2);
    assert_eq!(body["theme_preset"], DEFAULT_THEME_PRESET);
    assert_eq!(body["interface_style"], DEFAULT_INTERFACE_STYLE);
    assert_eq!(body["sidebar_rows"]["density"], DEFAULT_SIDEBAR_DENSITY);
    assert_eq!(body["sidebar_rows"]["show_meta"], true);
}

#[test]
fn patch_rejects_invalid_values_unknown_fields_and_empty_body() {
    let tmp = temp_dir("ui-theme-invalid");
    for (payload, expected_code) in [
        (b"".as_slice(), "empty_body"),
        (b"{}", "empty_theme_patch"),
        (b"{\"sidebar_rows\":{}}", "empty_theme_patch"),
        (b"{\"theme_preset\":\"rainbow\"}", "invalid_theme_preset"),
        (
            b"{\"interface_style\":\"brutalist\"}",
            "invalid_interface_style",
        ),
        (
            b"{\"sidebar_rows\":{\"density\":\"tiny\"}}",
            "invalid_sidebar_density",
        ),
        (b"{\"unknown\":true}", "invalid_request"),
    ] {
        let (status, body) = decode_body(respond_ui_theme_patch(&tmp, payload));
        assert_eq!(status, 400, "payload={}", String::from_utf8_lossy(payload));
        assert_eq!(body["error"]["code"], expected_code);
    }
}

#[test]
fn material_interface_style_persists_to_the_store_and_reloads() {
    let tmp = temp_dir("ui-theme-material");
    let (status, body) = decode_body(respond_ui_theme_patch(
        &tmp,
        br#"{"interface_style":"material"}"#,
    ));
    assert_eq!(status, 200);
    assert_eq!(body["interface_style"], "material");

    // A restarted daemon has only the file to read from.
    let stored: Value =
        serde_json::from_slice(&std::fs::read(tmp.join(UI_THEME_FILE_NAME)).unwrap()).unwrap();
    assert_eq!(stored["interface_style"], "material");
    let (status, read_back) = decode_body(respond_ui_theme_get(&tmp));
    assert_eq!(status, 200);
    assert_eq!(read_back["interface_style"], "material");
    assert!(read_back["supported_interface_styles"]
        .as_array()
        .unwrap()
        .iter()
        .any(|style| style == "material"));
}

#[test]
fn corrupt_store_is_reported_not_silently_overwritten() {
    let tmp = temp_dir("ui-theme-corrupt");
    std::fs::write(tmp.join(UI_THEME_FILE_NAME), b"{not-json").unwrap();
    let (status, body) = decode_body(respond_ui_theme_get(&tmp));
    assert_eq!(status, 500);
    assert_eq!(body["error"]["code"], "ui_theme_store_corrupt");
}
