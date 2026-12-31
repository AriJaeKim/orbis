use super::*;

const MAX_RAM: f64 = 90.0;

fn pool(id: &str) -> ProjectPool {
    ProjectPool::new(id)
}

fn loads(rows: &[(&str, usize, usize)]) -> BTreeMap<String, ProjectLoad> {
    rows.iter()
        .map(|&(id, active, queued)| (id.to_owned(), ProjectLoad { active, queued }))
        .collect()
}

fn host(id: &str, ram: f64, active: usize, max: usize) -> HostCapacity {
    HostCapacity {
        host_id: id.into(),
        label: id.into(),
        ram_used_pct: Some(ram),
        ram_limit_pct: MAX_RAM,
        cpu_used_pct: Some(20.0),
        cpu_limit_pct: Some(85.0),
        require_known_cpu: true,
        total_ram_mb: None,
        active_jobs: Some(active),
        max_heavy_jobs: Some(max),
        online: true,
        supports_rust: true,
        supports_desktop: true,
        supports_python: true,
    }
}

fn input<'a>(
    pools: &'a [ProjectPool],
    loads: &'a BTreeMap<String, ProjectLoad>,
    max: usize,
) -> ElasticInput<'a> {
    ElasticInput {
        pools,
        loads,
        max_active_streams: max,
        unattributed_active: 0,
        ram_pct: Some(40.0),
        max_ram_pct: MAX_RAM,
        cpu_gated: false,
        provider_headroom: usize::MAX,
        burn_provider_headroom: None,
        hosts: &[],
    }
}

fn budgets(plan: &ElasticBudgets) -> Vec<(&str, usize, usize)> {
    plan.projects
        .iter()
        .map(|p| (p.project_id.as_str(), p.allocated_budget, p.new_starts))
        .collect()
}

#[test]
fn elastic_single_project_stretches_to_the_global_ceiling() {
    let pools = [ProjectPool { min_workers: 2, ..pool("orbis") }, pool("elnath")];
    let work = loads(&[("orbis", 0, 50)]);
    let plan = allocate_elastic_budgets(&input(&pools, &work, 12));
    assert_eq!(budgets(&plan), [("elnath", 0, 0), ("orbis", 12, 12)]);
    let orbis = plan.project("orbis").unwrap();
    assert_eq!((orbis.stretched_slots, orbis.reason), (10, PoolReason::GlobalLimit));
    assert_eq!(plan.project("elnath").unwrap().reason, PoolReason::NoDemand);
}

#[test]
fn elastic_max_workers_caps_one_project_and_none_is_unlimited() {
    let work = loads(&[("orbis", 0, 500)]);
    let capped = [ProjectPool { max_workers: Some(5), ..pool("orbis") }];
    let plan = allocate_elastic_budgets(&input(&capped, &work, 200));
    assert_eq!(budgets(&plan), [("orbis", 5, 5)]);
    assert_eq!(plan.projects[0].reason, PoolReason::AtMaxWorkers);
    let open = [pool("orbis")];
    assert_eq!(budgets(&allocate_elastic_budgets(&input(&open, &work, 200))), [("orbis", 200, 200)]);
}

#[test]
fn elastic_three_projects_share_surplus_by_weight_after_floors() {
    let pools = [
        ProjectPool { min_workers: 1, priority_weight: 300, ..pool("orbis") },
        ProjectPool { min_workers: 1, priority_weight: 200, ..pool("elnath") },
        ProjectPool { min_workers: 1, ..pool("pmh-sidekick") },
    ];
    let work = loads(&[("orbis", 0, 99), ("elnath", 0, 99), ("pmh-sidekick", 0, 99)]);
    let plan = allocate_elastic_budgets(&input(&pools, &work, 15));
    // 3 reserved, then 12 shared 3:2:1.
    assert_eq!(budgets(&plan), [("elnath", 5, 5), ("orbis", 7, 7), ("pmh-sidekick", 3, 3)]);
    // Unused share flows to the projects that still have work.
    let work = loads(&[("orbis", 0, 2), ("elnath", 0, 99), ("pmh-sidekick", 0, 99)]);
    let plan = allocate_elastic_budgets(&input(&pools, &work, 15));
    assert_eq!(plan.projects.iter().map(|p| p.allocated_budget).sum::<usize>(), 15);
    assert_eq!(plan.project("orbis").unwrap().allocated_budget, 2);
}

#[test]
fn elastic_order_of_pools_does_not_change_the_result() {
    let mut pools = vec![pool("a"), pool("b"), ProjectPool { min_workers: 3, ..pool("c") }];
    let work = loads(&[("a", 1, 9), ("b", 0, 9), ("c", 2, 9)]);
    let plan = allocate_elastic_budgets(&input(&pools, &work, 10));
    pools.reverse();
    assert_eq!(allocate_elastic_budgets(&input(&pools, &work, 10)), plan);
}

#[test]
fn elastic_floors_scale_down_when_they_exceed_the_ceiling() {
    let pools = [
        ProjectPool { min_workers: 6, ..pool("a") },
        ProjectPool { min_workers: 3, ..pool("b") },
        ProjectPool { min_workers: 3, ..pool("c") },
    ];
    let work = loads(&[("a", 0, 9), ("b", 0, 9), ("c", 0, 9)]);
    let plan = allocate_elastic_budgets(&input(&pools, &work, 4));
    assert_eq!(budgets(&plan), [("a", 2, 2), ("b", 1, 1), ("c", 1, 1)]);
}

#[test]
fn elastic_ram_gate_fails_closed_without_stopping_workers() {
    let pools = [pool("orbis"), pool("elnath")];
    let work = loads(&[("orbis", 3, 9), ("elnath", 0, 9)]);
    for (ram, reason) in [
        (Some(MAX_RAM), ElasticReason::RamGated),
        (Some(97.0), ElasticReason::RamGated),
        (None, ElasticReason::RamUnknown),
        (Some(f64::NAN), ElasticReason::RamUnknown),
    ] {
        let plan = allocate_elastic_budgets(&ElasticInput { ram_pct: ram, ..input(&pools, &work, 12) });
        assert!(plan.ram_gated);
        assert_eq!((plan.reason, plan.global_available_slots), (reason, 0));
        assert_eq!(budgets(&plan), [("elnath", 0, 0), ("orbis", 3, 0)]);
        assert!(plan.projects.iter().all(|p| p.reason == PoolReason::RamGated));
    }
}

#[test]
fn elastic_provider_headroom_limits_new_starts() {
    let pools = [pool("a"), pool("b")];
    let work = loads(&[("a", 1, 9), ("b", 0, 9)]);
    let held = allocate_elastic_budgets(&ElasticInput { provider_headroom: 0, ..input(&pools, &work, 8) });
    assert_eq!(budgets(&held), [("a", 1, 0), ("b", 0, 0)]);
    assert_eq!(held.reason, ElasticReason::ProviderHeld);
    let one = allocate_elastic_budgets(&ElasticInput { provider_headroom: 1, ..input(&pools, &work, 8) });
    assert_eq!(one.projects.iter().map(|p| p.new_starts).sum::<usize>(), 1);
}

#[test]
fn elastic_rebalance_drains_without_killing_workers() {
    let pools = [ProjectPool { min_workers: 1, ..pool("a") }, ProjectPool { min_workers: 1, ..pool("b") }];
    let mut a = 10;
    let mut b = 0;
    // Project b wakes while a holds every slot. Each finished worker frees one slot.
    let work = loads(&[("a", a, 20), ("b", b, 20)]);
    let plan = allocate_elastic_budgets(&input(&pools, &work, 10));
    assert_eq!(budgets(&plan), [("a", 5, 0), ("b", 5, 0)]);
    assert_eq!(plan.project("a").unwrap().active_workers, 10);
    assert_eq!(plan.project("a").unwrap().reason, PoolReason::Draining);
    for _ in 0..5 {
        a -= 1;
        let work = loads(&[("a", a, 20), ("b", b, 20)]);
        let plan = allocate_elastic_budgets(&input(&pools, &work, 10));
        assert_eq!(plan.project("a").unwrap().new_starts, 0);
        assert_eq!(plan.project("b").unwrap().new_starts, 1);
        b += 1;
    }
    let work = loads(&[("a", a, 20), ("b", b, 20)]);
    assert_eq!(budgets(&allocate_elastic_budgets(&input(&pools, &work, 10))), [("a", 5, 0), ("b", 5, 0)]);
    // When b goes idle, a stretches again.
    let work = loads(&[("a", a, 20)]);
    assert_eq!(budgets(&allocate_elastic_budgets(&input(&pools, &work, 10)))[0], ("a", 10, 5));
}

#[test]
fn elastic_disabled_and_fixed_projects_do_not_borrow() {
    let pools = [
        ProjectPool { enabled: false, ..pool("a") },
        ProjectPool { min_workers: 2, stretch_enabled: false, ..pool("b") },
    ];
    let work = loads(&[("a", 1, 9), ("b", 0, 9), ("owner/new", 0, 9)]);
    let plan = allocate_elastic_budgets(&ElasticInput { unattributed_active: 1, ..input(&pools, &work, 8) });
    // The paused project's running worker and the manual run still hold two slots.
    assert_eq!(budgets(&plan), [("a", 0, 0), ("b", 2, 2), ("owner/new", 4, 4)]);
    assert_eq!(plan.project("a").unwrap().reason, PoolReason::Disabled);
    assert_eq!(plan.project("b").unwrap().reason, PoolReason::StretchDisabled);
    assert!(!plan.project("owner/new").unwrap().configured);
}

#[test]
fn elastic_starts_spread_over_hosts_with_headroom() {
    let pools = [
        pool("orbis"),
        ProjectPool { preferred_hosts: vec!["DESKTOP-1".into()], ..pool("elnath") },
    ];
    let hosts = [
        host(LOCAL_HOST, 50.0, 1, 4),
        host("desktop-1.example.ts.net", 30.0, 0, 2),
        host("full.example.ts.net", 95.0, 0, 8),
        HostCapacity { online: false, ..host("off.example.ts.net", 10.0, 0, 8) },
        HostCapacity { active_jobs: None, ..host("stale.example.ts.net", 10.0, 0, 8) },
    ];
    let work = loads(&[("orbis", 0, 4), ("elnath", 0, 9)]);
    let plan = allocate_elastic_budgets(&ElasticInput { hosts: &hosts, ..input(&pools, &work, 10) });
    let elnath = plan.project("elnath").unwrap();
    assert!(!elnath.runs_locally);
    assert_eq!(elnath.allocated_budget, 2);
    assert_eq!(elnath.placements, [HostWorkers { host_id: hosts[1].host_id.clone(), workers: 2 }]);
    let orbis = plan.project("orbis").unwrap();
    assert_eq!(orbis.placements, [HostWorkers { host_id: LOCAL_HOST.into(), workers: 3 }]);
    assert_eq!((orbis.allocated_budget, orbis.unplaced_slots), (4, 1));
}

#[test]
fn elastic_preferred_host_must_exist_and_have_room() {
    let pools = [ProjectPool { preferred_hosts: vec!["gone".into()], ..pool("a") }, pool("b")];
    let hosts = [host(LOCAL_HOST, 50.0, 0, 4)];
    let work = loads(&[("a", 0, 9), ("b", 0, 9)]);
    let plan = allocate_elastic_budgets(&ElasticInput { hosts: &hosts, ..input(&pools, &work, 4) });
    assert_eq!(budgets(&plan), [("a", 0, 0), ("b", 4, 4)]);
    assert_eq!(plan.project("a").unwrap().reason, PoolReason::NoEligibleHost);
}

#[test]
fn pool_repository_mapping_prefers_the_full_slug() {
    let pools = [pool("orbis"), pool("fork/orbis")];
    assert_eq!(project_for_repo(&pools, "Owner/Orbis.git"), "orbis");
    assert_eq!(project_for_repo(&pools, "fork/orbis"), "fork/orbis");
    assert_eq!(project_for_repo(&pools, "owner/elnath"), "owner/elnath");
}

#[test]
fn pool_settings_validate_bounds_and_defaults() {
    let parsed: ProjectPool = serde_json::from_str(r#"{"project_id":"orbis"}"#).unwrap();
    assert_eq!(parsed, pool("orbis"));
    assert!(valid_pools(&[parsed.clone(), pool("owner/orbis")]));
    assert!(!valid_pools(&[parsed.clone(), parsed]));
    for bad in [
        pool(""),
        pool("Orbis"),
        pool("a b"),
        pool("a//b"),
        ProjectPool { max_workers: Some(0), ..pool("a") },
        ProjectPool { min_workers: 3, max_workers: Some(2), ..pool("a") },
        ProjectPool { priority_weight: 0, ..pool("a") },
        ProjectPool { priority_weight: MAX_PRIORITY_WEIGHT + 1, ..pool("a") },
        ProjectPool { preferred_hosts: vec!["bad host".into()], ..pool("a") },
        ProjectPool { label: "a\nb".into(), ..pool("a") },
    ] {
        assert!(!valid_pools(std::slice::from_ref(&bad)), "{bad:?}");
    }
}

#[test]
fn elastic_peer_cpu_guards_stop_placement_at_90_and_95_percent() {
    let pools = [ProjectPool { preferred_hosts: vec!["tower".into(), "laptop".into()], ..pool("orbis") }];
    let work = loads(&[("orbis", 0, 9)]);
    let place = |tower_cpu: f64, laptop_cpu: f64| {
        let guarded = |id: &str, cpu: f64, limit: f64| HostCapacity {
            cpu_used_pct: Some(cpu),
            cpu_limit_pct: Some(limit),
            ..host(id, 20.0, 0, 2)
        };
        let hosts = [guarded("tower", tower_cpu, 90.0), guarded("laptop", laptop_cpu, 95.0)];
        let plan = allocate_elastic_budgets(&ElasticInput { hosts: &hosts, ..input(&pools, &work, 4) });
        let project = plan.projects.into_iter().next().unwrap();
        let rows: Vec<_> = project.placements.iter().map(|p| (p.host_id.clone(), p.workers)).collect();
        (project.allocated_budget, rows, project.reason)
    };
    // 92% is over the 90% guard and under the 95% guard.
    assert_eq!(place(92.0, 92.0).1, [("laptop".to_owned(), 2)]);
    assert_eq!(place(89.9, 95.0).1, [("tower".to_owned(), 2)]);
    assert_eq!(place(90.0, 95.0), (0, vec![], PoolReason::NoEligibleHost));
}

#[test]
fn elastic_closed_local_gate_sends_flexible_projects_to_other_hosts() {
    let pools = [
        ProjectPool { max_workers: Some(3), ..pool("flexible") },
        ProjectPool { preferred_hosts: vec![LOCAL_HOST.into()], ..pool("here-only") },
    ];
    let work = loads(&[("flexible", 1, 9), ("here-only", 1, 9)]);
    let peer = "desktop-1.example.ts.net";
    let hosts = [host(LOCAL_HOST, 50.0, 2, 8), host(peer, 30.0, 0, 4)];
    let base = ElasticInput { hosts: &hosts, ..input(&pools, &work, 8) };
    for (gated, reason) in [
        (ElasticInput { cpu_gated: true, ..base }, PoolReason::CpuGated),
        (ElasticInput { ram_pct: Some(MAX_RAM), ..base }, PoolReason::RamGated),
        (ElasticInput { ram_pct: None, ..base }, PoolReason::RamGated),
    ] {
        let plan = allocate_elastic_budgets(&gated);
        assert_eq!(plan.global_available_slots, 0);
        // The local host entry still looks open, but it takes nothing.
        assert_eq!(budgets(&plan), [("flexible", 3, 2), ("here-only", 1, 0)]);
        let flexible = plan.project("flexible").unwrap();
        assert!(flexible.runs_locally);
        assert_eq!(flexible.placements, [HostWorkers { host_id: peer.into(), workers: 2 }]);
        assert_eq!((flexible.unplaced_slots, flexible.reason), (0, PoolReason::AtMaxWorkers));
        let here = plan.project("here-only").unwrap();
        assert!(here.placements.is_empty());
        assert_eq!(here.reason, reason);
        // Provider quota still limits remote starts.
        let one = allocate_elastic_budgets(&ElasticInput { provider_headroom: 1, ..gated });
        assert_eq!(budgets(&one), [("flexible", 2, 1), ("here-only", 1, 0)]);
        let none = allocate_elastic_budgets(&ElasticInput { provider_headroom: 0, ..gated });
        assert_eq!(budgets(&none), [("flexible", 1, 0), ("here-only", 1, 0)]);
        // Without a peer, nothing starts.
        let alone = allocate_elastic_budgets(&ElasticInput { hosts: &hosts[..1], ..gated });
        assert_eq!(budgets(&alone), [("flexible", 1, 0), ("here-only", 1, 0)]);
        assert_eq!(alone.project("flexible").unwrap().reason, reason);
    }
}

#[test]
fn elastic_closed_local_gate_shares_remote_slots_by_weight() {
    let pools = [
        ProjectPool { priority_weight: 300, ..pool("flexible") },
        ProjectPool { preferred_hosts: vec!["tower".into()], ..pool("remote") },
    ];
    let work = loads(&[("flexible", 0, 9), ("remote", 0, 9)]);
    let hosts = [host("tower", 30.0, 0, 4)];
    let gated = ElasticInput { cpu_gated: true, hosts: &hosts, ..input(&pools, &work, 8) };
    assert_eq!(budgets(&allocate_elastic_budgets(&gated)), [("flexible", 3, 3), ("remote", 1, 1)]);
}

#[test]
fn elastic_closed_local_gate_keeps_project_limits_for_other_hosts() {
    let pools = [
        ProjectPool { min_workers: 1, stretch_enabled: false, ..pool("fixed") },
        ProjectPool { priority_weight: 10_000, ..pool("high") },
        ProjectPool { priority_weight: 1, ..pool("low") },
    ];
    let work = loads(&[("fixed", 1, 9), ("high", 0, 9), ("low", 0, 9)]);
    let tower = [host("tower", 30.0, 0, 1)];
    let base = ElasticInput { hosts: &tower, ..input(&pools, &work, 8) };
    for gated in [
        ElasticInput { cpu_gated: true, ..base },
        ElasticInput { ram_pct: Some(MAX_RAM), ..base },
        ElasticInput { ram_pct: None, ..base },
    ] {
        let plan = allocate_elastic_budgets(&gated);
        assert_eq!(budgets(&plan), [("fixed", 1, 0), ("high", 1, 1), ("low", 0, 0)]);
        assert_eq!(plan.project("fixed").unwrap().reason, PoolReason::StretchDisabled);
        assert_eq!(plan.project("low").unwrap().reason, PoolReason::GlobalLimit);
    }
    // A project below its minimum is still held by this computer when no other host is open.
    let below = [ProjectPool { min_workers: 2, stretch_enabled: false, ..pool("fixed") }];
    let alone = ElasticInput { cpu_gated: true, ..input(&below, &work, 8) };
    assert_eq!(allocate_elastic_budgets(&alone).project("fixed").unwrap().reason, PoolReason::CpuGated);

    // Both projects accept only one computer, and it has one slot.
    let tied = ["a", "b"].map(|id| ProjectPool { preferred_hosts: vec!["tower".into(), LOCAL_HOST.into()], ..pool(id) });
    let work = loads(&[("a", 0, 1), ("b", 0, 1)]);
    let hosts = [host("tower", 30.0, 0, 1), host("laptop", 30.0, 0, 1)];
    let plan = allocate_elastic_budgets(&ElasticInput { cpu_gated: true, hosts: &hosts, ..input(&tied, &work, 8) });
    assert_eq!(budgets(&plan), [("a", 1, 1), ("b", 0, 0)]);
    assert_eq!(plan.project("b").unwrap().reason, PoolReason::NoEligibleHost);
}

#[test]
fn elastic_refill_mode_backward_compatible_json_defaults_to_always() {
    let legacy: ProjectPool = serde_json::from_str(r#"{"project_id":"orbis"}"#).unwrap();
    assert_eq!(legacy.refill_mode, RefillMode::Always);
    let burn: ProjectPool = serde_json::from_str(
        r#"{"project_id":"orbis","refill_mode":"burn_until_on_pace"}"#,
    )
    .unwrap();
    assert_eq!(burn.refill_mode, RefillMode::BurnUntilOnPace);
    let roundtrip: ProjectPool = serde_json::from_str(&serde_json::to_string(&burn).unwrap()).unwrap();
    assert_eq!(roundtrip, burn);
}

#[test]
fn elastic_burn_until_on_pace_holds_when_burn_headroom_zero_without_blocking_always() {
    let pools = [
        pool("always-proj"),
        ProjectPool {
            min_workers: 2,
            refill_mode: RefillMode::BurnUntilOnPace,
            ..pool("burn-proj")
        },
    ];
    let work = loads(&[("always-proj", 0, 4), ("burn-proj", 1, 4)]);
    // Regular provider headroom is open, but no provider is burn/catch-up eligible.
    let held = allocate_elastic_budgets(&ElasticInput {
        burn_provider_headroom: Some(0),
        ..input(&pools, &work, 4)
    });
    assert_eq!(budgets(&held), [("always-proj", 3, 3), ("burn-proj", 1, 0)]);
    assert_eq!(held.project("burn-proj").unwrap().reason, PoolReason::ProviderHeld);
    assert_eq!(held.project("always-proj").unwrap().reason, PoolReason::GlobalLimit);

    // When burn headroom opens, burn-proj receives its reserved floor and stretches normally.
    let open = allocate_elastic_budgets(&ElasticInput {
        burn_provider_headroom: Some(usize::MAX),
        ..input(&pools, &work, 4)
    });
    assert_eq!(budgets(&open), [("always-proj", 1, 1), ("burn-proj", 3, 2)]);

    // When burn-proj has zero queued work, it reports EmptyBacklogPaused.
    let empty_burn = loads(&[("always-proj", 0, 2), ("burn-proj", 0, 0)]);
    let paused = allocate_elastic_budgets(&ElasticInput {
        burn_provider_headroom: Some(usize::MAX),
        ..input(&pools, &empty_burn, 4)
    });
    assert_eq!(paused.project("burn-proj").unwrap().reason, PoolReason::EmptyBacklogPaused);
}

#[test]
fn elastic_burn_provider_headroom_caps_total_burn_starts_without_starving_always() {
    let pools = [
        ProjectPool {
            min_workers: 2,
            priority_weight: 300,
            refill_mode: RefillMode::BurnUntilOnPace,
            ..pool("burn-a")
        },
        ProjectPool {
            min_workers: 2,
            priority_weight: 200,
            refill_mode: RefillMode::BurnUntilOnPace,
            ..pool("burn-b")
        },
        ProjectPool {
            min_workers: 0,
            priority_weight: 100,
            refill_mode: RefillMode::Always,
            ..pool("always-proj")
        },
    ];
    let work = loads(&[("burn-a", 0, 4), ("burn-b", 0, 4), ("always-proj", 0, 4)]);
    let plan = allocate_elastic_budgets(&ElasticInput {
        provider_headroom: usize::MAX,
        burn_provider_headroom: Some(1),
        ..input(&pools, &work, 4)
    });
    let burn_starts =
        plan.project("burn-a").unwrap().new_starts + plan.project("burn-b").unwrap().new_starts;
    assert_eq!(burn_starts, 1, "burn-only pools must share at most burn_provider_headroom=1");
    assert_eq!(plan.project("always-proj").unwrap().new_starts, 3, "always pool must not be starved");
    assert_eq!(plan.project("burn-a").unwrap().reason, PoolReason::ProviderHeld);
    assert_eq!(plan.project("burn-b").unwrap().reason, PoolReason::ProviderHeld);
    assert_eq!(plan.project("always-proj").unwrap().reason, PoolReason::GlobalLimit);
}
