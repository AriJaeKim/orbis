use super::{
    *,
    handoff::sanitize_handoff,
    model::{SESSIONS_DIR, StoredClearEvents, StoredThread, StoredThreadBody},
    wake::COMPACTED_PREVIEW_ELLIPSIS,
};
use crate::{
    context_policy::ContextPolicy,
    storage::tests::{RedirectFixture, temp_root},
};
use std::{
    fs::OpenOptions,
    io::Write,
    time::{Duration, Instant},
};

mod clear;
mod delegates;
mod effort;
mod handoff;
mod lineage;
mod lifecycle;
mod projects;
mod read_paths;
mod tail_and_wake;

fn fixed_time(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
}

pub(super) fn new_thread(store: &ThreadStore, id: &str) -> ThreadRecord {
    store
        .create_thread(
            NewThread {
                id: Some(id.into()),
                title: "Test thread".into(),
                provider: "codex".into(),
                model: "m".into(),
                project_id: None,
            },
            fixed_time("2026-12-06T10:00:00Z"),
        )
        .unwrap()
}

fn input(id: &str, content: String) -> NewMessage {
    NewMessage {
        id: Some(id.into()),
        role: "user".into(),
        content,
        finish_reason: None,
        partial: false,
    }
}
