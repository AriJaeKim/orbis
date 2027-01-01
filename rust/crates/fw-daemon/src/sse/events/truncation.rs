pub(super) fn truncate_oversized_event(event: LiveEvent, max_bytes: usize) -> LiveEvent {
    let marker = format!("[truncated: payload exceeded {max_bytes} bytes]");
    match event {
        LiveEvent::BlackboardPosted { topic, id } => LiveEvent::BlackboardPosted {
            topic: truncate_utf8(&topic, TRUNCATED_FIELD_MAX_BYTES),
            id,
        },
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
        LiveEvent::UiThemeChanged { .. } => event,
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
        LiveEvent::ModelCatalogDrift {
            provider,
            model_id,
            kind,
            missing_efforts,
            new_options,
            detected_at,
        } => LiveEvent::ModelCatalogDrift {
            provider: truncate_utf8(&provider, TRUNCATED_SHORT_FIELD_MAX_BYTES),
            model_id: truncate_utf8(&model_id, TRUNCATED_FIELD_MAX_BYTES),
            kind: truncate_utf8(&kind, TRUNCATED_SHORT_FIELD_MAX_BYTES),
            missing_efforts: missing_efforts.into_iter().take(8).map(|s| truncate_utf8(&s, 32)).collect(),
            new_options: new_options.into_iter().take(8).map(|s| truncate_utf8(&s, 32)).collect(),
            detected_at: truncate_utf8(&detected_at, TRUNCATED_SHORT_FIELD_MAX_BYTES),
        },
    }
}
