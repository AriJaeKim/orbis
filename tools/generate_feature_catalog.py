"""Generate the Orbis feature catalog from public source declarations."""
from collections import defaultdict
from pathlib import Path
import json, re, sys
if not __package__:
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from tools import catalog_notes, catalog_wiring, feature_reality, generate_architecture_map as atlas
ROOT, OUTPUT = atlas.ROOT, atlas.ROOT / "docs/FEATURE_CATALOG.md"
DAEMON, DESKTOP = atlas.CRATES / "fw-daemon/src", atlas.ROOT / "desktop/src"
codes, table = atlas.codes, atlas.table

PLATFORM = "Core Platform & Control Plane"
ROUTING = "Multi-Agent Orchestration & Routing"
ECONOMICS = "Token Economics, Meters & Pacing"
KNOWLEDGE = "RAG, Knowledge & Memory"
GOVERNANCE = "Governance, Safety & Review"

DOMAINS = {  # Specific prefixes win regardless of order.
    PLATFORM: {
        "Authentication & sessions": "auth devices",
        "Tailscale & Serve proxy": "tailscale",
        "Updater & rollback": "updater",
        "Diagnostics & health": "diagnostics doctor health ready status telemetry",
        "Browser pairing (origin-bound)": "pairing",
        "Licensing": "license",
        "Secrets request flow": "secrets",
        "SSE events": "events/stream", "Worktrees": "worktrees",
        "PR watch & CI logs": "prs",
        "Workspace files & Git": "workspace",
        "Fleet & dashboard": "fleet dashboard live",
        "Import & export": "import export",
        "Standalone cutover": "standalone cutover",
        "Preview": "preview", "Attachments & transcription": "attachments transcribe",
        "Local thread images": "media",
        "Feature requests & backlog": "feature-requests backlog",
        "Runtime switches & capabilities": "toggles capabilities",
    },
    ROUTING: {
        "Auto-delegation & resource guards": "auto delegates",
        "Prompt router, steering & queue": "prompt orchestrator clarify adhoc",
        "Dispatch evaluation & ledger": "dispatch",
        "Model drift": "models/drift", "Custom cores": "cores",
        "Multi-provider adapters & models": "providers models local-llm",
        "Custom harnesses": "harness harnesses", "Polymath Packs": "packs",
        "Schedules": "schedules fw-schedules",
        "24/7 improvement loops": "loops",
        "Coach lessons (L2.5)": "coach",
        "T3 SQLite reads & CLI delivery": "t3 integrations/t3",
        "Threads & output": "thread threads thread-output", "Wake delivery": "wake",
        "MCP servers": "mcp", "Experiments": "experiments",
    },
    ECONOMICS: {
        "Provider token efficiency": "token-efficiency",
        "Usage meters & token economics": "token-economics",
        "Pacing modes": "pacing providers/pacing-mode",
        "Delegation balance policy": "delegation/balance",
        "Authenticated peer computers": "peers",
        "Colab pacing": "colab/pacing",
        "Colab runtime pool, leases & aggregate CU": "colab",
    },
    KNOWLEDGE: {
        "Retrieval & collections": "rag",
        "Incremental sync": "rag/sync",
        "Memory files": "memory-files",
        "Thread search": "rag/threads/search",
        "Context policy": "context-policy",
        "Projects": "projects",
    },
    GOVERNANCE: {
        "File visibility policy": "file-policy",
        "Hooks, timers & scripts": "hooks hook-timers custom-scripts scripts",
        "Grants": "grants",
        "Review process": "review-process reviews",
        "Verification gates & regression": "verify regression",
    },
}


def capabilities(paths):
    index = {prefix: (heading, label) for heading, groups in DOMAINS.items()
             for label, prefixes in groups.items() for prefix in prefixes.split()}
    rows = defaultdict(list)
    for path in sorted(paths):
        topic = path.split("/", 2)[2].rstrip("/")
        while topic and topic not in index:
            topic = topic.rpartition("/")[0]
        rows[index.get(topic, ("Other API surfaces", path.split("/")[2]))].append(path)
    for heading in [*DOMAINS, "Other API surfaces"]:
        entries = [[label, codes(routes)] for (domain, label), routes in rows.items() if domain == heading]
        if entries:
            yield heading, table(["Capability", "API entry points"], sorted(entries))


def declarations():
    harness = atlas.production(atlas.CRATES / "fw-core/src/harness_adapter.rs")
    kinds = harness.split("pub enum HarnessKind {", 1)[1].split("}", 1)[0]
    packs = atlas.production(DAEMON / "packs.rs").split("const STARTERS:", 1)[1].split("];", 1)[0]
    pacing = atlas.production(DAEMON / "toggles/providers.rs")
    modes = json.loads(atlas.read(ROOT / "docs/openapi.v1.json"))["components"]["schemas"]["ProviderPacingMode"]["enum"]
    daemon = re.search(r'fn validate_pacing_mode\b[^{]*\{([^}]*)', pacing)[1]
    desktop = re.search(r'const PACING_MODES: PacingMode\[\] = ([^;]+);', atlas.read(DESKTOP / "registry.ts"))[1]
    if "ProviderPacingMode" not in daemon or "PACING_MODE_CATALOG" not in desktop:
        raise ValueError("Desktop pacing choices differ from the daemon write route")
    return {
        "Built-in harness adapters": re.findall(r"(?m)^\s*(\w+),", kinds),
        "Starter packs": re.findall(r'\(\s*"([\w-]+)"', packs),
        "Provider pacing modes accepted by Desktop and the daemon write route": modes,
    }


def evidence(settings, tools):
    details = defaultdict(list)
    if {"watch_pull_request", "unwatch_pull_request", "ci_logs", "ci_rerun"} <= tools:
        details[PLATFORM].append(
            "With PR watching enabled, call `watch_pull_request` with `url` and `thread_id`. The daemon persists the watch "
            "and wakes that thread on check pass or failure, a merge conflict, a new review, merge or closure. "
            "Check, conflict and review wakes persist in `pr-wake-events.json`, so a restart delivers each once. "
            "A watch with `thread_id` also links the PR to that thread; the link stays listed by `pr_list` after unwatch "
            "or merge. `link_pull_request` adds a link without polling; `unlink_pull_request` and the PR Watch panel remove it. "
            "Use the returned `id` for `ci_logs`, `ci_rerun` or `unwatch_pull_request`. The [PR Watch panel](../web/assets/pr_watch_panel.js) "
            "shows polling status and failure logs. Enable or disable polling in Settings → PR Watch & CI Logs. "
            "The primary daemon saves `pr_watch.enabled` and applies it immediately."
        )
    def wiring_status(checks):
        wired = all(token in atlas.read(ROOT / path) for path, token in checks)
        return "Live & Wired" if wired else "Partially Wired / Drifted"
    details[ECONOMICS].append(catalog_wiring.token_efficiency(wiring_status))
    peer_status = wiring_status((
        ("web/index.html", "/assets/peer_nodes.js"),
        ("web/assets/peer_failover.js", "await healthy(target)"),
        ("rust/crates/fw-daemon/src/runtime/daemon_loop.rs", "server.announce_shutdown()"),
        ("rust/crates/fw-daemon/src/runtime/daemon_loop.rs", "b.drain_lease()"),
        ("rust/crates/fw-daemon/src/schedule_output.rs", 'reserve_launch("schedules"'),
        ("rust/crates/fw-daemon/src/backlog/slot_refill_dispatch.rs", 'reserve_launch("backlog"'),
        ("android/fw-app/src/com/fleetwatch/app/MainActivity.java", "history.firstHealthy("),
        *(("web/assets/peer_nodes.js", f"V1_ROUTES.{route}")
          for route in ("postPeers", "postDelegates", "getDelegates", "postPeersPairingCode")),
        ("rust/crates/fw-daemon/src/http/peers.rs", "shared_projects("),
        ("rust/crates/fw-daemon/src/http/peers.rs", "t3_handoff::receive("),
        ("rust/crates/fw-daemon/src/t3_handoff/runtime.rs", "transfer::launch("),
        ("web/assets/peer_nodes.js", "Resume in T3 here"),
        ("rust/crates/fw-daemon/src/workload_balancer/linked.rs", "tailnet_dispatch::result("),
        ("rust/crates/fw-daemon/src/workload_balancer.rs", "PeerCache::restore("),
        ("rust/crates/fw-daemon/src/workload_balancer/linked/persistence.rs", "peer_links::save("),
        ("rust/crates/fw-daemon/src/http/stream_io.rs", "job.dispatch("),
        ("rust/crates/fw-daemon/src/http/peer_dispatch.rs", "Attempt::RejectedUnavailable("),
        ("rust/crates/fw-daemon/src/schedule_dispatch.rs", "portable::place("),
        ("rust/crates/fw-daemon/src/http/prompt_routes.rs", "portable::place("),
        ("rust/crates/fw-daemon/src/http/auth.rs", "auth_store::redeem_pairing("),
        ("rust/crates/fw-mcp/src/tools/mod.rs", "environment_link::handle_call("),
        ("rust/crates/fw-daemon/src/http/preflighted_dispatch.rs", "peers::respond("),
        ("rust/crates/fw-daemon/src/delegate_placement.rs", "filtered_snapshot("),
        ("rust/crates/fw-daemon/src/http/session_routes.rs", "extend_delegates("),
    ))
    details[ROUTING].append(
        f"**Peer computers** \u00b7 {peer_status}. Open Parallel Work Lanes, then Peer computers. "
        "Choose providers and generate a single-use code under Settings > Peer Nodes. Enter the private HTTPS address and code or Orbis login "
        "on the sender or use environment_link with a code. Link in both directions for reciprocal work. Encrypted links survive restarts. "
        "Auto placement can retry confirmed pre-launch failures. Read-only prompts and delegate schedules support auto placement. "
        "GET /v1/peers reports capacity and worker metadata. POST /v1/delegates with target_node "
        "set to auto and permission_mode set to read_only can place portable tasks from project-free threads. "
        "Full Fleet with mesh preference also supports implicit auto placement. "
        "Reciprocal per-peer Schedules opt-in enables fenced schedule and backlog takeover after drain or lease expiry. "
        "Choose shared projects on the receiver. Send read-only tasks or view results on its peer card. "
        "Mirror a T3 thread to one standby. Cancel before stopping. After release, resume manually or opt in to auto-resume. Forget finished checkpoints or let them expire after 30 days. "
        "On disconnect, web and Android try saved peers. Use the banner to switch back. See [peer setup](PEER_NODES.md)."
    )
    receipt_wiring = (
        ("http/session_routes.rs", "store.append_tool_output"),
        ("harness_api/context.rs", "receipts::lookup("),
        ("harness_api.rs", "assemble_thread_messages("),
        ("web_host_routes/prompt_recording.rs", "harness_api::recorded_history("),
    )
    wired = all(token in "".join(atlas.production(DAEMON / path).split())
                for path, token in receipt_wiring)
    status = "Live & Wired" if wired else "Partially Wired / Drifted"
    details[KNOWLEDGE].append(
        f"**Search pruned tool output** \u00b7 {status}. With auto-compaction enabled, "
        "use `/receipt <message_id> <phrase>` or `/receipt <message_id> #12` in the same "
        "project thread. Native and recorded web prompts receive up to eight redacted lines "
        "as quoted data. Lookup expires 24 hours after the output was recorded and stops "
        "at clear or deletion. [Input and limits](tool-receipts.md)."
    )
    delegation_status = wiring_status((
        ("web/index.html", "persistDelegationToDaemon({ always_delegate:"),
        ("desktop/src/components/streamSettings.tsx", "always_delegate: change.always"),
        ("desktop/src/prompterShell.ts", "await sendRecordedTurn("),
        ("desktop/src/prompterShell.ts", "webPrompt: sendDaemonWebPrompt"),
        ("desktop/src/daemonThreads.ts", "daemon_web_prompt"),
        ("desktop/src-tauri/src/daemon_client.rs", 'api, "POST", "/v1/prompt"'),
        ("rust/crates/fw-daemon/src/web_host_routes/prompt_dispatch.rs", "settings.always_delegate"),
        ("rust/crates/fw-daemon/src/http/prompt_routes.rs", "portable::place("),
        ("rust/crates/fw-daemon/src/http/portable.rs", "place_delegate("),
    ))
    daemon = "rust/crates/fw-daemon/src"
    watch_status = wiring_status((
        ("web/index.html", "/assets/x_watch_panel.js"),
        ("web/assets/x_watch_panel.js", "V1_ROUTES.patchXWatch"),
        ("web/assets/x_watch_panel.js", "V1_ROUTES.getXWatch"),
        (f"{daemon}/http/preflighted_dispatch.rs", "x_watch::respond("),
        (f"{daemon}/runtime/daemon_loop.rs", "x_watcher.spawn_tick_if_due("),
        (f"{daemon}/x_watch/outbox.rs", "inbox.push_account_batch("),
        (f"{daemon}/wake_inbox/durable.rs", "self.read_accounts("),
        (f"{daemon}/web_host_routes.rs", "self.inbox.mark_applied_to_prompt("),
    ))
    details[PLATFORM].append(
        f"**Account Watch** · {watch_status}. Use Settings > Account Watch to add accounts, edit feeds and change polling intervals. "
        "The first poll records existing posts. New alerts wait in the saved configuration until the target thread’s inbox "
        "accepts the batch. Restarting retries the same batch without fetching those posts again."
    )
    classification_status = wiring_status((
        (f"{daemon}/auto_policy.rs", "store.classify_with_backend(&req)"),
        (f"{daemon}/auto_policy.rs", "policy.classify_for_auto(Some(self)"),
        (f"{daemon}/auto_policy/classification.rs", "get_or_init(OnnxGliClassClassifier::configured)"),
        (f"{daemon}/auto_policy/classification.rs", "model.classify(&[question], &policy)"),
        (f"{daemon}/decision_model/onnx_gliclass.rs", "impl Backend for OnnxGliClassClassifier"),
    ))
    details[ROUTING].extend([
        f"**Auto classification** \u00b7 {classification_status}. "
        "`POST /v1/auto/classify` uses local GLiClass when built with "
        "`onnx-decision` and started with `FW_DECISION_MODEL_DIR` and `ORT_DYLIB_PATH`. "
        "The model directory contains `model.onnx` and `tokenizer.json`. "
        "High-risk prompts bypass inference. Missing or incompatible models and uncertain predictions "
        "keep the policy category and report `fallback_reason` with null confidence.",
    ])
    reuse_status = wiring_status((
        ("web/index.html", 'bindDaemonSwitch($("ossReuseCheck"), "oss_reuse_check"'),
        ("rust/crates/fw-daemon/src/toggles/store.rs", "next.oss_reuse_check = enabled"),
        ("rust/crates/fw-daemon/src/http/dispatch_evaluate.rs", "plan.oss_reuse_check = reuse"),
        ("rust/crates/fw-daemon/src/delegate_placement.rs", "crate::oss_reuse::append"),
        ("rust/crates/fw-daemon/src/web_host_routes/prompt_preparation.rs", "crate::oss_reuse::append"),
    ))
    details[ROUTING].extend([
        catalog_notes.tool_schema_sanitization(wiring_status),
        catalog_notes.child_checkpoint_relaunch(wiring_status),
        f"**OSS reuse check** \u00b7 {reuse_status}. Settings > General saves `oss_reuse_check` (default on) "
        "through /v1/toggles. Implementation and fix workers receive a pre-build search directive. "
        "Workers perform the search, locally only in air-gap mode. The daemon does not download code. "
        "Set `oss_reuse_licenses` to a nonempty subset of MIT, Apache-2.0, BSD-2-Clause, BSD-3-Clause, "
        "ISC and Unlicense. The [attribution helper](../rust/crates/fw-daemon/src/oss_reuse.rs) "
        "returns THANKS.md and NOTICE metadata for exact matches only.",
        "The [Model Drift panel](../web/assets/model_drift_panel.js) reads health, saves thresholds, records observed turns and probes models. Alert acknowledgments last for the browser tab.",
        f"**Always delegate while on** \u00b7 {delegation_status}. Web and Desktop save `auto_delegation.always_delegate` "
        "through /v1/toggles. When enabled, eligible thread prompts launch a worker through the "
        "[delegate admission path](../rust/crates/fw-daemon/src/delegate_placement.rs). Off keeps the turn inline. "
        "Requires a configured delegate runner. Web and Desktop preserve provider pins. Schedules stay separate.",
        "Delegate targets include Claude, Codex and Gemini (Agy). Qwen4/Colibri, Bonsai, Colab and registered "
        "loopback HTTP providers receive bounded text only. Text-only requests never fall back to a CLI. "
        "Custom CLIs need a loopback text bridge. "
        "Add endpoints under Providers and select a worker in Web delegation settings or Desktop Threads.",
        "Interactive Codex turns send queued text through `turn/steer`. Only a matching turn "
        "acknowledgment removes the message. Unaccepted input stays available for the next turn. "
        "Hosts sharing a queue can append while a provider receives input. If a client gets HTTP 503 "
        "when confirming receipt, retry the same message IDs.",
        "Auto routing uses task tiers. Unpinned Codex research uses Astra 6.3. "
        "Pro rules can be saved and reloaded, but dispatch ignores those rows.",
        "**Never hold (Live & Wired).** Select Never hold per provider in pacing settings "
        "(`never_hold` via `POST /v1/providers/pacing-mode` or `provider_pacing` in `POST /v1/toggles`). "
        "Never hold (slow) (`never_hold_slow`) starts one worker when host occupancy is zero. Never hold (auto) (`never_hold_auto`) "
        "runs one worker over pace or near a host limit, several during burn or under pace. All skip meter pacing holds and step-downs. Explicit holds, meter checks and hard caps remain. "
        "Select Auto to return to automatic pacing.",
        "**Shared skills (Live & Wired).** Fleet > Skills manages sharing via /v1/skills. Claude skips skills with ML markers in any staged file.",
        "**Model discovery (Live & Wired).** Web and Desktop use the provider catalog. "
        "Reported capabilities and successful prompt or delegate completions confirm provider-specific models. "
        "Only measured samples contribute to performance profiles. A name alone stays pending. "
        "Lightweight Antigravity tasks use Helium. Explicit Hydrogen and Fable pins remain available.",
        "**Worker routing (Live & Wired).** Workers stop at 85% session or weekly usage. "
        "Blind reviews require `author_provider` and `reviewer_family`. ML work is restricted to Astra 6.3 and Neon. "
        "Auto delegates check ranked alternatives before launch. The `routing` receipt records the selected "
        "provider, model, effort, node, mode, reason and failed candidates.",
        "**Auto classification (Live & Wired).** `POST /v1/auto/classify`, "
        "Auto prompts, dispatch and slot refill share [category "
        "selection](../rust/crates/fw-daemon/src/auto_policy/classification.rs). "
        "Standard daemon builds include GLiClass. To opt in, set "
        "`FW_DECISION_MODEL_DIR` to a trusted absolute local directory "
        "containing `model.onnx` and `tokenizer.json` and `ORT_DYLIB_PATH` to "
        "the absolute local ONNX Runtime 1.24+ library. Restart after "
        "changes. The daemon caches the first load result. High-risk work "
        "skips inference. Missing artifacts, uncertain predictions and builds "
        "without `onnx-decision` use deterministic rules. Check `backend`, "
        "`confidence` and `fallback_reason` in the response. Category "
        "suggestions cannot relax confirmation, provider restrictions or "
        "Claude ML isolation.",
        "Auto classification stays in process. The loopback logprob "
        "classifier and decision receipt writer remain unused here to avoid "
        "forwarding prompts or creating a second log. Policy-only callers use "
        "the full risk and touched-path rules, since the generic heuristic "
        "predicts tiers. Dispatch uses "
        "`fw_core::routing_receipt::prepare_eligible_menu`. "
        "`revalidate_and_decide` handles provider selections, which GLiClass "
        "never makes.",
        *catalog_wiring.T3_DELIVERY_AND_RESTORE,
        "Native chat polls send the active thread ETag and skip transcript parsing and rendering on HTTP 304. "
        "The web client displays the last transcript for up to 16 recently viewed T3 threads "
        "while refreshing from the daemon. This cache lives only in page memory.",
        "Custom core verification checks an HTTP health endpoint, connects to a Unix socket or checks for an executable binary without launching it.",
    ])
    dedup = ROOT / "tools/research_dedup.py"
    starter = ROOT / "examples/starter-config/schedules.example.json"
    if dedup.is_file() and starter.is_file() and "WATCH_RECHECK_INTERVAL_DAYS" in atlas.read(dedup):
        details[ROUTING].append(
            "The [research pre-filter](../tools/research_dedup.py) rechecks `[WATCH]` duplicates on a changed "
            "tag (`--observed-tag` or `--observed-release`), an unusable date or seven elapsed days. "
            "The [Tier-0 starter](../examples/starter-config/schedules.example.json) is a paused daily "
            "Colab check on synthetic cases. See [setup and activation](../examples/starter-config/README.md) "
            "for `POST /v1/schedules` and the required native harness."
        )
    for label, values in declarations().items():
        if not values:
            raise ValueError(f"Missing source declarations for {label}")
        group = ECONOMICS if "pacing" in label else ROUTING
        details[group].append(f"{label} · {codes(values)}")
    for group, modules in (
        (PLATFORM, ("auth_store", "tailscale", "updater", "secrets_prompt", "sse", "pr_watch")),
        (ROUTING, ("http/delegate_guards", "queued_run_order", "auto_router", "schedule_runner", "t3_chat", "cores")),
        (ECONOMICS, ("http/rw_options", "meters", "token_economics", "balance_input", "colab_pacing")),
        (KNOWLEDGE, ("rag_indexer", "rag_sqlite", "rag_vector_provider", "dynamic_rag", "thread_rag")),
        (GOVERNANCE, ("file_policy", "hook_timers", "grants", "review_process", "regression")),
    ):
        links = [f"[{m}](../rust/crates/fw-daemon/src/{m}.rs)" for m in modules if (DAEMON / f"{m}.rs").is_file()]
        if links:
            details[group].append("Source · " + ", ".join(links))
    if "Subscription Optimization" in settings:
        details[ECONOMICS].append("Web Settings includes **Subscription Optimization**.")
    dynamic = "\n".join(
        atlas.production(p)
        for p in [DAEMON / "dynamic_rag.rs", *sorted((DAEMON / "dynamic_rag").glob("*.rs"))]
        if p.is_file()
    )
    if "FTS5" in dynamic and (DAEMON / "rag_sqlite.rs").is_file():
        details[KNOWLEDGE].append("SQLite FTS5 supports lexical lookup.")
    if "int8" in atlas.production(DAEMON / "rag_vector_provider.rs") and "HybridRrf" in dynamic:
        details[KNOWLEDGE].append("Hybrid RRF combines ranked results with compact int8 vector search.")
    if "start_thread_search(" in dynamic:
        details[KNOWLEDGE].append(
            "**Hybrid retrieval** — Live & Wired. Conversations and the code index run concurrently. "
            "Timed-out workers signal cancellation. Repeated searches reuse verified conversation snippets "
            "and read-only SQLite queries until the underlying data changes. Each prompt applies the current visibility policy.")
    if "orchestrator_thread_id" in atlas.production(DAEMON / "http/projects.rs") and (
        "fwProjectOrchestrator" in atlas.read(ROOT / "web/index.html")
        and "orchestratorThreadId" in atlas.read(ROOT / "desktop/src/App.tsx")
    ):
        details[KNOWLEDGE].append(
            "Each project has a pinned **Orchestrator** thread. Project Prompter and Chat share its history on web, mobile and desktop."
        )
    if 'data-proj-card="rules"' in atlas.read(ROOT / "web/index.html"):
        details[KNOWLEDGE].append("The project page exposes **Project Rules**.")
    if 'data-proj-card="memory"' in atlas.read(ROOT / "web/index.html"):
        details[KNOWLEDGE].append(
            "In **Project Memory**, search, create, edit, pin or delete entries and attach evidence and a commit SHA. "
            "Edits check the last read revision and keep the draft on conflict."
        )
    if (ROOT / "rust/crates/fw-daemon/src/context_packet.rs").is_file():
        details[KNOWLEDGE].append(
            "**Context packets and routine memory (Live & Wired).** Authenticated browser prompts "
            "can save explicit formatting preferences. Project memory search includes archived task "
            "preferences. Supplemental limits are 22 KiB for orchestration, 16 KiB for delegates "
            "and 8 KiB for local text workers. Peer dispatch excludes local grounding."
        )
    gates = sorted(p.stem for p in (ROOT / "tests").glob("test_oss_*.py"))
    if gates: details[GOVERNANCE].append("OSS and privacy gates · " + codes(gates))
    details[GOVERNANCE].extend(catalog_notes.governance(wiring_status))
    return details


def settings_rows(labels):
    categories = {
        "Appearance & layout": "theme|background|wallpaper|color|avatar|style|size|layout|drawer|ring|display",
        "Automation & governance": "hook|loop|review|delegation|visibility|policy|safety",
        "Providers & routing": "provider|harness|model|routing|core|pack|rag|engine|subscription|compute",
        "Connections & operations": "connect|phone|t3|diagnostic|license|inspector|import|operator",
    }
    groups = defaultdict(list)
    for label in labels:
        category = next((k for k, pattern in categories.items() if re.search(pattern, label, re.I)),
                        "General & experience")
        groups[category].append(label)
    return [[k, codes(v)] for k, v in sorted(groups.items())]


def desktop():
    app = atlas.read(DESKTOP / "App.tsx")
    views = app.split("export const VIEWS:", 1)[1].split("];", 1)[0]
    labels = re.findall(r'label:\s*"([\w -]+)"', views)
    groups = defaultdict(list)
    for path in sorted(DESKTOP.rglob("*.tsx"), key=lambda p: p.as_posix()):
        if re.fullmatch(r"[A-Z]\w*", path.stem) and "__tests__" not in path.parts:
            groups[path.parent.relative_to(DESKTOP).as_posix()].append(path.stem)
    return labels, groups


def mobile():
    rows = []
    for build in sorted((ROOT / "android").glob("**/build*apk.py")):
        manifest = build.with_name("AndroidManifest.xml")
        if manifest.is_file():
            package = re.search(r'package="([\w.]+)"', atlas.read(manifest))[1]
            rows.append(["Android APK", f"`{package}`", f"`{build.relative_to(ROOT).as_posix()}`"])
    rows.append(["iOS WebView shell", "SwiftUI with WKWebView", "`ios/FleetWatchApp/Sources/FleetWatchApp.swift`"])
    app = atlas.read(ROOT / "mobile/src/App.tsx")
    screens = sorted(set(re.findall(r'import .*? from [\'"]\./screens/(\w+)[\'"]', app)))
    rows.append(["Mobile Expo", codes(screens), "`mobile/src/App.tsx`"])
    return table(["Shell", "Package or screens", "Entry point"], rows)


def suites():
    # Count stand-alone suite files, excluding Rust support modules and inline tests.
    patterns = {
        "Python": "tests/test_*.py",
        "Web": "tests/*.test.*",
        "Android web settings": "tests/fw_android/*.test.js",
        "Rust integration": "rust/crates/*/tests/*.rs",
        "Desktop": "desktop/src/**/*.test.*",
        "Mobile": "mobile/tests/*.test.*",
        "Android Java": "android/*/test/**/*Test.java",
        "Android JS": "android/*/test/*.test.js",
    }
    return [[name, str(sum(p.is_file() for p in ROOT.glob(pattern))), f"`{pattern}`"]
            for name, pattern in patterns.items()]


def render():
    crates = [row[0] for row in atlas.workspace_rows()]
    operations = atlas.route_operations()
    families = atlas.route_groups(operations)
    paths = {p for group in families.values() for p in group}
    modules = atlas.tool_groups()
    tools = {t for group in modules.values() for t in group}
    commands = atlas.cli_commands()
    tabs, settings, _, _ = atlas.web_inventory()
    views, components = desktop()
    panels = [name for group in components.values() for name in group if name.endswith("Panel")]
    tests = suites()
    counts = {
        "Workspace crates": len(crates),
        "API route families": len(families),
        "API paths": len(paths),
        "API operations (excluding HEAD)": len(operations),
        "MCP tools": len(tools),
        "CLI commands": len(commands),
        "Web tabs": len(tabs),
        "Settings groups": len(settings),
        "Desktop views": len(views),
        "Desktop panels": len(panels),
        "Test suites (files)": sum(int(row[1]) for row in tests),
    }
    sections = [
        "# Orbis Feature Catalog",
        "Generated from repository source. Some capabilities depend on build flags, configuration or access. "
        "See the [Architecture Map](ARCHITECTURE_MAP.md) for dispatch, storage and system topology.",
        "## Executive Feature Summary",
        table(["Surface", "Count"], [[name, str(n)] for name, n in counts.items()]),
        "Workspace · " + codes(crates),
        "Route families follow the architecture map. Each namespace groups single-segment paths under "
        "`(root)`. Braces mark dynamic path segments. Each method and path pair counts once. The tables below group paths by task.",
        feature_reality.scorecard(*feature_reality.classify(
            families, modules, commands, tabs, settings, views, panels)),
    ]
    notes = evidence(settings, tools)
    for heading, routes in capabilities(paths):
        sections.extend(["## " + heading, routes, *notes[heading]])
        if heading == GOVERNANCE:
            sections.extend(["### Test suites", table(["Suite", "Files", "Discovery"], tests),
                             "Counts exclude inline Rust tests and nested integration helpers."])
    sections.extend([
        "## Client Surfaces",
        "### Web tabs & Settings groups",
        "The Orbis tab uses the internal ID constellation.",
        "Tab IDs · " + codes(tabs),
        table(["Catalog category", "Settings labels"], settings_rows(settings)),
        "### Desktop Tauri views, panels & components",
        "Navigation · " + codes(views),
        "Panels are components whose names end in `Panel`. Paths are relative to `desktop/src`.",
        table(["Folder", "TSX components"], [[k, codes(v)] for k, v in components.items()]),
        "### Android APK, iOS WebView shell & Expo Mobile", mobile(),
        "### `fleet-watch` commands", codes(commands),
        "### `fw-mcp` tools by capability",
        table(["Capability", "Tool names"], [
            [module.split(".")[0].removesuffix("_tools").replace("_", " ").title(), codes(names)]
            for module, names in modules.items()]),
        """## How Continuous Updates Work

Run from the repository root and commit the regenerated catalog with the source change.

```sh
python -I -B -X utf8 tools/generate_feature_catalog.py
python -I -B -X utf8 tools/generate_feature_catalog.py --check
```

Python test discovery checks the committed bytes. Update the shared scanners when declaration
formats change. New route topics appear under Other API surfaces until categorized.

For a daily scheduler, use `--out <registered-root>/docs/FEATURE_CATALOG.md` and verify that
path with `--check --out`. The next enabled RAG sync indexes changed Markdown.""",
    ])
    return "\n\n".join(sections) + "\n"


if __name__ == "__main__":
    sys.exit(atlas.generate(render, OUTPUT, "Feature catalog", __doc__))
