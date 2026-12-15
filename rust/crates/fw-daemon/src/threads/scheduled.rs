//! Daemon-owned work threads for schedules routed to `work_thread`.
//!
//! Each schedule gets one deterministic thread, `sched-<16 hex>`, derived from
//! its schedule ID. The thread is created on first use and reused after that.
//! Resolution never falls back to `main-console`.

use super::{
    MAIN_CONSOLE_PROVIDER, MAIN_CONSOLE_THREAD_ID, MAX_TITLE_LEN, NewThread, StoreError,
    ThreadStore, validate_id,
};
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};

const TITLE_PREFIX: &str = "[Sched] ";

/// The work thread ID for a schedule: `sched-` plus the first 16 hex digits of
/// SHA-256 over the schedule ID.
#[must_use]
pub fn scheduled_work_thread_id(schedule_id: &str) -> String {
    let digest = Sha256::digest(schedule_id.as_bytes());
    format!("sched-{}", &hex::encode(digest)[..16])
}

fn title_for(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let mut title = format!("{TITLE_PREFIX}{}", clean.trim());
    let mut end = title.len().min(MAX_TITLE_LEN);
    while !title.is_char_boundary(end) {
        end -= 1;
    }
    title.truncate(end);
    title
}

/// Seed the thread with the schedule's provider and model when the thread
/// store accepts them, else with the main console defaults.
fn seed(provider: Option<&str>, model: Option<&str>) -> (String, String) {
    let provider = provider.map(|p| p.trim().to_ascii_lowercase());
    let provider = match provider.as_deref() {
        Some("antigravity") => Some("agy".to_owned()),
        other => other.map(str::to_owned),
    };
    let model = model.map(str::trim).filter(|m| !m.is_empty());
    match (provider, model) {
        (Some(p), Some(m))
            if matches!(
                p.as_str(),
                "claude" | "codex" | "agy" | "bonsai" | "freehand"
            ) && super::validate_model(m).is_ok() =>
        {
            (p, m.to_owned())
        }
        _ => (
            MAIN_CONSOLE_PROVIDER.to_owned(),
            super::MAIN_CONSOLE_MODEL.to_owned(),
        ),
    }
}

/// Return the schedule's work thread ID, creating the thread if it is missing.
///
/// # Errors
/// Returns the store error when the thread can be neither read nor created.
pub fn ensure_scheduled_work_thread(
    store: &ThreadStore,
    schedule_id: &str,
    name: &str,
    provider: Option<&str>,
    model: Option<&str>,
    now: DateTime<Utc>,
) -> Result<String, StoreError> {
    let id = scheduled_work_thread_id(schedule_id);
    validate_id(&id)?;
    debug_assert_ne!(id, MAIN_CONSOLE_THREAD_ID);
    match store.get_thread(&id) {
        Ok(_) => return Ok(id),
        Err(StoreError::NotFound(_)) => {}
        Err(err) => return Err(err),
    }
    let (provider, model) = seed(provider, model);
    let created = store.create_thread(
        NewThread {
            id: Some(id.clone()),
            title: title_for(name),
            provider,
            model,
            project_id: None,
        },
        now,
    );
    match created {
        Ok(_) | Err(StoreError::AlreadyExists(_)) => Ok(id),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_thread_id_is_deterministic_valid_and_never_main_console() {
        let a = scheduled_work_thread_id("sched-0123456789abcdef");
        assert_eq!(a, scheduled_work_thread_id("sched-0123456789abcdef"));
        assert_ne!(a, scheduled_work_thread_id("sched-fedcba9876543210"));
        assert_eq!(a.len(), "sched-".len() + 16);
        assert!(validate_id(&a).is_ok());
        assert_ne!(a, MAIN_CONSOLE_THREAD_ID);
    }

    #[test]
    fn title_is_bounded_and_seed_falls_back_to_console_defaults() {
        let long = "é".repeat(400);
        let title = title_for(&long);
        assert!(title.len() <= MAX_TITLE_LEN && title.starts_with(TITLE_PREFIX));
        assert_eq!(seed(Some("Claude"), Some("opus")).0, "claude");
        assert_eq!(seed(Some("antigravity"), Some("m")).0, "agy");
        assert_eq!(seed(Some("auto"), None).0, MAIN_CONSOLE_PROVIDER);
        assert_eq!(seed(Some("claude"), None).0, MAIN_CONSOLE_PROVIDER);
    }

    #[test]
    fn ensure_creates_once_then_reuses_the_same_thread() {
        let root = crate::storage::tests::temp_root("fw-threads-scheduled");
        let store = ThreadStore::open(&root).unwrap();
        let now = Utc::now();
        let id = ensure_scheduled_work_thread(
            &store,
            "sched-aa",
            "Nightly sweep",
            Some("claude"),
            Some("claude-opus-5-5"),
            now,
        )
        .unwrap();
        let thread = store.get_thread(&id).unwrap();
        assert_eq!(thread.title, "[Sched] Nightly sweep");
        assert_eq!(thread.provider, "claude");
        assert!(thread.project_id.is_none());
        let again =
            ensure_scheduled_work_thread(&store, "sched-aa", "Renamed", None, None, now).unwrap();
        assert_eq!(again, id);
        assert_eq!(
            store.get_thread(&id).unwrap().title,
            "[Sched] Nightly sweep"
        );
        let ids: Vec<_> = store
            .list_threads()
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(ids.iter().filter(|t| **t == id).count(), 1);
        let _ = std::fs::remove_dir_all(root);
    }
}
