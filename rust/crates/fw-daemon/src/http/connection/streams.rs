//! Long-lived event and trace streams, each on its own thread.
use super::*;
use crate::auth_store::StreamSession;

pub(super) struct TraceStream {
    slot: ActiveSlotGuard,
    session: Option<StreamSession>,
    prompt_id: String,
    after: Option<usize>,
    resume: Option<String>,
}

impl LoopbackServer {
    pub(super) fn subscribe_events(
        &self, head: &Head<'_>, session: impl FnOnce() -> Option<StreamSession>,
    ) -> Result<crate::sse::EventSubscription, Response> {
        let last_event_id = crate::sse::stream_cursor(head.last_event_id, head.query)
            .map_err(|code| error(400, code))?;
        let mut subscription = self.events.subscribe(last_event_id).map_err(|err| {
            error(503, match err {
                crate::sse::SubscribeError::TooManySubscribers => "too_many_subscribers",
                crate::sse::SubscribeError::BusClosed => "event_stream_closed",
            })
        })?;
        subscription.session = session();
        // The routes that list these requests need a bearer, so their
        // references are never sent by a server without one.
        subscription.open_requests =
            self.token.is_some().then(|| self.open_request_feed());
        Ok(subscription)
    }

    pub(super) fn stream_events(
        &self, stream: crate::tls::HttpStream, conn_slot: ActiveSlotGuard,
        subscription: crate::sse::EventSubscription,
    ) {
        let config = self.sse_config;
        let shutdown = Arc::clone(&self.shutdown);
        dispatch_sse(stream, move |stream| {
            std::thread::Builder::new().name("fw-sse-client".into()).spawn(move || {
                let _conn_slot = conn_slot;
                crate::sse::serve_sse_stream(stream, subscription, config, Some(&shutdown));
            })
        });
    }

    /// `Ok(None)` means the caller asked for the stored trace, not a stream.
    pub(super) fn open_trace_stream(
        &self, head: &Head<'_>, session: impl FnOnce() -> Option<StreamSession>,
    ) -> Result<Option<TraceStream>, Response> {
        let wants_sse = head
            .accept
            .as_deref()
            .is_some_and(|a| a.to_ascii_lowercase().contains("text/event-stream"));
        let parsed = parse_prompt_trace_query(head.query).map_err(|code| error(400, code))?;
        if !parsed.stream && !wants_sse {
            return Ok(None);
        }
        let slot = try_acquire_slot(&self.active_trace_sse, MAX_CONCURRENT_TRACE_SSE)
            .ok_or_else(|| error(503, "too_many_subscribers"))?;
        Ok(Some(TraceStream {
            slot,
            session: session(),
            prompt_id: parsed.id.to_owned(),
            after: parsed.after,
            resume: head.last_event_id.map(str::to_owned),
        }))
    }

    pub(super) fn stream_trace(
        &self, stream: crate::tls::HttpStream, conn_slot: ActiveSlotGuard, trace: TraceStream,
    ) {
        let TraceStream { slot, session, prompt_id, after, resume } = trace;
        let store = Arc::clone(&self.web_host.prompt_trace_store);
        let shutdown = Arc::clone(&self.shutdown);
        dispatch_sse(stream, move |stream| {
            std::thread::Builder::new().name("fw-prompt-trace-sse".into()).spawn(move || {
                let _conn_slot = conn_slot;
                let _slot = slot;
                store.serve_sse(stream, &prompt_id, after, resume, session, Some(&shutdown));
            })
        });
    }
}
