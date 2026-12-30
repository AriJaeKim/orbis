use std::sync::mpsc;

fn hold_refresh(cache: &Arc<Cache>) -> (mpsc::Sender<()>, std::thread::JoinHandle<Vec<Host>>) {
    let first = cache.clone();
    let (started, ready) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let wait = Mutex::new(wait);
    let blocked = std::thread::spawn(move || {
        first.read(vec![peer("busy")], move |_, _| {
            started.send(()).unwrap();
            wait.lock().unwrap().recv_timeout(UI_WAIT * 3).unwrap();
            Some((200, reply()))
        })
    });
    ready.recv_timeout(UI_WAIT).unwrap();
    (release, blocked)
}

#[test]
fn busy_peer_does_not_block_a_later_refresh_with_free_slots() {
    let cache = Arc::new(Cache::default());
    let (release, blocked) = hold_refresh(&cache);
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let hosts = cache.read(vec![peer("busy"), peer("healthy")], move |p, _| {
        count.fetch_add(1, Ordering::SeqCst);
        assert_eq!(p.name, "healthy");
        Some((200, reply()))
    });
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(hosts[0].status, "pending");
    assert_eq!(hosts[1].status, "online");
    release.send(()).unwrap();
    blocked.join().unwrap();
}

#[test]
fn late_refresh_cannot_overwrite_a_relinked_peer() {
    let cache = Arc::new(Cache::default());
    let (release, blocked) = hold_refresh(&cache);
    let mut new = peer("busy");
    new.session = Some(Arc::new(BearerToken::new(&"c".repeat(48)).unwrap()));
    let hosts = cache.read(vec![new.clone()], |_, _| Some((403, vec![])));
    assert_eq!(hosts[0].status, "unauthorized");
    release.send(()).unwrap();
    blocked.join().unwrap();
    let cached = cache.read(vec![new], |_, _| Some((200, reply())));
    assert_eq!(cached[0].status, "unauthorized");
}
