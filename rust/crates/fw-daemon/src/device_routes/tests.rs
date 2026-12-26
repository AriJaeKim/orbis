use super::*;
use std::sync::Mutex;

struct FakeDeviceBackend {
    discovery: DeviceDiscovery,
    screenshot_result: Result<Vec<u8>, DeviceBackendError>,
    recorded_actions: Mutex<Vec<(String, DevicePlatform, ValidatedAction)>>,
}

impl FakeDeviceBackend {
    fn new(devices: Vec<DeviceInfo>) -> Self {
        Self {
            discovery: DeviceDiscovery {
                devices,
                adb_available: true,
                simctl_available: false,
            },
            screenshot_result: Ok(b"\x89PNG\r\n\x1a\nfake-png-bytes".to_vec()),
            recorded_actions: Mutex::new(Vec::new()),
        }
    }
}

impl DeviceBackend for FakeDeviceBackend {
    fn discover(&self) -> DeviceDiscovery {
        self.discovery.clone()
    }

    fn screenshot(
        &self,
        _device_id: &str,
        _platform: DevicePlatform,
    ) -> Result<Vec<u8>, DeviceBackendError> {
        self.screenshot_result.clone()
    }

    fn perform_action(
        &self,
        device_id: &str,
        platform: DevicePlatform,
        action: &ValidatedAction,
    ) -> Result<(), DeviceBackendError> {
        self.recorded_actions.lock().unwrap().push((
            device_id.to_owned(),
            platform,
            action.clone(),
        ));
        Ok(())
    }
}

#[test]
fn parses_adb_devices_list_output() {
    let sample = "\
* daemon not running; starting now at tcp:5037
* daemon started successfully
List of devices attached
emulator-5554          device product:sdk_gphone64_x86_64 model:sdk_gphone64_x86_64 device:emu64xa transport_id:1
127.0.0.1:5555         offline transport_id:2
-bad-flag-id           device model:Injected
R5CR999999             unauthorized usb:1-2 transport_id:3
";
    let devices = parse_adb_devices_output(sample);
    assert_eq!(devices.len(), 3);
    assert_eq!(devices[0].id, "emulator-5554");
    assert_eq!(devices[0].platform, DevicePlatform::Android);
    assert_eq!(devices[0].state, "device");
    assert_eq!(devices[0].model.as_deref(), Some("sdk_gphone64_x86_64"));
    assert_eq!(devices[0].name.as_deref(), Some("emu64xa"));
    assert_eq!(devices[0].transport_id.as_deref(), Some("1"));
    assert_eq!(devices[1].id, "127.0.0.1:5555");
    assert_eq!(devices[1].state, "offline");
    assert_eq!(devices[2].id, "R5CR999999");
    assert_eq!(devices[2].state, "unauthorized");
}

#[test]
fn parses_simctl_booted_devices_json() {
    let sample = r#"{
            "devices": {
                "com.apple.CoreSimulator.SimRuntime.iOS-18-1": [
                    {
                        "udid": "A1B2C3D4-E5F6-7890-ABCD-EF1234567890",
                        "name": "iPhone 16 Pro",
                        "state": "Booted",
                        "isAvailable": true
                    },
                    {
                        "udid": "11111111-2222-3333-4444-555555555555",
                        "name": "iPhone 15",
                        "state": "Shutdown",
                        "isAvailable": true
                    },
                    {
                        "udid": "22222222-2222-3333-4444-555555555555",
                        "name": "Unavailable",
                        "state": "Booted",
                        "isAvailable": false
                    }
                ]
            }
        }"#;
    let devices = parse_simctl_devices_output(sample);
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].id, "A1B2C3D4-E5F6-7890-ABCD-EF1234567890");
    assert_eq!(devices[0].platform, DevicePlatform::Ios);
    assert_eq!(devices[0].state, "booted");
    assert_eq!(devices[0].name.as_deref(), Some("iPhone 16 Pro"));
    assert_eq!(devices[0].model.as_deref(), Some("iOS-18-1"));
}

#[test]
fn validates_device_id_and_rejects_injection() {
    for ok in [
        "emulator-5554",
        "R5CR123456",
        "127.0.0.1:5555",
        "booted",
        "A1B2C3D4-E5F6-7890-ABCD-EF1234567890",
    ] {
        assert!(validate_device_id(ok).is_ok(), "{ok:?}");
    }
    for bad in [
        "", "-s", "--help", "../etc", "dev;rm", "dev id", "dev/1", "dev\\1", "dev$HOME", "dev`id`",
    ] {
        assert!(validate_device_id(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn validates_actions_and_blocks_shell_injection() {
    let tap = ActionBody {
        action: "tap".into(),
        platform: None,
        x: Some(120),
        y: Some(340),
        text: None,
        keyevent: None,
        url: None,
    };
    assert_eq!(
        validate_action_body(&tap),
        Ok(ValidatedAction::Tap { x: 120, y: 340 })
    );

    let bad_tap = ActionBody {
        action: "tap".into(),
        platform: None,
        x: Some(-1),
        y: Some(10),
        text: None,
        keyevent: None,
        url: None,
    };
    assert_eq!(
        validate_action_body(&bad_tap),
        Err("invalid_tap_coordinates")
    );

    let good_text = ActionBody {
        action: "text".into(),
        platform: None,
        x: None,
        y: None,
        text: Some("hello world 123".into()),
        keyevent: None,
        url: None,
    };
    assert_eq!(
        validate_action_body(&good_text),
        Ok(ValidatedAction::Text {
            text: "hello world 123".into()
        })
    );
    assert_eq!(
        encode_adb_input_text("hello world 123"),
        "hello%sworld%s123"
    );

    for injected in [
        "hello; rm -rf /",
        "$(whoami)",
        "`id`",
        "a|b",
        "a&b",
        "quote'here",
        "quote\"here",
        "line\nbreak",
    ] {
        assert!(validate_device_text(injected).is_err(), "{injected:?}");
    }

    assert_eq!(
        validate_keyevent("KEYCODE_HOME").as_deref(),
        Ok("KEYCODE_HOME")
    );
    assert_eq!(
        validate_keyevent("keycode_back").as_deref(),
        Ok("KEYCODE_BACK")
    );
    assert_eq!(validate_keyevent("66").as_deref(), Ok("66"));
    for bad_key in ["", "HOME", "KEYCODE_HOME;id", "1000", "-1", "KEYCODE_"] {
        assert!(validate_keyevent(bad_key).is_err(), "{bad_key:?}");
    }

    assert_eq!(
        validate_action_url("https://example.com/path?a=1").as_deref(),
        Ok("https://example.com/path?a=1")
    );
    for bad_url in [
        "file:///etc/passwd",
        "javascript:alert(1)",
        "https://example.com/?a=1&b=2", // `&` rejected to prevent device-shell metachar injection
        "https://example.com/;id",
        "https://user:pass@example.com/",
        "http://example.com:0/",
    ] {
        assert!(validate_action_url(bad_url).is_err(), "{bad_url:?}");
    }
}

#[test]
fn route_handlers_list_screenshot_and_action_with_fake_backend() {
    let backend = FakeDeviceBackend::new(vec![DeviceInfo {
        id: "emulator-5554".into(),
        platform: DevicePlatform::Android,
        state: "device".into(),
        model: Some("Pixel_8".into()),
        name: Some("emu".into()),
        transport_id: Some("1".into()),
    }]);

    let list_resp = respond_list_with_backend(None, &backend);
    assert_eq!(list_resp.status, 200);
    assert_eq!(list_resp.header("connection"), Some("close"));
    let list_json: serde_json::Value = serde_json::from_slice(&list_resp.body).unwrap();
    assert_eq!(list_json["ok"], true);
    assert_eq!(list_json["count"], 1);
    assert_eq!(list_json["devices"][0]["id"], "emulator-5554");

    let dir = std::env::temp_dir().join(format!(
        "fw_device_shot_{}_{}",
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let shot_resp =
        respond_screenshot_with_backend("emulator-5554", None, b"{}", &dir, &backend, Utc::now());
    assert_eq!(shot_resp.status, 200);
    let shot_json: serde_json::Value = serde_json::from_slice(&shot_resp.body).unwrap();
    assert_eq!(shot_json["ok"], true);
    assert_eq!(shot_json["mime"], "image/png");
    let saved_path = PathBuf::from(shot_json["path"].as_str().unwrap());
    assert!(saved_path.is_file());
    assert!(shot_json["url"].as_str().unwrap().starts_with("file:///"));
    let _ = std::fs::remove_dir_all(&dir);

    let action_resp = respond_action_with_backend(
        "emulator-5554",
        None,
        br#"{"action":"tap","x":50,"y":75}"#,
        &backend,
    );
    assert_eq!(action_resp.status, 200);
    let recorded = backend.recorded_actions.lock().unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].0, "emulator-5554");
    assert_eq!(recorded[0].1, DevicePlatform::Android);
    assert_eq!(recorded[0].2, ValidatedAction::Tap { x: 50, y: 75 });
}
