//! Persisted stores written by release 0.3.2 must still load, and a store written by a newer
//! release (one extra top-level field, `future_v040_flag`) must load wherever
//! `tests/fixtures/store_compat/v0.3.2/manifest.json` says `"forward_compat": "accepts"`.
//!
//! `"rejects_baselined"` pins a store whose root type still denies unknown fields. That is
//! known downgrade debt, listed in `tests/fixtures/store_compat/policy.json`. When the type is
//! relaxed, this test fails until the manifest says `"accepts"` and the allowlist row is gone.
use fw_daemon::{runtime::HttpConfig, schedules::ScheduleStore, toggles::ToggleStore};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/fixtures/store_compat/v0.3.2")
}

fn manifest() -> Value {
    serde_json::from_slice(&fs::read(fixtures().join("manifest.json")).unwrap()).unwrap()
}

/// A private state dir holding `fixture` under the name the daemon reads; removed on drop.
struct StateDir(PathBuf);

impl StateDir {
    fn with(fixture: &str, store_name: &str) -> Self {
        let mut id = [0; 16];
        getrandom::fill(&mut id).unwrap();
        let base = std::env::temp_dir();
        #[cfg(target_os = "macos")]
        let base = fs::canonicalize(base).unwrap();
        let dir = base.join(format!("fw-store-compat-{}", hex::encode(id)));
        fs::create_dir(&dir).unwrap();
        fs::copy(fixtures().join(fixture), dir.join(store_name)).unwrap();
        Self(dir)
    }
}

impl Drop for StateDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Load the base fixture (must succeed) and the forward fixture (must match the manifest).
fn check(store_name: &str, load: impl Fn(&Path) -> Result<(), String>) {
    let manifest = manifest();
    let entry = &manifest["stores"][store_name];
    assert_eq!(entry["loader"], "rust", "{store_name} is not loaded here");
    let base = StateDir::with(entry["base"].as_str().unwrap(), store_name);
    load(&base.0).unwrap_or_else(|e| panic!("{store_name}: the 0.3.2 file no longer loads: {e}"));
    let forward = StateDir::with(entry["forward"].as_str().unwrap(), store_name);
    let loaded = load(&forward.0);
    match entry["forward_compat"].as_str().unwrap() {
        "accepts" => loaded.unwrap_or_else(|e| {
            panic!("{store_name}: a file with an unknown future field no longer loads: {e}")
        }),
        "rejects_baselined" => assert!(
            loaded.is_err(),
            "{store_name} now tolerates unknown fields: set forward_compat to \"accepts\" in the \
             manifest and drop its root type from strict_persisted_allowlist"
        ),
        other => panic!("{store_name}: unknown forward_compat {other:?}"),
    }
}

#[test]
fn toggles_json_from_0_3_2_loads() {
    check("toggles.json", |dir| {
        let state = ToggleStore::new(dir).load().map_err(|e| format!("{e:?}"))?;
        // The values come from the file, not from the defaults a missing file would give.
        if !state.auto_clear || !state.gate_queue_enabled || state.providers.len() != 2 {
            return Err("toggles.json was not read".into());
        }
        Ok(())
    });
}

#[test]
fn schedules_json_from_0_3_2_loads() {
    check("schedules.json", |dir| {
        let store =
            ScheduleStore::open(dir.join("schedules.json")).map_err(|e| format!("{e:?}"))?;
        let items = store.list().map_err(|e| format!("{e:?}"))?;
        let ids: Vec<&str> = items.iter().map(|item| item.id.as_str()).collect();
        if ids != ["sched-00a1b2c3d4e5f607", "sched-1122334455667788"] {
            return Err(format!("unexpected schedules: {ids:?}"));
        }
        Ok(())
    });
}

#[test]
fn config_json_from_0_3_2_loads() {
    check("config.json", |dir| {
        let http = HttpConfig::load(dir).map_err(|e| e.to_string())?;
        // An unreadable config.json falls back to "off", so a set port proves it was parsed.
        if !http.enabled || http.port != 48213 {
            return Err("config.json was not read".into());
        }
        Ok(())
    });
}
