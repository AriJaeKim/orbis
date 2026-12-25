//! Copies tool calls from the live buffer into the persisted history.
#![forbid(unsafe_code)]

use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::{Arc, Mutex, OnceLock, PoisonError},
};

use super::{PromptTraceEvent, PromptTraceStore, WebHostConfig};
use crate::trace_history::{Timing, TraceHistory, TraceRecord};

/// Prompts whose thread is remembered at once.
const MAX_BOUND_PROMPTS: usize = 256;

#[derive(Debug, Default)]
pub(super) struct HistoryLink {
    sink: OnceLock<Arc<TraceHistory>>,
    threads: Mutex<Bindings>,
}

/// Prompt to thread, evicted in the order the prompts were bound.
#[derive(Debug, Default)]
struct Bindings {
    by_prompt: HashMap<String, String>,
    order: VecDeque<String>,
}

impl Bindings {
    fn bind(&mut self, prompt_id: &str, thread_id: &str) {
        let known = self
            .by_prompt
            .insert(prompt_id.to_owned(), thread_id.to_owned());
        if known.is_none() {
            self.order.push_back(prompt_id.to_owned());
            if self.order.len() > MAX_BOUND_PROMPTS
                && let Some(oldest) = self.order.pop_front()
            {
                self.by_prompt.remove(&oldest);
            }
        }
    }

    fn unbind(&mut self, prompt_id: &str) {
        if self.by_prompt.remove(prompt_id).is_some() {
            self.order.retain(|id| id != prompt_id);
        }
    }
}

impl HistoryLink {
    pub(super) fn wants(&self, event: &PromptTraceEvent) -> bool {
        self.sink.get().is_some()
            && event.tool_call_id.is_some()
            && matches!(event.kind.as_str(), "tool_call" | "tool_result")
    }

    pub(super) fn persist(&self, prompt_id: &str, event: &PromptTraceEvent) {
        let Some((sink, call_id)) = self.sink.get().zip(event.tool_call_id.as_deref()) else {
            return;
        };
        let thread_id = self
            .threads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .by_prompt
            .get(prompt_id)
            .cloned();
        let finished = event.kind == "tool_result";
        sink.record(&TraceRecord {
            thread_id: thread_id.as_deref(),
            run_id: prompt_id,
            call_id,
            tool_name: event.tool_name.as_deref(),
            state: &event.status,
            // A call's detail is its input, which is not kept.
            output: finished.then_some(event.detail.as_str()),
            finished,
            timing: Timing::Turn(Some(event.elapsed_ms)),
        });
    }
}

impl WebHostConfig {
    /// Persist this host's tool calls under `state_dir`.
    #[must_use]
    pub(crate) fn with_trace_history(self, state_dir: &Path) -> Self {
        self.prompt_trace_store.attach_history(state_dir);
        self
    }
}

impl PromptTraceStore {
    /// Keep a persisted copy of tool calls under `state_dir`. The first call wins.
    pub(crate) fn attach_history(&self, state_dir: &Path) {
        let _ = self.history.sink.set(TraceHistory::shared(state_dir));
    }

    pub(crate) fn history(&self) -> Option<&Arc<TraceHistory>> {
        self.history.sink.get()
    }

    /// Name the thread a prompt belongs to, for its persisted rows.
    pub(crate) fn bind_thread(&self, prompt_id: &str, thread_id: Option<&str>) {
        let mut threads = self
            .history
            .threads
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match thread_id {
            Some(thread_id) => threads.bind(prompt_id, thread_id),
            None => threads.unbind(prompt_id),
        }
    }

    #[cfg(test)]
    pub(crate) fn bound_thread(&self, prompt_id: &str) -> Option<String> {
        self.history
            .threads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .by_prompt
            .get(prompt_id)
            .cloned()
    }
}
