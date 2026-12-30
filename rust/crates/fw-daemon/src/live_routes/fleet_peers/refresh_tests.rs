use super::*;
use std::sync::mpsc::{self, Receiver, Sender};

const TIMEOUT: Duration = Duration::from_secs(5);
const FIRST: &str = "100.64.0.1";
const SECOND: &str = "100.64.0.2";
const THIRD: &str = "100.64.0.3";

fn controlled_probes(ips: &[&str]) -> (TailscalePeersBackend, Receiver<String>, Sender<bool>) {
    let peers: Map<String, Value> = ips
        .iter()
        .enumerate()
        .map(|(i, ip)| {
            let name = format!("peer-{i}");
            (
                name.clone(),
                serde_json::json!({"HostName":name, "Online":true, "TailscaleIPs":[ip]}),
            )
        })
        .collect();
    let bytes = serde_json::to_vec(&serde_json::json!({"Peer":peers})).unwrap();
    let (started, probes) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let wait = Mutex::new(wait);
    let backend = TailscalePeersBackend::with_full_probe_config(
        TAILSCALE_CACHE_TTL,
        Arc::new(move || Some(bytes.clone())),
        Arc::new(|| true),
        vec![LocalLlmPortSpec {
            kind: "ollama",
            port: DEFAULT_OLLAMA_PORT,
        }],
        Arc::new(move |ip, _| {
            started.send(ip.to_owned()).is_ok()
                && wait.lock().unwrap().recv_timeout(TIMEOUT).unwrap_or(false)
        }),
    );
    (backend, probes, release)
}

fn wait_for_sweep(backend: &TailscalePeersBackend) {
    let deadline = Instant::now() + TIMEOUT;
    while backend.cache().models_running {
        assert!(Instant::now() < deadline, "model sweep did not finish");
        std::thread::yield_now();
    }
}

#[test]
fn unchanged_address_keeps_models_until_the_next_probe_completes() {
    let (backend, probes, release) = controlled_probes(&[FIRST]);
    backend.refresh_addresses();
    assert_eq!(probes.recv_timeout(TIMEOUT).unwrap(), FIRST);
    release.send(true).unwrap();
    wait_for_sweep(&backend);
    let known = backend.list_peers()[0].local_llms.clone();
    assert_eq!(known.len(), 1);

    backend.refresh_addresses();
    assert_eq!(probes.recv_timeout(TIMEOUT).unwrap(), FIRST);
    assert_eq!(backend.list_peers()[0].local_llms, known);
    release.send(false).unwrap();
    wait_for_sweep(&backend);
    assert!(backend.list_peers()[0].local_llms.is_empty());
}

#[test]
fn address_refresh_during_each_slow_probe_reaches_later_peers() {
    let (backend, probes, release) = controlled_probes(&[FIRST, SECOND, THIRD]);
    backend.refresh_addresses();
    for ip in [FIRST, SECOND, THIRD] {
        assert_eq!(probes.recv_timeout(TIMEOUT).unwrap(), ip);
        backend.refresh_addresses();
        release.send(ip == THIRD).unwrap();
    }
    wait_for_sweep(&backend);
    assert_eq!(backend.list_peers()[2].local_llms.len(), 1);
}

#[test]
fn snapshot_reorders_probed_peers_and_drops_models_on_ip_change() {
    let (backend, probes, release) = controlled_probes(&[FIRST, SECOND]);
    backend.refresh_addresses();
    for ip in [FIRST, SECOND] {
        assert_eq!(probes.recv_timeout(TIMEOUT).unwrap(), ip);
        release.send(true).unwrap();
    }
    wait_for_sweep(&backend);
    let mut cache = backend.cache();
    let mut nodes = cache.nodes.clone();
    nodes.reverse();
    for node in &mut nodes {
        node.local_llms.clear();
    }
    nodes[0].ip = Some(THIRD.into());
    nodes[0].tailscale_ips = vec![THIRD.into()];
    cache.models_running = true;
    cache.install_nodes(nodes);
    assert!(cache.nodes[0].local_llms.is_empty());
    assert_eq!(
        cache.nodes[1].local_llms[0].endpoint,
        format!("http://{FIRST}:{DEFAULT_OLLAMA_PORT}")
    );
    assert_eq!(cache.probed, BTreeSet::from([1]));
}
