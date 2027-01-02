use super::*;
use std::sync::{Arc, Mutex, mpsc};

fn wait_for_active(limiter: &DnsLookupLimiter, expected: usize) {
    let until = Instant::now() + Duration::from_secs(2);
    while limiter.active() != expected {
        assert!(
            Instant::now() < until,
            "timed out waiting for active DNS slots to reach {expected} (got {})",
            limiter.active()
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn dns_lookup_limiter_constant_matches_static_budget() {
    const { assert!(MAX_CONCURRENT_DNS_LOOKUPS >= 1) };
    assert_eq!(DNS_LOOKUP_LIMITER.limit, MAX_CONCURRENT_DNS_LOOKUPS);
}

#[test]
fn dns_resolve_bounds_concurrency_and_fails_closed_when_saturated() {
    static LIMITER: DnsLookupLimiter = DnsLookupLimiter::new(2);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let mut handles = Vec::new();

    for idx in 0..2 {
        let started = started_tx.clone();
        let release = Arc::clone(&release_rx);
        handles.push(thread::spawn(move || {
            let host = Host::Domain(format!("slow-{idx}.example.com"));
            let deadline = Instant::now() + Duration::from_secs(5);
            EgressPolicy::Public.resolve_with_limiter(
                &host,
                443,
                deadline,
                &LIMITER,
                move |_, port| {
                    started.send(()).unwrap();
                    let _ = release.lock().unwrap().recv();
                    Ok(vec![SocketAddr::new(
                        IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
                        port,
                    )])
                },
            )
        }));
    }
    drop(started_tx);
    started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(LIMITER.active(), 2);

    // Saturated domain lookup must fail closed promptly without spawning another thread.
    let overflow_started = Instant::now();
    let overflow_ran = Arc::new(AtomicUsize::new(0));
    let overflow_flag = Arc::clone(&overflow_ran);
    let overflow = EgressPolicy::Public.resolve_with_limiter(
        &Host::Domain("overflow.example.com"),
        443,
        Instant::now() + Duration::from_secs(5),
        &LIMITER,
        move |_, _| {
            overflow_flag.fetch_add(1, Ordering::SeqCst);
            Ok(vec![])
        },
    );
    assert_eq!(overflow, Err(UrlResolveError::Timeout));
    assert!(
        overflow_started.elapsed() < Duration::from_millis(250),
        "saturated DNS lookup took {:?}",
        overflow_started.elapsed()
    );
    assert_eq!(overflow_ran.load(Ordering::SeqCst), 0);
    assert_eq!(LIMITER.active(), 2);

    // IP literals bypass DNS lookup slots even while the limiter is saturated.
    let literal = EgressPolicy::Public.resolve_with_limiter(
        &Host::<&str>::Ipv4(Ipv4Addr::new(93, 184, 216, 34)),
        443,
        Instant::now() + Duration::from_secs(5),
        &LIMITER,
        |_, _| panic!("IP literal must not invoke DNS resolver"),
    );
    assert_eq!(
        literal,
        Ok(vec![SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
            443
        )])
    );

    // Releasing both blocked lookups frees the permits and allows subsequent lookups.
    release_tx.send(()).unwrap();
    release_tx.send(()).unwrap();
    for handle in handles {
        assert_eq!(
            handle.join().unwrap(),
            Ok(vec![SocketAddr::new(
                IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
                443
            )])
        );
    }
    wait_for_active(&LIMITER, 0);

    let after = EgressPolicy::Public.resolve_with_limiter(
        &Host::Domain("recovered.example.com"),
        443,
        Instant::now() + Duration::from_secs(2),
        &LIMITER,
        |_, port| {
            Ok(vec![SocketAddr::new(
                IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
                port,
            )])
        },
    );
    assert!(after.is_ok());
    assert_eq!(LIMITER.active(), 0);
}

#[test]
fn timed_out_dns_lookup_retains_slot_until_resolver_exits() {
    static LIMITER: DnsLookupLimiter = DnsLookupLimiter::new(1);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();

    let first = EgressPolicy::Public.resolve_with_limiter(
        &Host::Domain("hung.example.com"),
        443,
        Instant::now() + Duration::from_millis(80),
        &LIMITER,
        move |_, port| {
            started_tx.send(()).unwrap();
            let _ = release_rx.recv();
            Ok(vec![SocketAddr::new(
                IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
                port,
            )])
        },
    );
    started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(first, Err(UrlResolveError::Timeout));
    assert_eq!(LIMITER.active(), 1);

    // Caller timeout must NOT free the slot while the OS resolver thread is still blocked.
    let retry_started = Instant::now();
    let retry = EgressPolicy::Public.resolve_with_limiter(
        &Host::Domain("retry.example.com"),
        443,
        Instant::now() + Duration::from_secs(5),
        &LIMITER,
        |_, _| panic!("retry must not spawn past DNS slot cap"),
    );
    assert_eq!(retry, Err(UrlResolveError::Timeout));
    assert!(retry_started.elapsed() < Duration::from_millis(250));
    assert_eq!(LIMITER.active(), 1);

    // Once the hung resolver returns, the slot is released for future lookups.
    release_tx.send(()).unwrap();
    wait_for_active(&LIMITER, 0);
    let ok = EgressPolicy::Public.resolve_with_limiter(
        &Host::Domain("after.example.com"),
        443,
        Instant::now() + Duration::from_secs(2),
        &LIMITER,
        |_, port| {
            Ok(vec![SocketAddr::new(
                IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
                port,
            )])
        },
    );
    assert!(ok.is_ok());
    assert_eq!(LIMITER.active(), 0);
}

#[test]
fn panicking_dns_lookup_releases_slot_and_fails_closed() {
    static LIMITER: DnsLookupLimiter = DnsLookupLimiter::new(1);
    let result = EgressPolicy::Public.resolve_with_limiter(
        &Host::Domain("panic.example.com"),
        443,
        Instant::now() + Duration::from_secs(2),
        &LIMITER,
        |_, _| panic!("simulated resolver panic"),
    );
    assert_eq!(result, Err(UrlResolveError::DnsFailed));
    wait_for_active(&LIMITER, 0);
}
