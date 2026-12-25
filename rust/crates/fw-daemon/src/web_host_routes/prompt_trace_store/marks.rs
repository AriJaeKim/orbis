//! When a turn reached its provider and when the provider first answered.

use super::*;

/// Observed moments of one turn. `None` means not observed, never zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::web_host_routes) struct TurnMarks {
    /// The provider process or request was first handed the prompt.
    pub(in crate::web_host_routes) spawned_at: Option<DateTime<Utc>>,
    /// First thinking, text or tool event from the provider.
    pub(in crate::web_host_routes) first_event_at: Option<DateTime<Utc>>,
    /// First non-empty reply text.
    pub(in crate::web_host_routes) first_token_at: Option<DateTime<Utc>>,
}

impl TurnMarks {
    /// Journal column and API field names, with their values.
    pub(in crate::web_host_routes) fn fields(&self) -> [(&'static str, Option<String>); 3] {
        let text = |at: Option<DateTime<Utc>>| at.map(|at| at.to_rfc3339());
        [
            ("spawned_at", text(self.spawned_at)),
            ("first_event_at", text(self.first_event_at)),
            ("first_token_at", text(self.first_token_at)),
        ]
    }

    pub(in crate::web_host_routes) fn write(&self, turn: &mut Value) {
        for (name, value) in self.fields() {
            turn[name] = json!(value);
        }
    }

    /// Daemon status events before or after the spawn are not provider output.
    pub(super) fn observe(&mut self, event: &PromptTraceEvent) {
        if self.spawned_at.is_none() || self.first_token_at.is_some() {
            return;
        }
        let token = event.kind == "delta" && !event.detail.is_empty();
        if token || matches!(event.kind.as_str(), "thinking" | "tool_call" | "tool_result") {
            let now = Utc::now();
            self.first_event_at.get_or_insert(now);
            if token {
                self.first_token_at = Some(now);
            }
        }
    }
}

impl PromptTraceStore {
    /// Keep the first spawn of `id`. A fallback attempt does not move it.
    pub(in crate::web_host_routes) fn mark_spawned(&self, id: &str, at: DateTime<Utc>) {
        self.with_entry(id, |entry| {
            entry.marks.spawned_at.get_or_insert(at);
        });
    }

    /// Marks of a turn that reached its provider, or `None`.
    pub(in crate::web_host_routes) fn marks(&self, id: &str) -> Option<TurnMarks> {
        let inner = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.entries.get(id).map(|entry| entry.marks).filter(|marks| marks.spawned_at.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "marks-prompt";

    fn push(store: &PromptTraceStore, kind: &str, detail: &str) {
        store.push_event(ID, PromptTraceEvent::new(kind, "event", detail, "running", 0));
    }

    #[test]
    fn marks_only_provider_output_after_the_spawn() {
        let store = PromptTraceStore::new();
        push(&store, "delta", "before the spawn");
        assert_eq!(store.marks(ID), None);

        let spawned = Utc::now();
        store.mark_spawned(ID, spawned);
        push(&store, "status", "daemon note");
        push(&store, "delta", "");
        let quiet = store.marks(ID).unwrap();
        assert_eq!((quiet.spawned_at, quiet.first_event_at, quiet.first_token_at), (Some(spawned), None, None));

        push(&store, "thinking", "plan");
        let thinking = store.marks(ID).unwrap();
        assert!(thinking.first_event_at.is_some() && thinking.first_token_at.is_none());

        push(&store, "delta", "Hello");
        push(&store, "delta", " again");
        store.mark_spawned(ID, Utc::now());
        let answered = store.marks(ID).unwrap();
        assert_eq!((answered.spawned_at, answered.first_event_at), (Some(spawned), thinking.first_event_at));
        assert!(answered.first_token_at >= answered.first_event_at);
    }
}
