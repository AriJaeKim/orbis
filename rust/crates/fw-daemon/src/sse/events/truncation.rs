pub(super) fn truncate_oversized_event(event: LiveEvent, max_bytes: usize) -> LiveEvent {
    let marker = format!("[truncated: payload exceeded {max_bytes} bytes]");
    let bounded = match event {
        LiveEvent::ThreadMessageDelta {
            thread_id,
            message_id,
            done,
            ..
        } => LiveEvent::ThreadMessageDelta {
            thread_id: truncate_utf8(&thread_id, TRUNCATED_FIELD_MAX_BYTES),
            message_id: truncate_utf8(&message_id, TRUNCATED_FIELD_MAX_BYTES),
            delta: marker,
            done,
        },
        LiveEvent::DelegateStateChanged { task_id, state, .. } => LiveEvent::DelegateStateChanged {
            task_id: truncate_utf8(&task_id, TRUNCATED_FIELD_MAX_BYTES),
            state: truncate_utf8(&state, TRUNCATED_SHORT_FIELD_MAX_BYTES),
            summary: Some(marker),
        },
        LiveEvent::LocalReadingUpdated { updated_at, .. } => LiveEvent::LocalReadingUpdated {
            snapshot: serde_json::json!({
                "truncated": true,
                "reason": "payload_exceeded_limit",
                "max_bytes": max_bytes,
            }),
            updated_at: updated_at.map(|ts| truncate_utf8(&ts, TRUNCATED_SHORT_FIELD_MAX_BYTES)),
        },
        LiveEvent::DaemonDraining { .. } => LiveEvent::DaemonDraining {
            reason: "shutdown".into(),
            peers: Vec::new(),
        },
        LiveEvent::Heartbeat { timestamp } => LiveEvent::Heartbeat {
            timestamp: truncate_utf8(&timestamp, TRUNCATED_SHORT_FIELD_MAX_BYTES),
        },
        LiveEvent::HarnessPromptStarted {
            request_id,
            target,
            model,
        } => LiveEvent::HarnessPromptStarted {
            request_id: truncate_utf8(&request_id, TRUNCATED_SHORT_FIELD_MAX_BYTES),
            target: truncate_utf8(&target, TRUNCATED_SHORT_FIELD_MAX_BYTES),
            model: truncate_utf8(&model, TRUNCATED_SHORT_FIELD_MAX_BYTES),
        },
        LiveEvent::HarnessPromptFinished {
            request_id,
            target,
            model,
            outcome,
            elapsed_ms,
            upstream_status,
            prompt_tokens,
            completion_tokens,
            total_tokens,
        } => LiveEvent::HarnessPromptFinished {
            request_id: truncate_utf8(&request_id, TRUNCATED_SHORT_FIELD_MAX_BYTES),
            target: truncate_utf8(&target, TRUNCATED_SHORT_FIELD_MAX_BYTES),
            model: truncate_utf8(&model, TRUNCATED_SHORT_FIELD_MAX_BYTES),
            outcome: truncate_utf8(&outcome, TRUNCATED_SHORT_FIELD_MAX_BYTES),
            elapsed_ms,
            upstream_status,
            prompt_tokens,
            completion_tokens,
            total_tokens,
        },
    };
    #[cfg(debug_assertions)]
    debug_assert!(!exceeds_payload_limit(&bounded, max_bytes));
    bounded
}
