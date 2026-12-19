//! Daemon-owned work threads for schedules routed to `work_thread`.
//!
//! Each schedule gets one deterministic thread, `sched-<16 hex>`, derived from
//! its schedule ID. The thread is created on first use and reused after that.
//! Resolution never falls back to `main-console`.
//!
//! The daemon stamps [`SCHEDULED_WORK_ROLE`] on the threads it creates here.
//! Callers cannot set a thread role, so an existing thread at the derived ID
//! is reused only when it carries that role, is not archived and belongs to
//! no project. Anything else fails closed instead of handing scheduled runs
//! to a thread someone else created.

use super::{
    MAIN_CONSOLE_PROVIDER, MAIN_CONSOLE_THREAD_ID, MAX_TITLE_LEN, NewThread, StoreError,
    ThreadStore, validate_id,
};
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};

const TITLE_PREFIX: &str = "[Sched] ";

/// Thread role stamped on daemon-created scheduled work threads.
pub const SCHEDULED_WORK_ROLE: &str = "scheduled-work";

/// Prefix of every scheduled work thread ID. Callers may not create thread IDs
/// with this prefix (compared case-insensitively).
pub const SCHEDULED_WORK_ID_PREFIX: &str = "sched-";

/// Whether a caller-supplied thread ID falls in the reserved scheduled range.
#[must_use]
pub fn is_reserved_scheduled_id(id: &str) -> bool {
    id.get(..SCHEDULED_WORK_ID_PREFIX.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(SCHEDULED_WORK_ID_PREFIX))
}

fn owned_by_scheduler(thread: &super::ThreadRecord) -> bool {
    thread.role.as_deref() == Some(SCHEDULED_WORK_ROLE)
        && !thread.archived
        && thread.project_id.is_none()
}

fn claim(thread: &super::ThreadRecord, id: &str) -> Result<String, StoreError> {
    if owned_by_scheduler(thread) {
        Ok(id.to_owned())
    } else {
        Err(StoreError::AlreadyExists(format!(
            "thread {id} is not a scheduled work thread"
        )))
    }
}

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
        Ok(thread) => return claim(&thread, &id),
        Err(StoreError::NotFound(_)) => {}
        Err(err) => return Err(err),
    }
    let (provider, model) = seed(provider, model);
    let created = {
        let _guard = store.thread_lock()?;
        store.create_thread_locked(
            NewThread {
                id: Some(id.clone()),
                title: title_for(name),
                provider,
                model,
                project_id: None,
            },
            Some(SCHEDULED_WORK_ROLE.to_owned()),
            Vec::new(),
            now,
        )
    };
    match created {
        Ok(_) => Ok(id),
        // Lost a creation race: re-check ownership of whoever won.
        Err(conflict @ StoreError::AlreadyExists(_)) => match store.get_thread(&id) {
            Ok(thread) => claim(&thread, &id),
            // An earlier parent may still have retained delegate history.
            Err(StoreError::NotFound(_)) => Err(conflict),
            Err(err) => Err(err),
        },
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
        assert_eq!(thread.role.as_deref(), Some(SCHEDULED_WORK_ROLE));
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

    #[test]
    fn reserved_prefix_is_case_insensitive() {
        assert!(is_reserved_scheduled_id("sched-0123"));
        assert!(is_reserved_scheduled_id("SCHED-0123"));
        assert!(!is_reserved_scheduled_id("sched"));
        assert!(!is_reserved_scheduled_id("thr_sched-1"));
    }

    #[test]
    fn precreated_unowned_thread_cannot_hijack_a_scheduled_work_thread() {
        let root = crate::storage::tests::temp_root("fw-threads-scheduled-hijack");
        let store = ThreadStore::open(&root).unwrap();
        let now = Utc::now();
        let id = scheduled_work_thread_id("sched-victim");
        // An unrelated thread precreated at the derived ID carries no scheduler role.
        store
            .create_thread(
                NewThread {
                    id: Some(id.clone()),
                    title: "unrelated".into(),
                    provider: MAIN_CONSOLE_PROVIDER.into(),
                    model: super::super::MAIN_CONSOLE_MODEL.into(),
                    project_id: None,
                },
                now,
            )
            .unwrap();
        let err = ensure_scheduled_work_thread(&store, "sched-victim", "Nightly", None, None, now)
            .unwrap_err();
        assert!(matches!(err, StoreError::AlreadyExists(_)));
        assert_eq!(store.get_thread(&id).unwrap().title, "unrelated");

        // A scheduler-owned thread that is archived or in a project is not reused.
        let owned =
            ensure_scheduled_work_thread(&store, "sched-owned", "Owned", None, None, now).unwrap();
        let mut thread = store.get_thread(&owned).unwrap();
        assert!(owned_by_scheduler(&thread));
        thread.archived = true;
        assert!(claim(&thread, &owned).is_err());
        thread.archived = false;
        thread.project_id = Some("demo".into());
        assert!(claim(&thread, &owned).is_err());
        let _ = std::fs::remove_dir_all(root);
    }
}
