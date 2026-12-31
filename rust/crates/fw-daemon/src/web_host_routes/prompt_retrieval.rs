//! Retrieve context for a prompt, inline or after an asynchronous turn was accepted.
//!
//! An asynchronous send gets its 202 as soon as the turn is durable. Retrieval can
//! take up to the RAG stage timeout, so it runs after that, on the same prompt
//! worker and under the same thread slot. The accepted prompt already passed every
//! size and isolation check, so retrieved text that fails one is left out instead of
//! failing the turn.

use super::*;

/// Trace of one retrieval, kept for the response, the reply metadata and the trace store.
pub(super) type RagTrace = (RagTraceRecord, RagTracePayload);

/// Everything one retrieval needs, owned so it can outlive request preparation.
pub(super) struct Retrieval {
    pub stage: Arc<DynamicRagStage>,
    pub raw_prompt: String,
    pub category: String,
    pub touched_paths: Vec<String>,
    pub project: Option<String>,
    pub mode: Option<String>,
    pub device_tier_override: Option<DeviceTier>,
    pub auto_inject_override: Option<bool>,
    pub has_inline_file_context: bool,
}

/// Limits the recorded turn was admitted under.
pub(super) struct AdmittedLimits {
    /// The provider takes the prompt and protected history as process arguments.
    pub cli_arguments: bool,
    /// Context window that sized the recorded history, for a single known target.
    pub history_window: Option<u64>,
    pub interactive_pin: bool,
    /// Bytes allowed on top of the user's own prompt, for a turn with frozen context.
    pub supplement_bytes: Option<usize>,
}

/// The accepted prompt runs without the retrieved text, and the trace says why.
fn left_out((mut record, _): RagTrace, reason: &str, prompt: &str) -> RagTrace {
    record.rag_reason = reason.to_owned();
    record.rag_status = crate::dynamic_rag::RagStageStatus::Skipped.as_str().to_owned();
    // A rejected first-turn pointer may itself contain the excluded text.
    record.rag_sources.clear();
    record.injected_bytes = 0;
    record.retrieval_receipt.injected_count = 0;
    let payload = build_rag_trace_payload(&record, prompt.len(), prompt);
    (record, payload)
}

impl AdmittedLimits {
    /// Repeat the checks of `record_prompt` for the prompt with retrieved text.
    fn check(
        &self,
        request: &mut ResolvedPromptRequest,
        policy: Option<&mut AutoRoutePolicy>,
        raw_bytes: usize,
    ) -> Result<(), &'static str> {
        if let Some(limit) = self.supplement_bytes {
            routine::refit_supplement(request, raw_bytes, limit).map_err(|()| "dropped_supplement_limit")?;
        }
        if let Some(window) = self.history_window {
            request.refit_history(window).map_err(|_| "dropped_history_limit")?;
        }
        if self.cli_arguments {
            cli_command_spec::check_handoff_budget(request).map_err(|_| "dropped_argument_limit")?;
        }
        if let Some(policy) = policy {
            prompt_dispatch::check_explicit(policy, request, self.interactive_pin)
                .map_err(|_| "dropped_ml_isolation")?;
        }
        Ok(())
    }
}

impl Retrieval {
    /// Append bounded context to the tail of `prompt`, or return it unchanged. Stop
    /// ends the wait: this runs on the prompt worker, which owns the interrupt flag.
    pub(super) fn run(&self, prompt: &str, history: &[ChatMessage]) -> (String, RagTrace) {
        let result = self.stage.execute_turn_until(
            &RagRouteInput {
                prompt: &self.raw_prompt,
                category: Some(&self.category),
                touched_paths: &self.touched_paths,
                project: self.project.as_deref(),
                mode: self.mode.as_deref(),
                device_tier_override: self.device_tier_override,
                rag_auto_inject_override: self.auto_inject_override,
                has_inline_file_context: self.has_inline_file_context,
            },
            prompt,
            history,
            &thread_prompt_interrupted,
        );
        let payload = build_rag_trace_payload(&result.trace, prompt.len(), &result.prompt);
        (result.prompt, (result.trace, payload))
    }

    /// Retrieve for an accepted turn. `resolved` and `policy` change together, and
    /// only when the longer prompt still passes every check the turn was admitted under.
    pub(super) fn run_accepted(
        &self,
        resolved: &mut ResolvedPromptRequest,
        policy: &mut Option<AutoRoutePolicy>,
        limits: &AdmittedLimits,
    ) -> RagTrace {
        let (prompt, trace) = self.run(&resolved.prompt, &resolved.history);
        if thread_prompt_interrupted() {
            return left_out(trace, "prompt_interrupted", &resolved.prompt);
        }
        if prompt == resolved.prompt {
            return trace;
        }
        let mut candidate = ResolvedPromptRequest { prompt, ..resolved.clone() };
        let mut candidate_policy = policy.clone();
        match limits.check(&mut candidate, candidate_policy.as_mut(), self.raw_prompt.len()) {
            Ok(()) => {
                *resolved = candidate;
                *policy = candidate_policy;
                trace
            }
            Err(reason) => left_out(trace, reason, &resolved.prompt),
        }
    }
}

#[cfg(test)]
mod tests;
