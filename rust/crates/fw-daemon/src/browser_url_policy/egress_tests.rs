use super::*;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
    mpsc,
};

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
    const { assert!(DNS_CONTROL_PLANE_RESERVED_SLOTS >= 1) };
    const { assert!(DNS_CONTROL_PLANE_RESERVED_SLOTS < MAX_CONCURRENT_DNS_LOOKUPS) };
    assert_eq!(DNS_LOOKUP_LIMITER.total_limit, MAX_CONCURRENT_DNS_LOOKUPS);
    assert_eq!(
        DNS_LOOKUP_LIMITER.control_plane_reserved,
        DNS_CONTROL_PLANE_RESERVED_SLOTS
    );
    assert_eq!(
        DNS_LOOKUP_LIMITER.proxy_limit(),
        MAX_CONCURRENT_DNS_LOOKUPS - DNS_CONTROL_PLANE_RESERVED_SLOTS
    );
}

#[test]
fn dns_resolve_waits_for_free_slot_before_deadline_and_succeeds() {
    static LIMITER: DnsLookupLimiter = DnsLookupLimiter::new(2, 0);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let release_rx = Arc::new(Mutex::new(release_rx));
    let mut holders = Vec::new();

    for idx in 0..2 {
        let started = started_tx.clone();
        let release = Arc::clone(&release_rx);
        holders.push(thread::spawn(move || {
            let host = Host::Domain(format!("holder-{idx}.example.com"));
            EgressPolicy::Public.resolve_with_limiter(
                &host,
                443,
                Instant::now() + Duration::from_secs(5),
                DnsLookupClass::ControlPlane,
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

    // Spawn a third caller that must block waiting for a slot, then succeed once one frees.
    let (waiter_entered_tx, waiter_entered_rx) = mpsc::channel();
    let (waiter_done_tx, waiter_done_rx) = mpsc::channel();
    let waiter = thread::spawn(move || {
        waiter_entered_tx.send(()).unwrap();
        let res = EgressPolicy::Public.resolve_with_limiter(
            &Host::Domain("waiter.example.com"),
            443,
            Instant::now() + Duration::from_secs(5),
            DnsLookupClass::ControlPlane,
            &LIMITER,
            |_, port| {
                Ok(vec![SocketAddr::new(
                    IpAddr::V4(Ipv4Addr::new(93, 184, 216, 35)),
                    port,
                )])
            },
        );
        waiter_done_tx.send(()).unwrap();
        res
    });

    waiter_entered_rx
        .recv_timeout(Duration::from_secs(2))
        .unwrap();
    // While both slots remain held, the waiter must stay queued rather than finishing or failing.
    assert!(
        waiter_done_rx
            .recv_timeout(Duration::from_millis(60))
            .is_err(),
        "waiter should still be waiting while all slots are occupied"
    );
    assert_eq!(LIMITER.active(), 2);

    // Freeing one slot wakes the waiter, which resolves cleanly before its deadline.
    release_tx.send(()).unwrap();
    waiter_done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("waiter must wake and complete once a slot frees");
    assert_eq!(
        waiter.join().unwrap(),
        Ok(vec![SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(93, 184, 216, 35)),
            443
        )])
    );

    release_tx.send(()).unwrap();
    for holder in holders {
        assert!(holder.join().unwrap().is_ok());
    }
    wait_for_active(&LIMITER, 0);
}

#[test]
fn dns_resolve_bounds_concurrency_and_times_out_when_deadline_expires_while_saturated() {
    static LIMITER: DnsLookupLimiter = DnsLookupLimiter::new(2, 0);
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
                DnsLookupClass::ControlPlane,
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

    // Saturated domain lookup waits up to its deadline, then returns Timeout without spawning.
    let wait_budget = Duration::from_millis(80);
    let overflow_started = Instant::now();
    let overflow_ran = Arc::new(AtomicUsize::new(0));
    let overflow_flag = Arc::clone(&overflow_ran);
    let overflow = EgressPolicy::Public.resolve_with_limiter(
        &Host::Domain("overflow.example.com"),
        443,
        Instant::now() + wait_budget,
        DnsLookupClass::ControlPlane,
        &LIMITER,
        move |_, _| {
            overflow_flag.fetch_add(1, Ordering::SeqCst);
            Ok(vec![])
        },
    );
    let overflow_elapsed = overflow_started.elapsed();
    assert_eq!(overflow, Err(UrlResolveError::Timeout));
    assert!(
        overflow_elapsed >= wait_budget.saturating_sub(Duration::from_millis(25))
            && overflow_elapsed < Duration::from_millis(500),
        "saturated DNS lookup waited {overflow_elapsed:?} (expected ~{wait_budget:?})"
    );
    assert_eq!(overflow_ran.load(Ordering::SeqCst), 0);
    assert_eq!(LIMITER.active(), 2);

    // IP literals bypass DNS lookup slots even while the limiter is saturated.
    let literal = EgressPolicy::Public.resolve_with_limiter(
        &Host::<&str>::Ipv4(Ipv4Addr::new(93, 184, 216, 34)),
        443,
        Instant::now() + Duration::from_secs(5),
        DnsLookupClass::ControlPlane,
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
        DnsLookupClass::ControlPlane,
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
fn saturating_page_proxy_class_leaves_reserved_control_plane_slots_available() {
    static LIMITER: DnsLookupLimiter = DnsLookupLimiter::new(4, 2);
    let (proxy_started_tx, proxy_started_rx) = mpsc::channel();
    let (proxy_release_tx, proxy_release_rx) = mpsc::channel::<()>();
    let proxy_release_rx = Arc::new(Mutex::new(proxy_release_rx));
    let mut proxy_holders = Vec::new();

    // Fill all non-reserved PageProxy slots (4 total - 2 reserved = 2 proxy slots).
    for idx in 0..2 {
        let started = proxy_started_tx.clone();
        let release = Arc::clone(&proxy_release_rx);
        proxy_holders.push(thread::spawn(move || {
            let host = Host::Domain(format!("subresource-{idx}.example.com"));
            EgressPolicy::Public.resolve_with_limiter(
                &host,
                443,
                Instant::now() + Duration::from_secs(5),
                DnsLookupClass::PageProxy,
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
    drop(proxy_started_tx);
    proxy_started_rx
        .recv_timeout(Duration::from_secs(2))
        .unwrap();
    proxy_started_rx
        .recv_timeout(Duration::from_secs(2))
        .unwrap();
    assert_eq!(LIMITER.active(), 2);
    assert_eq!(LIMITER.proxy_active(), 2);

    // A 3rd PageProxy lookup must NOT dip into the 2 reserved control-plane slots.
    let extra_proxy = EgressPolicy::Public.resolve_with_limiter(
        &Host::Domain("subresource-overflow.example.com"),
        443,
        Instant::now() + Duration::from_millis(60),
        DnsLookupClass::PageProxy,
        &LIMITER,
        |_, _| panic!("PageProxy must not consume reserved control-plane DNS slots"),
    );
    assert_eq!(extra_proxy, Err(UrlResolveError::Timeout));
    assert_eq!(LIMITER.active(), 2);
    assert_eq!(LIMITER.proxy_active(), 2);

    // Meanwhile, 2 concurrent ControlPlane lookups succeed immediately without waiting.
    let (cp_started_tx, cp_started_rx) = mpsc::channel();
    let (cp_release_tx, cp_release_rx) = mpsc::channel::<()>();
    let cp_release_rx = Arc::new(Mutex::new(cp_release_rx));
    let mut cp_holders = Vec::new();
    for idx in 0..2 {
        let started = cp_started_tx.clone();
        let release = Arc::clone(&cp_release_rx);
        cp_holders.push(thread::spawn(move || {
            let host = Host::Domain(format!("control-plane-{idx}.example.com"));
            EgressPolicy::Endpoint.resolve_with_limiter(
                &host,
                443,
                Instant::now() + Duration::from_secs(2),
                DnsLookupClass::ControlPlane,
                &LIMITER,
                move |_, port| {
                    started.send(()).unwrap();
                    let _ = release.lock().unwrap().recv();
                    Ok(vec![SocketAddr::new(
                        IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10)),
                        port,
                    )])
                },
            )
        }));
    }
    drop(cp_started_tx);
    cp_started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    cp_started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_eq!(LIMITER.active(), 4);
    assert_eq!(LIMITER.proxy_active(), 2);

    cp_release_tx.send(()).unwrap();
    cp_release_tx.send(()).unwrap();
    for cp in cp_holders {
        assert!(cp.join().unwrap().is_ok());
    }
    proxy_release_tx.send(()).unwrap();
    proxy_release_tx.send(()).unwrap();
    for ph in proxy_holders {
        assert!(ph.join().unwrap().is_ok());
    }
    wait_for_active(&LIMITER, 0);
    assert_eq!(LIMITER.proxy_active(), 0);
}

#[test]
fn timed_out_dns_lookup_retains_slot_until_resolver_exits() {
    static LIMITER: DnsLookupLimiter = DnsLookupLimiter::new(1, 0);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();

    let first = EgressPolicy::Public.resolve_with_limiter(
        &Host::Domain("hung.example.com"),
        443,
        Instant::now() + Duration::from_millis(80),
        DnsLookupClass::ControlPlane,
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
        Instant::now() + Duration::from_millis(60),
        DnsLookupClass::ControlPlane,
        &LIMITER,
        |_, _| panic!("retry must not spawn past DNS slot cap"),
    );
    assert_eq!(retry, Err(UrlResolveError::Timeout));
    assert!(retry_started.elapsed() < Duration::from_millis(500));
    assert_eq!(LIMITER.active(), 1);

    // Once the hung resolver returns, the slot is released for future lookups.
    release_tx.send(()).unwrap();
    wait_for_active(&LIMITER, 0);
    let ok = EgressPolicy::Public.resolve_with_limiter(
        &Host::Domain("after.example.com"),
        443,
        Instant::now() + Duration::from_secs(2),
        DnsLookupClass::ControlPlane,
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
    static LIMITER: DnsLookupLimiter = DnsLookupLimiter::new(1, 0);
    let result = EgressPolicy::Public.resolve_with_limiter(
        &Host::Domain("panic.example.com"),
        443,
        Instant::now() + Duration::from_secs(2),
        DnsLookupClass::ControlPlane,
        &LIMITER,
        |_, _| panic!("simulated resolver panic"),
    );
    assert_eq!(result, Err(UrlResolveError::DnsFailed));
    wait_for_active(&LIMITER, 0);
}
