//! Push-based `tauri::ipc::Channel` streaming over a persistent loopback SSE connection.
//!
//! Keeps one socket open on a background blocking worker and pushes bounded batches, EOF, or
//! sanitized errors to the webview without requiring a JS `daemon_poll_events` loop.
//! `daemon_poll_events` / `daemon_close_events` remain intact for existing callers until the
//! frontend switches over.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::Serialize;

use super::{
    open_events, valid_last_event_id, with_local_api, DaemonClientError, DaemonErrorCode, LocalApi,
    SsePollResult, MAX_ID_LEN,
};

/// One message pushed over a `tauri::ipc::Channel` from `daemon_stream_events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventStreamMessage {
    Batch(SsePollResult),
    Eof { last_event_id: Option<String> },
    Error { error: DaemonClientError },
}

type ChannelSlot = Option<(String, Arc<AtomicBool>)>;

/// Tracks the single active channel-backed event stream so a replacement or explicit close
/// signals the running worker to exit without leaving stale sockets behind.
#[derive(Default, Clone)]
pub struct EventChannelRegistry(Arc<Mutex<ChannelSlot>>);

impl EventChannelRegistry {
    /// Register `id` as the active stream, cancelling any prior stream.
    pub fn register(&self, id: String) -> Result<Arc<AtomicBool>, DaemonClientError> {
        validate_stream_id(&id)?;
        let stop = Arc::new(AtomicBool::new(false));
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, prev)) = slot.replace((id, Arc::clone(&stop))) {
            prev.store(true, Ordering::Release);
        }
        Ok(stop)
    }

    /// Signal the active stream matching `id` to stop and clear its slot.
    pub fn close(&self, id: &str) {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_some_and(|(owner, _)| owner == id) {
            if let Some((_, stop)) = slot.take() {
                stop.store(true, Ordering::Release);
            }
        }
    }

    /// Clear the slot only if it still belongs to `stop` (prevents a retiring pump from clearing a replacement).
    pub fn finish(&self, stop: &Arc<AtomicBool>) {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_ref().is_some_and(|(_, current)| Arc::ptr_eq(current, stop)) {
            *slot = None;
        }
    }
}

fn validate_stream_id(id: &str) -> Result<(), DaemonClientError> {
    if id.is_empty() || id.len() > MAX_ID_LEN {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    Ok(())
}

fn validate_cursor(last_event_id: Option<&str>) -> Result<(), DaemonClientError> {
    if last_event_id.is_some_and(|cursor| !valid_last_event_id(cursor)) {
        return Err(DaemonClientError::new(DaemonErrorCode::InvalidInput));
    }
    Ok(())
}

/// Read SSE batches from one persistent loopback socket and forward them to `send` until EOF,
/// error, cancellation via `stop`, or sink disconnect (`send` returning `false`).
pub(crate) fn pump_events_to_sink(
    api: &LocalApi,
    last_event_id: Option<&str>,
    max_events: Option<usize>,
    timeout_ms: Option<u64>,
    stop: &AtomicBool,
    mut send: impl FnMut(EventStreamMessage) -> bool,
) {
    if stop.load(Ordering::Acquire) {
        return;
    }
    let mut conn = match open_events(api, last_event_id) {
        Ok(conn) => conn,
        Err(error) => {
            if !stop.load(Ordering::Acquire) {
                let _ = send(EventStreamMessage::Error { error });
            }
            return;
        }
    };
    let mut cursor = last_event_id.map(str::to_owned);
    while !stop.load(Ordering::Acquire) {
        match conn.read_batch(cursor.as_deref(), max_events, timeout_ms) {
            Ok(batch) => {
                if let Some(id) = batch.last_event_id.clone() {
                    cursor = Some(id);
                }
                let eof = batch.eof;
                if stop.load(Ordering::Acquire) {
                    return;
                }
                if !batch.frames.is_empty() && !send(EventStreamMessage::Batch(batch)) {
                    return;
                }
                if eof {
                    if !stop.load(Ordering::Acquire) {
                        let _ = send(EventStreamMessage::Eof { last_event_id: cursor });
                    }
                    return;
                }
            }
            Err(error) => {
                if !stop.load(Ordering::Acquire) {
                    let _ = send(EventStreamMessage::Error { error });
                }
                return;
            }
        }
    }
}

/// Start pushing live daemon SSE events into a `tauri::ipc::Channel`.
/// Returns once the background pump is registered; events, EOF, and errors flow on `on_event`.
#[tauri::command]
pub async fn daemon_stream_events(
    channels: tauri::State<'_, EventChannelRegistry>,
    stream_id: String,
    on_event: tauri::ipc::Channel<EventStreamMessage>,
    last_event_id: Option<String>,
    max_events: Option<usize>,
    timeout_ms: Option<u64>,
) -> Result<(), DaemonClientError> {
    validate_stream_id(&stream_id)?;
    validate_cursor(last_event_id.as_deref())?;
    let registry = channels.inner().clone();
    let stop = registry.register(stream_id)?;
    tauri::async_runtime::spawn_blocking(move || {
        let send = |msg| on_event.send(msg).is_ok();
        let result = with_local_api(|api| {
            pump_events_to_sink(api, last_event_id.as_deref(), max_events, timeout_ms, &stop, send);
            Ok(())
        });
        if let Err(error) = result {
            if !stop.load(Ordering::Acquire) {
                let _ = on_event.send(EventStreamMessage::Error { error });
            }
        }
        registry.finish(&stop);
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon_client::{test_support, validate_local_api};
    use serde_json::json;
    use std::io::{Read, Write};
    use std::net::{Ipv4Addr, TcpListener};
    use std::thread;
    use std::time::Duration;

    const TOKEN: &str = "SECRETtokenVALUE0123456789abcdefghijklmnop";

    fn api(port: u16) -> LocalApi {
        validate_local_api(&json!({"port": 1, "token": TOKEN, "instance": "i", "http_port": port}))
            .unwrap()
            .unwrap()
    }

    fn read_head(stream: &mut std::net::TcpStream) -> String {
        let mut buf = [0u8; 4096];
        let mut got = Vec::new();
        loop {
            let n = stream.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            got.extend_from_slice(&buf[..n]);
            if got.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        String::from_utf8_lossy(&got).to_string()
    }

    #[test]
    fn streams_batches_and_eof_over_one_socket() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let endpoint = api(listener.local_addr().unwrap().port());
        let worker = thread::spawn(move || {
            let (mut peer, _) = listener.accept().unwrap();
            drop(listener);
            let head = read_head(&mut peer);
            assert!(head.starts_with("GET /v1/events/stream HTTP/1.1"));
            assert!(head.contains("Last-Event-ID: e-0\r\n"));
            peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\nid: e-1\ndata: \xc3").unwrap();
            thread::sleep(Duration::from_millis(20));
            peer.write_all(b"\xa9\n\nid: e-2\ndata: done\n\n").unwrap();
        });

        let stop = AtomicBool::new(false);
        let mut got = Vec::new();
        pump_events_to_sink(&endpoint, Some("e-0"), Some(1), Some(200), &stop, |msg| {
            got.push(msg);
            true
        });
        worker.join().unwrap();

        assert!(got.len() >= 2, "expected batch(es) plus eof: {got:?}");
        let mut saw_e1 = false;
        let mut saw_e2 = false;
        for msg in &got[..got.len() - 1] {
            match msg {
                EventStreamMessage::Batch(batch) => {
                    for frame in &batch.frames {
                        if frame.id.as_deref() == Some("e-1") {
                            assert_eq!(frame.data, "\u{e9}");
                            saw_e1 = true;
                        } else if frame.id.as_deref() == Some("e-2") {
                            assert_eq!(frame.data, "done");
                            saw_e2 = true;
                        }
                    }
                }
                other => panic!("unexpected message before EOF: {other:?}"),
            }
        }
        assert!(saw_e1 && saw_e2);
        assert_eq!(
            got.last(),
            Some(&EventStreamMessage::Eof { last_event_id: Some("e-2".into()) })
        );
    }

    #[test]
    fn stop_flag_and_sink_disconnect_terminate_cleanly() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let endpoint = api(listener.local_addr().unwrap().port());
        let worker = thread::spawn(move || {
            let (mut peer, _) = listener.accept().unwrap();
            let _ = read_head(&mut peer);
            peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\nid: e-1\ndata: one\n\n").unwrap();
            let _ = peer.read(&mut [0u8; 1]);
        });

        let stop = Arc::new(AtomicBool::new(false));
        let stop_ref = Arc::clone(&stop);
        let mut got = Vec::new();
        pump_events_to_sink(&endpoint, None, Some(1), Some(200), &stop, |msg| {
            got.push(msg);
            stop_ref.store(true, Ordering::Release);
            true
        });
        worker.join().unwrap();
        assert_eq!(got.len(), 1);
        assert!(matches!(got[0], EventStreamMessage::Batch(_)));

        let listener2 = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let endpoint2 = api(listener2.local_addr().unwrap().port());
        let worker2 = thread::spawn(move || {
            let (mut peer, _) = listener2.accept().unwrap();
            let _ = read_head(&mut peer);
            peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\nid: e-1\ndata: one\n\n").unwrap();
            let _ = peer.read(&mut [0u8; 1]);
        });
        let stop2 = AtomicBool::new(false);
        let mut count = 0usize;
        pump_events_to_sink(&endpoint2, None, Some(1), Some(200), &stop2, |_| {
            count += 1;
            false
        });
        worker2.join().unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn open_failure_emits_error_and_inputs_are_validated() {
        let endpoint = api(test_support::unused_port());
        let stop = AtomicBool::new(false);
        let mut got = Vec::new();
        pump_events_to_sink(&endpoint, None, None, Some(50), &stop, |msg| {
            got.push(msg);
            true
        });
        assert_eq!(got.len(), 1);
        assert!(matches!(got[0], EventStreamMessage::Error { .. }));

        assert_eq!(validate_stream_id("").unwrap_err().code, DaemonErrorCode::InvalidInput);
        assert_eq!(validate_stream_id(&"x".repeat(MAX_ID_LEN + 1)).unwrap_err().code, DaemonErrorCode::InvalidInput);
        assert_eq!(validate_cursor(Some("bad\r\nid")).unwrap_err().code, DaemonErrorCode::InvalidInput);
        assert!(validate_cursor(Some("e-1")).is_ok());
    }

    #[test]
    fn registry_replaces_previous_stream_and_ignores_stale_finish() {
        let reg = EventChannelRegistry::default();
        let first = reg.register("s1".into()).unwrap();
        assert!(!first.load(Ordering::Acquire));

        let second = reg.register("s2".into()).unwrap();
        assert!(first.load(Ordering::Acquire));
        assert!(!second.load(Ordering::Acquire));

        // Finishing the old pump or closing the wrong id must leave s2 active.
        reg.finish(&first);
        reg.close("s1");
        assert!(!second.load(Ordering::Acquire));

        reg.close("s2");
        assert!(second.load(Ordering::Acquire));
    }

    #[test]
    fn message_serializes_with_type_tag() {
        let eof = serde_json::to_value(EventStreamMessage::Eof { last_event_id: Some("e-9".into()) }).unwrap();
        assert_eq!(eof, json!({"type": "eof", "last_event_id": "e-9"}));
        let err = serde_json::to_value(EventStreamMessage::Error {
            error: DaemonClientError::new(DaemonErrorCode::Absent),
        })
        .unwrap();
        assert_eq!(err["type"], "error");
        assert_eq!(err["error"]["code"], "absent");
    }
}
