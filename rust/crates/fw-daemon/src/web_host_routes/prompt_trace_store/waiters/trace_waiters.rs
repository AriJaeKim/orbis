use super::*;
use std::{
    io::Read,
    net::{TcpListener, TcpStream},
    thread,
};

fn until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(Instant::now() < deadline, "trace readers did not settle");
        thread::sleep(Duration::from_millis(1));
    }
}

fn streams(n: usize, check: impl FnOnce(&PromptTraceStore, &mut [TcpStream])) {
    let store = PromptTraceStore::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let shutdown = AtomicBool::new(false);
    thread::scope(|scope| {
        struct Stop<'a>(&'a AtomicBool);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let _stop = Stop(&shutdown);
        let mut clients = Vec::new();
        let (store, shutdown) = (&store, &shutdown);
        for i in 0..n {
            let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            clients.push(client);
            let socket = listener.accept().unwrap().0;
            let id = format!("turn{}", i / 3);
            scope.spawn(move || {
                store.serve_sse(socket.into(), &id, None, None, None, Some(shutdown))
            });
        }
        until(|| {
            store
                .inner
                .lock()
                .unwrap()
                .waiters
                .values()
                .map(|r| r.waiting)
                .sum::<usize>()
                == n
        });
        check(store, &mut clients);
    });
    assert!(store.inner.lock().unwrap().waiters.is_empty());
}

fn event(kind: &str) -> PromptTraceEvent {
    PromptTraceEvent::new(kind, "Run", "", "ok", 0)
}

#[test]
fn update_wakes_only_three_of_thirty_streams_and_disconnect_releases_every_watch() {
    streams(30, |store, clients| {
        store.push_event("turn4", event("status"));
        until(|| store.inner.lock().unwrap().waiters["turn4"].wakes >= 3);
        {
            let inner = store.inner.lock().unwrap();
            assert_eq!(inner.waiters.len(), 10);
            for (id, readers) in &inner.waiters {
                assert_eq!(readers.count, 3);
                assert_eq!(readers.wakes, if id == "turn4" { 3 } else { 0 }, "{id}");
            }
        }
        for client in clients {
            client.shutdown(std::net::Shutdown::Both).unwrap();
        }
        for i in 0..10 {
            store.push_event(&format!("turn{i}"), event("done"));
        }
        until(|| store.inner.lock().unwrap().waiters.is_empty());
    });
}

#[test]
fn recreation_at_the_same_cursor_reports_a_gap_and_replays_the_replacement() {
    streams(1, |store, clients| {
        store.push_event("turn0", event("status"));
        until(|| {
            let inner = store.inner.lock().unwrap();
            let r = &inner.waiters["turn0"];
            r.wakes == 1 && r.waiting == 1
        });
        for i in 1..MAX_PROMPT_TRACE_PROMPTS {
            store.push_event(&format!("turn{i}"), event("status"));
        }
        {
            // Keep the waiter out until eviction and replacement at cursor 1 are complete.
            let mut inner = store.inner.lock().unwrap();
            let first = inner.entries["turn0"].generation;
            inner.entry("next");
            assert!(!inner.entries.contains_key("turn0"));
            let replacement = inner.entry("turn0");
            assert!(replacement.generation > first);
            replacement.events.push_back(event("status"));
            inner.notify("turn0");
        }
        until(|| {
            let inner = store.inner.lock().unwrap();
            let r = &inner.waiters["turn0"];
            r.wakes >= 2 && r.waiting == 1
        });
        store.push_event("turn0", event("done"));
        let mut reply = String::new();
        clients[0].read_to_string(&mut reply).unwrap();
        let (before, after) = reply.split_once("event: resnapshot_required").unwrap();
        assert_eq!(before.matches("event: trace").count(), 1);
        assert!(after.contains("prompt_replaced"), "{reply}");
        assert_eq!(after.matches("event: trace").count(), 2);
        assert!(after.contains("event: done"));
    });
}

#[test]
fn eviction_wakes_reader_with_gap_and_preserves_watch_until_terminal() {
    streams(1, |store, clients| {
        store.push_event("turn0", event("status"));
        until(|| {
            let inner = store.inner.lock().unwrap();
            let r = &inner.waiters["turn0"];
            r.wakes == 1 && r.waiting == 1
        });
        for i in 1..MAX_PROMPT_TRACE_PROMPTS {
            store.push_event(&format!("turn{i}"), event("status"));
        }
        store.defer_terminal("next", true);
        assert!(!store.snapshot("turn0", None).found);
        until(|| {
            let inner = store.inner.lock().unwrap();
            let r = &inner.waiters["turn0"];
            r.wakes >= 2 && r.waiting == 1
        });
        store.push_event("turn0", event("done"));
        let mut reply = String::new();
        clients[0].read_to_string(&mut reply).unwrap();
        assert!(
            reply.contains("event: resnapshot_required") && reply.contains("cursor_ahead"),
            "{reply}"
        );
        assert!(reply.contains("event: done"));
    });
}
