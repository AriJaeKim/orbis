use super::*;

fn vec4(cpu: f64, ram: f64, heavy: f64, disk: f64) -> ResourceVec {
    ResourceVec::new(cpu, ram, heavy, disk).expect("valid 4-resource vector")
}

fn host(id: &str, used: ResourceVec, cap: ResourceVec, cpu_guard: f64) -> DrfhHost {
    DrfhHost {
        host_id: id.into(),
        used,
        capacity: cap,
        weight: 1.0,
        ef1_limits: Ef1HostLimits {
            max_ram_pct: EF1_MAX_RAM_PCT,
            max_cpu_pct: cpu_guard,
        },
    }
}

#[test]
fn wdrfh_equalizes_weighted_dominant_shares_across_heterogeneous_hosts() {
    let hosts = [
        host("workstation-a", vec4(10.0, 10.0, 0.0, 10.0), vec4(100.0, 100.0, 4.0, 200.0), 95.0),
        host("workstation-b", vec4(10.0, 10.0, 0.0, 10.0), vec4(100.0, 100.0, 2.0, 100.0), 90.0),
    ];
    let cap = cluster_capacity(&hosts).unwrap();
    assert_eq!(cap, vec4(200.0, 200.0, 6.0, 300.0));
    assert_eq!(dominant_share(&vec4(90.0, 20.0, 1.0, 10.0), &cap), Some((ResourceAxis::Cpu, 0.45)));
    assert_eq!(dominant_share(&vec4(10.0, 120.0, 1.0, 10.0), &cap), Some((ResourceAxis::Ram, 0.60)));
    assert_eq!(dominant_share(&vec4(10.0, 10.0, 3.0, 10.0), &cap), Some((ResourceAxis::HeavySlots, 0.50)));
    assert_eq!(dominant_share(&vec4(10.0, 10.0, 0.0, 240.0), &cap), Some((ResourceAxis::DiskHeadroom, 0.80)));

    let mut principals = [
        DrfhPrincipal {
            principal_id: "alpha".into(),
            weight: 3.0,
            allocated: ResourceVec::default(),
            demand: vec4(20.0, 10.0, 1.0, 15.0),
        },
        DrfhPrincipal {
            principal_id: "beta".into(),
            weight: 1.0,
            allocated: ResourceVec::default(),
            demand: vec4(10.0, 20.0, 1.0, 15.0),
        },
    ];
    let mut counts = [0usize, 0usize];
    for _ in 0..4 {
        let pick = select_wdrfh_step(&hosts, &principals).unwrap();
        let idx = usize::from(pick.principal_id == "beta");
        counts[idx] += 1;
        principals[idx].allocated = principals[idx].allocated.checked_add(&principals[idx].demand).unwrap();
    }
    assert_eq!(counts, [3, 1]);
    let s_alpha = weighted_dominant_share(&principals[0].allocated, &cap, 3.0).unwrap();
    let s_beta = weighted_dominant_share(&principals[1].allocated, &cap, 1.0).unwrap();
    assert!((s_alpha - s_beta).abs() < 1e-9);
}

#[test]
fn wdrfh_stays_work_conserving_and_enforces_multi_principal_ef1_review_fairness() {
    let saturated = [host("workstation-b", vec4(30.0, 40.0, 2.0, 10.0), vec4(100.0, 100.0, 2.0, 100.0), 90.0)];
    let mut principals = [
        DrfhPrincipal {
            principal_id: "builder".into(),
            weight: 2.0,
            allocated: ResourceVec::default(),
            demand: vec4(10.0, 10.0, 1.0, 5.0),
        },
        DrfhPrincipal {
            principal_id: "reviewer-a".into(),
            weight: 1.0,
            allocated: vec4(25.0, 25.0, 0.0, 10.0),
            demand: vec4(5.0, 5.0, 0.0, 2.0),
        },
        DrfhPrincipal {
            principal_id: "reviewer-b".into(),
            weight: 1.0,
            allocated: ResourceVec::default(),
            demand: vec4(5.0, 5.0, 0.0, 2.0),
        },
    ];
    // Heavy slots are full (2/2): builder is skipped, and EF1 prevents reviewer-a (0.25 share)
    // from starving reviewer-b (0.0 share).
    let step = select_wdrfh_step(&saturated, &principals).unwrap();
    assert_eq!(step.principal_id, "reviewer-b");
    assert!(step.host.ef1_review_admitted);

    // If reviewer-b has no pending demand, reviewer-a can still proceed within host guards.
    principals[2].demand = ResourceVec::default();
    let step2 = select_wdrfh_step(&saturated, &principals).unwrap();
    assert_eq!(step2.principal_id, "reviewer-a");
}

#[test]
fn chebyshev_avoids_cpu_ram_and_disk_bottlenecks_hidden_by_arithmetic_mean() {
    let cap = vec4(90.0, 85.0, 2.0, 150.0);
    let req = vec4(5.0, 5.0, 1.0, 10.0);
    let ram_hot = host("a-ram-hot", vec4(5.0, 78.0, 0.0, 5.0), cap, 90.0);
    let disk_hot = host("b-disk-hot", vec4(5.0, 5.0, 0.0, 138.0), cap, 90.0);
    let balanced = host("c-balanced", vec4(38.0, 38.0, 0.0, 38.0), cap, 90.0);
    let ranked = rank_hosts(&[ram_hot, disk_hot, balanced], &req, None, None);
    assert_eq!(ranked.len(), 3);
    assert_eq!(ranked[0].host_id, "c-balanced");
    assert!(ranked[0].chebyshev_score < ranked[1].chebyshev_score);
}

#[test]
fn cosine_best_fit_breaks_chebyshev_ties_and_prefers_host_weight() {
    let cap = vec4(100.0, 100.0, 4.0, 100.0);
    let packed = host("z-packed", vec4(20.0, 50.0, 1.0, 35.0), cap, 95.0);
    let fragmented = host("a-fragmented", vec4(20.0, 0.0, 1.0, 0.0), cap, 95.0);
    let req = vec4(30.0, 0.0, 1.0, 15.0);
    let ranked = rank_hosts(&[fragmented.clone(), packed], &req, None, None);
    assert_eq!(ranked.len(), 2);
    assert!((ranked[0].weighted_chebyshev - ranked[1].weighted_chebyshev).abs() < 1e-9);
    assert!(ranked[0].cosine_affinity > ranked[1].cosine_affinity);
    assert_eq!(ranked[0].host_id, "z-packed");

    // Higher host weight scales down weighted Chebyshev load proportionally.
    let mut weighted_host = fragmented;
    weighted_host.host_id = "weighted-node".into();
    weighted_host.weight = 2.0;
    let ranked_w = rank_hosts(&[host("unit-node", vec4(20.0, 0.0, 1.0, 0.0), cap, 95.0), weighted_host], &req, None, None);
    assert_eq!(ranked_w[0].host_id, "weighted-node");
}

#[test]
fn ef1_admits_zero_heavy_reviews_under_full_build_slots_and_enforces_host_guards() {
    let guards = [HostGuard { host: "primary-box".into(), max_cpu_pct: Some(95), max_ram_pct: Some(85) }];
    let primary_lim = Ef1HostLimits::resolve_with_cpu_overrides(&["primary-box"], &guards, 90.0, 95.0, None).unwrap();
    let secondary_lim = Ef1HostLimits::resolve_with_cpu_overrides(
        &["secondary-box"], &[], 90.0, 95.0, Some("primary-box=95,secondary-box=90"),
    ).unwrap();
    assert_eq!((primary_lim.max_ram_pct, primary_lim.max_cpu_pct), (85.0, 95.0));
    assert_eq!((secondary_lim.max_ram_pct, secondary_lim.max_cpu_pct), (85.0, 90.0));

    let cap = vec4(95.0, 90.0, 2.0, 150.0);
    // Even with 3 draining heavy jobs above the 2-slot cap, 0-heavy-slot reviews are admitted if RAM/CPU pass.
    let full_primary = DrfhHost { host_id: "primary-box".into(), used: vec4(95.0, 85.0, 3.0, 20.0), capacity: cap, weight: 1.0, ef1_limits: primary_lim };
    let full_secondary = DrfhHost { host_id: "secondary-box".into(), used: vec4(90.0, 40.0, 2.0, 20.0), capacity: cap, weight: 1.0, ef1_limits: secondary_lim };
    assert!(rank_hosts(std::slice::from_ref(&full_primary), &vec4(1.0, 1.0, 1.0, 1.0), None, None).is_empty());
    let review = vec4(0.0, 0.0, 0.0, 1.0);
    let admitted = rank_hosts(&[full_primary, full_secondary], &review, None, None);
    assert_eq!(admitted.len(), 2);
    assert!(admitted.iter().all(|c| c.ef1_review_admitted));

    assert_eq!(admit_ef1_review(&vec4(40.0, 40.0, 2.0, 0.0), &vec4(0.0, 0.0, 1.0, 0.0), &cap, primary_lim, None), Err(Ef1Denial::RequiresHeavySlots));
    assert_eq!(admit_ef1_review(&vec4(50.0, 85.1, 2.0, 0.0), &review, &cap, primary_lim, None), Err(Ef1Denial::RamGuard));
    assert_eq!(admit_ef1_review(&vec4(95.1, 50.0, 2.0, 0.0), &review, &cap, primary_lim, None), Err(Ef1Denial::CpuGuard));
    assert_eq!(admit_ef1_review(&vec4(90.1, 50.0, 2.0, 0.0), &review, &cap, secondary_lim, None), Err(Ef1Denial::CpuGuard));
    assert_eq!(admit_ef1_review(&vec4(40.0, 40.0, 2.0, 150.0), &review, &cap, secondary_lim, None), Err(Ef1Denial::DiskGuard));
    assert_eq!(
        admit_ef1_review(
            &vec4(40.0, 40.0, 2.0, 0.0),
            &review,
            &cap,
            secondary_lim,
            Some(Ef1ShareCheck { reviewer_pre_weighted_share: 0.25, min_competing_weighted_share: 0.0 }),
        ),
        Err(Ef1Denial::EnvyViolation),
    );
}

#[test]
fn nan_inf_negative_zero_and_overflow_inputs_fail_closed() {
    assert_eq!(ResourceVec::new(-0.0, -0.0, -0.0, -0.0), Some(ResourceVec::default()));
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.01] {
        assert!(ResourceVec::new(bad, 1.0, 1.0, 1.0).is_none());
        assert!(ResourceVec::new(1.0, bad, 1.0, 1.0).is_none());
        assert!(ResourceVec::new(1.0, 1.0, bad, 1.0).is_none());
        assert!(ResourceVec::new(1.0, 1.0, 1.0, bad).is_none());
        assert!(weighted_dominant_share(&vec4(1.0, 1.0, 0.0, 1.0), &vec4(10.0, 10.0, 2.0, 10.0), bad).is_none());
    }
    assert!(weighted_dominant_share(&vec4(1.0, 1.0, 0.0, 1.0), &vec4(10.0, 10.0, 2.0, 10.0), 0.0).is_none());
    assert!(chebyshev_bottleneck(&vec4(1.0, 1.0, 0.0, 1.0), &ResourceVec::default(), &ResourceVec::default()).is_none());
    assert!(cluster_capacity(&[]).is_none());

    // Read-only peer host with 0 heavy_slots capacity accepts 0-heavy demand and rejects heavy demand.
    let ro_cap = vec4(90.0, 85.0, 0.0, 100.0);
    assert_eq!(chebyshev_bottleneck(&vec4(18.0, 17.0, 0.0, 10.0), &ResourceVec::default(), &ro_cap), Some(0.2));
    assert!(chebyshev_bottleneck(&vec4(18.0, 17.0, 0.0, 10.0), &vec4(0.0, 0.0, 1.0, 0.0), &ro_cap).is_none());

    let huge = vec4(f64::MAX, f64::MAX, 1.0, f64::MAX);
    assert!(huge.checked_add(&huge).is_none());
    assert!(chebyshev_bottleneck(&huge, &huge, &huge).is_none());
    assert_eq!(cosine_best_fit(&huge, &huge), Some(1.0));
    assert_eq!(cosine_best_fit(&vec4(1e-300, 1e-300, 0.0, 0.0), &vec4(1e-300, 1e-300, 0.0, 0.0)), Some(1.0));
    assert_eq!(cosine_best_fit(&ResourceVec::default(), &huge), Some(0.0));
}

#[test]
fn rank_hosts_total_order_is_transitive_across_sub_epsilon_and_mixed_ef1_chains() {
    let cap = vec4(100.0, 100.0, 2.0, 100.0);
    // Dense sub-micro and boundary-crossing increments that break non-transitive epsilon comparators.
    let mut forward = Vec::new();
    for idx in 0..24_u32 {
        let delta = f64::from(idx) * 7e-8;
        let heavy_used = if idx % 3 == 0 { 2.0 } else { 1.999_999_9 };
        let ram_used = 40.0 + f64::from(24 - idx) * 0.25;
        forward.push(host(
            &format!("node-{idx:02}"),
            vec4(50.0 + delta * 100.0, ram_used, heavy_used, 10.0),
            cap,
            95.0,
        ));
    }
    let mut reversed = forward.clone();
    reversed.reverse();

    let review_req = vec4(0.0, 0.0, 0.0, 0.0);
    let ranked_fwd: Vec<_> = rank_hosts(&forward, &review_req, None, None)
        .into_iter()
        .map(|c| c.host_id)
        .collect();
    let ranked_rev: Vec<_> = rank_hosts(&reversed, &review_req, None, None)
        .into_iter()
        .map(|c| c.host_id)
        .collect();
    assert_eq!(ranked_fwd.len(), 24);
    assert_eq!(ranked_fwd, ranked_rev);

    assert!(score_order_key(1e100) < score_order_key(2e100));
    assert!(score_order_key(-2e100) < score_order_key(-1e100));
}
