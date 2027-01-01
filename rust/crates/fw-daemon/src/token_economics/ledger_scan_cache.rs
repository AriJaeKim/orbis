//! The daemon owns SQLite, while fw-meters owns the v2 ledger codec.
use crate::{storage, token_economics::state_store};
use fw_meters::transcript_reader::{
    CacheLoad, MAX_CACHE_BYTES, SCAN_CACHE_FILE_NAME, ScanCache, ScanCacheStore,
    install_scan_cache_store,
};
use std::{io, path::Path};

struct LedgerStore;

pub(super) fn install(dir: &Path) {
    install_scan_cache_store(&LedgerStore);
    for name in [SCAN_CACHE_FILE_NAME, "ledger_scan_cache.json"] {
        let path = dir.join(name);
        if (path.exists() || path.with_extension("sqlite3").exists())
            && let Err(err) = LedgerStore.load(&path)
        {
            eprintln!("ledger scan cache unavailable: {err}");
        }
    }
}

fn lock(path: &Path) -> io::Result<fw_core::storage::SidecarLock> {
    let mut name = path.as_os_str().to_owned();
    name.push(".lock");
    storage::store_lock(Path::new(&name))
}

fn read(path: &Path) -> io::Result<Option<ScanCache>> {
    state_store::snapshot(
        &path.with_extension("sqlite3"),
        path,
        MAX_CACHE_BYTES as usize,
        |bytes| {
            let cache = ScanCache::decode(bytes);
            if cache.load_status() == CacheLoad::Discarded {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "invalid or newer ledger cache",
                ));
            }
            Ok(cache)
        },
        |_, _| Ok(state_store::Successor::Accept),
    )
}

impl ScanCacheStore for LedgerStore {
    fn load(&self, path: &Path) -> io::Result<Option<ScanCache>> {
        let _lock = lock(path)?;
        read(path)
    }

    fn save(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let _lock = lock(path)?;
        let database = path.with_extension("sqlite3");
        let limit = MAX_CACHE_BYTES as usize;
        // The old file may be malformed. Check both headers independently
        // instead of requiring a successful full load before a rebuild.
        state_store::transaction(&database, |db, fresh| {
            let saved = state_store::get(db, "snapshot", limit)?;
            if let Some(saved) = &saved {
                ScanCache::check_replaceable(saved)?;
            }
            match state_store::export(path, limit, saved.as_deref()) {
                Ok(export) if saved.as_deref() != Some(export.as_ref()) => {
                    ScanCache::check_replaceable(&export)?;
                    if fresh {
                        state_store::put(db, "snapshot", &export, true)?;
                    }
                }
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
            Ok(())
        })?;
        state_store::publish(&database, path, bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execution_journal::state_store_tests::{future, original};
    use crate::storage::tests::TempDir;
    use fw_meters::LedgerFormat;
    use std::fs;

    #[test]
    fn rebuilds_bad_or_older_cache_but_never_overwrites_future_json() {
        let dir = TempDir::new("cache-rebuild");
        let path = dir.path().join(SCAN_CACHE_FILE_NAME);
        install(dir.path());
        for previous in [b"bad".as_slice(), br#"{"version":1,"files":[]}"#] {
            fs::write(&path, previous).unwrap();
            assert_eq!(ScanCache::load(&path).load_status(), CacheLoad::Discarded);
            ScanCache::new().save(&path).unwrap();
            assert!(matches!(
                ScanCache::load(&path).load_status(),
                CacheLoad::Loaded { .. }
            ));
        }
        let newer = br#"{"version":3,"files":[]}"#;
        fs::write(&path, newer).unwrap();
        assert_eq!(
            ScanCache::new().save(&path).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        assert_eq!(fs::read(path).unwrap(), newer);
    }

    #[test]
    fn ledger_scan_cache_import_resume_export_and_fence() {
        for name in [SCAN_CACHE_FILE_NAME, "ledger_scan_cache.json"] {
            let dir = TempDir::new("legacy-ledger");
            let transcript = dir.path().join("tokens.jsonl");
            let line = concat!(
                r#"{"type":"assistant","requestId":"req-1","timestamp":"2026-12-05T00:00:01Z","message":{"id":"msg-1","model":"claude-model","usage":{"input_tokens":10,"output_tokens":1}}}"#,
                "\n"
            );
            fs::write(&transcript, line).unwrap();
            let path = dir.path().join(name);
            let db = path.with_extension("sqlite3");
            let mut cache = ScanCache::new();
            cache.scan_file(&transcript, LedgerFormat::Claude).unwrap();
            let legacy = dir.path().join("fixture.json");
            cache.save(&legacy).unwrap();
            let fixture = fs::read(&legacy).unwrap();
            fs::write(&path, &fixture).unwrap();
            install(dir.path());
            let mut cache = ScanCache::load(&path);
            assert_eq!(cache.len(), 1);
            let scan = cache.scan_file(&transcript, LedgerFormat::Claude).unwrap();
            assert_eq!(scan.resumed_from, line.len() as u64);
            let second = dir.path().join("more.jsonl");
            fs::write(&second, line).unwrap();
            cache.scan_file(&second, LedgerFormat::Claude).unwrap();
            cache.save(&path).unwrap();
            original(&db, "snapshot", &fixture, 1);
            let rollback = fs::read(&path).unwrap();
            assert_eq!(ScanCache::decode(&rollback).len(), 2);
            let restored = TempDir::new("restored-ledger");
            fs::write(restored.path().join(name), &rollback).unwrap();
            assert_eq!(ScanCache::load(&restored.path().join(name)).len(), 2);
            future(&db);
            assert_eq!(ScanCache::load(&path).load_status(), CacheLoad::Discarded);
            assert!(cache.save(&path).is_err());
            assert_eq!(fs::read(&path).unwrap(), rollback);
        }
    }
}
