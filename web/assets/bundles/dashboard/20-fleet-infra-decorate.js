  function fleetInfraDecorate() {
    fleetInfraFrame = 0;
    FLEET_INFRA_PANELS.forEach(([panelId, category]) => {
      const panel = document.getElementById(panelId);
      if (!panel) return;
      let total = 0;
      panel.querySelectorAll(".machine-swipe-card, .list-row").forEach((row) => {
        if (row.parentElement && row.parentElement.closest(".list-row, .machine-swipe-card")) return;
        if (row.closest("#fwSharedSkills")) return; // Skills use the daemon switch.
        if (row.querySelector("#fleetReindexBtn")) return; // header row of the Stores list
        // Section-header rows (title + JSON / + New buttons) are never real items: no toggle, strip any stale one.
        if (row.classList.contains("list-row") && (row.querySelector(":scope > .fw-head-right, :scope > .fw-json-mini-btn") || row.classList.contains("fw-section-head"))) {
          row.classList.add("fw-section-head");
          row.classList.remove("fw-infra-off");
          const stale = row.querySelector(":scope > .fw-infra-ctl");
          if (stale) stale.remove();
          return;
        }
        if (row.classList.contains("fws-compact-row") || row.closest("#fwW4Sched")) return; // real schedule rows own their live toggle
        const label = fleetInfraLabel(row);
        if (!label) return;
        const key = category + ":" + (row.getAttribute("data-machine-card") || label.toLowerCase());
        total++;
        if (!row.querySelector(".fw-infra-ctl")) {
          const ctl = document.createElement("span");
          ctl.className = "fw-infra-ctl";
          ctl.innerHTML = '<span class="fw-infra-off-pill mono" hidden>OFF</span>' +
            '<button class="hw-toggle fw-infra-switch" type="button" role="switch" aria-checked="true"></button>';
          const sw = ctl.querySelector(".fw-infra-switch");
          sw.setAttribute("aria-label", "Turn " + label + " on or off");
          sw.dataset.infraKey = key;
          sw.dataset.infraCategory = category;
          sw.dataset.infraLabel = label;
          const machineHead = row.classList.contains("machine-swipe-card") ? row.querySelector(".machine-min-head") : null;
          if (machineHead) machineHead.insertBefore(ctl, machineHead.querySelector(".fw-min-btn"));
          else row.appendChild(ctl);
        }
        row.dataset.infraKey = key;
        fleetInfraApplyRow(row, key);
      });
      fleetInfraTotals[category] = total;
    });
    fleetInfraSyncOrbis();
  }

  function fleetInfraSchedule() {
    if (fleetInfraFrame) return;
    fleetInfraFrame = (window.requestAnimationFrame || ((fn) => setTimeout(fn, 16)))(fleetInfraDecorate);
  }

  function fleetInfraInit() {
    if (fleetInfraInit.done) return;
    fleetInfraInit.done = true;
    if (window.MutationObserver) {
      const observer = new MutationObserver(fleetInfraSchedule);
      FLEET_INFRA_PANELS.forEach(([panelId]) => {
        const panel = document.getElementById(panelId);
        if (panel) observer.observe(panel, { childList: true, subtree: true });
      });
    }
    document.addEventListener("click", (event) => {
      const sw = event.target && event.target.closest ? event.target.closest(".fw-infra-switch") : null;
      if (!sw) return;
      event.preventDefault();
      event.stopPropagation();
      const key = sw.dataset.infraKey;
      const on = !fleetInfraIsOn(key);
      if (on) delete fleetInfraState.items[key];
      else fleetInfraState.items[key] = { on: false, category: sw.dataset.infraCategory, label: sw.dataset.infraLabel };
      fleetInfraSave();
      try { if (window.fwUx5) window.fwUx5.queueToggles({ fleet_infra: { [String(sw.dataset.infraCategory || "").toLowerCase()]: { [key]: on } } }); } catch (_) {}
      document.querySelectorAll('[data-infra-key]').forEach((row) => {
        if (row.dataset.infraKey === key && !row.classList.contains("fw-infra-switch")) fleetInfraApplyRow(row, key);
      });
      fleetInfraSyncOrbis();
      const orbisId = fleetInfraOrbisId(sw.dataset.infraLabel);
      if (typeof showToast === "function") {
        showToast(sw.dataset.infraLabel + (on ? " ON" : " OFF") + (orbisId ? " · Orbis " + orbisId + (on ? " restored" : " disabled") : ""));
      }
    }, true);
    fleetInfraDecorate();
  }
  window.fwFleetInfraToggles = {
    storageKey: FLEET_INFRA_STORAGE_KEY,
    state: () => JSON.parse(JSON.stringify(fleetInfraState)),
    disabledOrbisNodes: () => Array.from(fleetInfraDisabledOrbisNodes()),
    refresh: fleetInfraDecorate,
    syncOrbis: fleetInfraSyncOrbis
  };
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", fleetInfraInit);
  else fleetInfraInit();


  function createOrbitVisualizerEngine() {
    /* 1. Fleet Watch 26-Node 4-Shell Orbital Topology
       Core (1) + Inner Providers (4) + Mid Control (7) + Outer Fleet (14) */
    const RAW_NODES = [
      /* Core (1) */
      { id: "fw-daemon", label: "fw-daemon", shell: "core", ring: 0, accent: "gold", baseLoad: null, baseLat: "—",
        desc: "Central local orchestrator bus coordinating provider routing, ledger writes, and local reading health." },

      /* Inner Ring — Model Providers (4) */
      { id: "claude", label: "Claude", shell: "inner", ring: 1, accent: "accent", baseLoad: null, baseLat: "—",
        desc: "Primary reasoning and architectural review provider routed through pace governance." },
      { id: "codex", label: "Codex", shell: "inner", ring: 1, accent: "ok", baseLoad: null, baseLat: "—",
        desc: "High-throughput code synthesis and automated verification worker provider." },
      { id: "gemini", label: "Gemini", shell: "inner", ring: 1, accent: "info", baseLoad: null, baseLat: "—",
        desc: "Multimodal synthesis, long-context analysis, and parallel research provider." },
      { id: "bonsai", label: "Bonsai 27B", shell: "inner", ring: 1, accent: "violet", baseLoad: null, baseLat: "—",
        desc: "Local quantized 27B model server providing zero-quota overflow and offline inference." },
      { id: "t3", label: "T3 Agents", shell: "inner", ring: 1, accent: "info", baseLoad: null, baseLat: "—",
        desc: "T3 Code integration threads running agent work alongside the local daemon." },

      /* Mid Ring — Control Plane & Intelligence (7) */
      { id: "rag", label: "RAG / BM25", shell: "mid", ring: 2, accent: "info", baseLoad: null, baseLat: "—",
        desc: "Hybrid lexical BM25 + dense vector retrieval engine serving grounded context slices." },
      { id: "hooks", label: "FW Hooks", shell: "mid", ring: 2, accent: "ok", baseLoad: null, baseLat: "—",
        desc: "Guard settings. Client enforcement is unverified." },
      { id: "pace", label: "Pace Engine", shell: "mid", ring: 2, accent: "warn", baseLoad: null, baseLat: "—",
        desc: "Burn-rate governor balancing rolling quota windows and automatic local spillover." },
      { id: "gate-queue", label: "Gate Queue", shell: "mid", ring: 2, accent: "info", baseLoad: null, baseLat: "—",
        desc: "Deterministic verification queue gating changes against regression checks." },
      { id: "mcp-mesh", label: "MCP Mesh", shell: "mid", ring: 2, accent: "info", baseLoad: null, baseLat: "—",
        desc: "Local tool protocol bridge connecting model sessions to verified capabilities." },
      { id: "ledger", label: "State Ledger", shell: "mid", ring: 2, accent: "violet", baseLoad: null, baseLat: "—",
        desc: "Append-only operational log preserving audit hashes and recovery checkpoints." },
      { id: "memory-sync", label: "Memory Sync", shell: "mid", ring: 2, accent: "ok", baseLoad: null, baseLat: "—",
        desc: "Deterministic index synchronizer keeping local context stores byte-aligned." },

      /* Outer Shell — Surfaces, Hosts, Schedules & Extensions (14) */
      { id: "tauri", label: "Tauri App", shell: "outer", ring: 3, accent: "info", baseLoad: null, baseLat: "—",
        desc: "Native desktop observatory window rendering live fleet stats and controls." },
      { id: "cli", label: "FW CLI", shell: "outer", ring: 3, accent: "ok", baseLoad: null, baseLat: "—",
        desc: "Low-overhead terminal interface for status probes, gates, and quick dispatches." },
      { id: "mobile", label: "Mobile", shell: "outer", ring: 3, accent: "accent", baseLoad: null, baseLat: "—",
        desc: "Pocket Fleet Watch companion surface featuring the 3D Orbis center hero view." },
      { id: "laptop", label: "Laptop", shell: "outer", ring: 3, accent: "muted", baseLoad: null, baseLat: "—",
        desc: "Portable companion node synced over encrypted mesh for mobile orchestration." },
      { id: "workstation", label: "Workstation", shell: "outer", ring: 3, accent: "muted", baseLoad: null, baseLat: "—",
        desc: "Primary desktop compute host running local daemon, GPU inference, and builds." },
      { id: "schedules", label: "Schedules", shell: "outer", ring: 3, accent: "ok", baseLoad: null, baseLat: "—",
        desc: "Jitter-aware cron and timer dispatcher driving periodic audits and handoffs." },
      { id: "agent-loops", label: "Agent Loops", shell: "outer", ring: 3, accent: "ok", baseLoad: null, baseLat: "—",
        desc: "Ephemeral autonomous worker loops executing bounded implementation tasks." },
      { id: "worktrees", label: "Worktrees", shell: "outer", ring: 3, accent: "muted", baseLoad: null, baseLat: "—",
        desc: "Isolated parallel repository checkouts preventing cross-task file collisions." },
      { id: "colab-gpu", label: "Colab GPU", shell: "outer", ring: 3, accent: "violet", baseLoad: null, baseLat: "—",
        desc: "Guarded remote burst GPU runtime with strict CU accounting and auto-teardown." },
      { id: "verify-runner", label: "Verify Runner", shell: "outer", ring: 3, accent: "ok", baseLoad: null, baseLat: "—",
        desc: "Headless regression harness validating builds, DOM integrity, and live stats." },
      { id: "watchdog", label: "Watchdog", shell: "outer", ring: 3, accent: "warn", baseLoad: null, baseLat: "—",
        desc: "Liveness monitor detecting stalled workers, memory pressure, and stale probes." },
      { id: "skills", label: "Skills", shell: "outer", ring: 3, accent: "muted", baseLoad: null, baseLat: "—",
        desc: "Versioned procedural playbooks loaded on demand for repeatable workflows." },
      { id: "plugins", label: "Plugins", shell: "outer", ring: 3, accent: "muted", baseLoad: null, baseLat: "—",
        desc: "Modular runtime extensions registering custom inspectors and protocol adapters." },
      { id: "notify-bus", label: "Notify Bus", shell: "outer", ring: 3, accent: "muted", baseLoad: null, baseLat: "—",
        desc: "Event fan-out channel delivering status handoffs and threshold alerts." },

      /* Ring 04 — Active Projects (4 dynamic slots hydrated from real configured projects) */
      { id: "proj-web-app", label: "Project Slot 1", shell: "projects", ring: 4, accent: "accent", baseLoad: null, baseLat: "—",
        desc: "No project assigned yet. Add a project in Projects to populate this orbit slot." },
      { id: "proj-orbis", label: "Project Slot 2", shell: "projects", ring: 4, accent: "gold", baseLoad: null, baseLat: "—",
        desc: "No project assigned yet. Add a project in Projects to populate this orbit slot." },
      { id: "proj-api-svc", label: "Project Slot 3", shell: "projects", ring: 4, accent: "info", baseLoad: null, baseLat: "—",
        desc: "No project assigned yet. Add a project in Projects to populate this orbit slot." },
      { id: "proj-docs-ops", label: "Project Slot 4", shell: "projects", ring: 4, accent: "violet", baseLoad: null, baseLat: "—",
        desc: "No project assigned yet. Add a project in Projects to populate this orbit slot." }
    ];

    const RAW_EDGES = [
      ["fw-daemon", "claude", "provider"],
      ["fw-daemon", "codex", "provider"],
      ["fw-daemon", "gemini", "provider"],
      ["fw-daemon", "bonsai", "provider"],
      ["fw-daemon", "t3", "provider"],
      ["fw-daemon", "rag", "rag"],
      ["fw-daemon", "hooks", "control"],
      ["fw-daemon", "pace", "pace"],
      ["fw-daemon", "gate-queue", "control"],
      ["fw-daemon", "mcp-mesh", "control"],
      ["fw-daemon", "ledger", "rag"],
      ["fw-daemon", "tauri", "fleet"],
      ["fw-daemon", "cli", "fleet"],
      ["fw-daemon", "mobile", "fleet"],
      ["fw-daemon", "workstation", "fleet"],
      ["fw-daemon", "laptop", "fleet"],
      ["pace", "claude", "pace"],
      ["pace", "codex", "pace"],
      ["pace", "gemini", "pace"],
      ["pace", "bonsai", "pace"],
      ["rag", "memory-sync", "rag"],
      ["rag", "ledger", "rag"],
      ["rag", "claude", "rag"],
      ["rag", "gemini", "rag"],
      ["rag", "skills", "rag"],
      ["ledger", "memory-sync", "rag"],
      ["hooks", "agent-loops", "guard"],
      ["hooks", "worktrees", "guard"],
      ["hooks", "gate-queue", "guard"],
      ["hooks", "ledger", "guard"],
      ["hooks", "plugins", "control"],
      ["mcp-mesh", "plugins", "fleet"],
      ["mcp-mesh", "skills", "fleet"],
      ["mcp-mesh", "agent-loops", "fleet"],
      ["mcp-mesh", "workstation", "fleet"],
      ["schedules", "agent-loops", "fleet"],
      ["schedules", "watchdog", "fleet"],
      ["schedules", "notify-bus", "fleet"],
      ["schedules", "cli", "fleet"],
      ["gate-queue", "verify-runner", "control"],
      ["gate-queue", "worktrees", "control"],
      ["gate-queue", "ledger", "control"],
      ["workstation", "bonsai", "provider"],
      ["workstation", "worktrees", "fleet"],
      ["colab-gpu", "bonsai", "provider"],
      ["colab-gpu", "fw-daemon", "provider"],
      ["tauri", "notify-bus", "fleet"],
      ["mobile", "notify-bus", "fleet"],
      ["laptop", "skills", "fleet"],
      ["watchdog", "workstation", "fleet"],
      ["watchdog", "laptop", "fleet"],
      ["watchdog", "colab-gpu", "fleet"],
      ["fw-daemon", "proj-web-app", "provider"],
      ["agent-loops", "proj-web-app", "fleet"],
      ["claude", "proj-web-app", "provider"],
      ["fw-daemon", "proj-orbis", "control"],
      ["gate-queue", "proj-orbis", "control"],
      ["tauri", "proj-orbis", "fleet"],
      ["mobile", "proj-orbis", "fleet"],
      ["fw-daemon", "proj-api-svc", "control"],
      ["verify-runner", "proj-api-svc", "fleet"],
      ["fw-daemon", "proj-docs-ops", "control"],
      ["mcp-mesh", "proj-docs-ops", "control"]
    ];

    // Pure visual ring-focus filters (zero fake/simulated overrides, metrics, or traffic).
    const SCENARIOS = {
      normal: { name: "All Live" },
      catchup: { name: "Providers" },
      rag: { name: "CORE Gate & PRs" },
      hookblock: { name: "Hooks & Safety" },
      unknown: { name: "Unknown ≠ 0%" }
    };

    const SHELL_META = {
      core: { label: "CORE · SHELL 00", r3: 0, r2: 0, size: 0.82 },
      inner: { label: "INNER · PROVIDERS", r3: 4.7, r2: 4.2, size: 0.46 },
      mid: { label: "MID · CONTROL PLANE", r3: 8.5, r2: 7.9, size: 0.36 },
      outer: { label: "OUTER · FLEET & SURFACES", r3: 12.6, r2: 11.7, size: 0.28 },
      projects: { label: "RING 04 · PROJECTS", r3: 15.6, r2: 14.5, size: 0.42 },
      thread: { label: "LIVE · ACTIVE THREADS", r3: 2.0, r2: 1.75, size: 0.22 }
    };

    const THEME_PALETTES = {
      dark: {
        clearHex: 0x06080c,
        clearAlpha: 0,
        gold: 0xffb536,
        accent: 0xff7a1a,
        ok: 0x2fd396,
        warn: 0xf5a524,
        crit: 0xf24b59,
        info: 0x4da6ff,
        violet: 0xa78bfa,
        muted: 0x9aa4b8,
        unknown: 0x757e8f,
        ringInner: 0xffb536,
        ringMid: 0x4da6ff,
        ringOuter: 0x6e7b94,
        ringOpacity: 0.24,
        edgeBase: 0x8ea0be,
        edgeHi: 0xeef1f6,
        edgeOff: 0x3b4252,
        edgeUnknown: 0x757e8f,
        dustColor: 0x8ec5ff,
        dustOpacity: 0.72,
        ambientIntensity: 0.85,
        isLight: false
      },
      light: {
        clearHex: 0xf4f4ef,
        clearAlpha: 0,
        gold: 0xd96800,
        accent: 0xd94e00,
        ok: 0x0e8a5e,
        warn: 0xb86f00,
        crit: 0xc92a38,
        info: 0x175cd3,
        violet: 0x6d46c9,
        muted: 0x4b5362,
        unknown: 0x727a88,
        ringInner: 0xd96800,
        ringMid: 0x175cd3,
        ringOuter: 0x6c7585,
        ringOpacity: 0.28,
        edgeBase: 0x3d4656,
        edgeHi: 0x12151b,
        edgeOff: 0xa7aeb9,
        edgeUnknown: 0x727a88,
        dustColor: 0x175cd3,
        dustOpacity: 0.32,
        ambientIntensity: 1.25,
        isLight: true
      },
      "high-contrast": {
        clearHex: 0x000000,
        clearAlpha: 1,
        gold: 0xffd000,
        accent: 0xffd000,
        ok: 0x00ff88,
        warn: 0xffb700,
        crit: 0xff3355,
        info: 0x00e5ff,
        violet: 0xd29eff,
        muted: 0xffffff,
        unknown: 0xc8d0dc,
        ringInner: 0xffd000,
        ringMid: 0x00e5ff,
        ringOuter: 0xffffff,
        ringOpacity: 0.48,
        edgeBase: 0xc8d2e2,
        edgeHi: 0xffffff,
        edgeOff: 0x555555,
        edgeUnknown: 0xc8d0dc,
        dustColor: 0x00e5ff,
        dustOpacity: 0.82,
        ambientIntensity: 1.05,
        isLight: false
      }
    };

    // Atom-style progressive ring orientations:
    // 1 ring: [0°] (flat plane)
    // 2 rings: [+45°, -45°] (X cross)
    // 3 rings: [+45°, -45°, 0°] (X cross + horizontal middle)
    // 4 rings: [+45°, -45°, 0°, 90°] (X cross + horizontal/vertical + cross)
    function getAtomRingTilts(count) {
      const d = Math.PI / 180;
      if (count <= 1) return [{ rx: 0, rz: 0 }];
      if (count === 2) return [{ rx: 0, rz: 45 * d }, { rx: 0, rz: -45 * d }];
      if (count === 3) return [{ rx: 0, rz: 45 * d }, { rx: 0, rz: -45 * d }, { rx: 0, rz: 0 }];
      return [
        { rx: 0, rz: 45 * d },
        { rx: 0, rz: -45 * d },
        { rx: 0, rz: 0 },
        { rx: 0, rz: 90 * d }
      ];
    }
    const _atomTilts4 = getAtomRingTilts(4);
    const RING_TILTS = {
      inner: _atomTilts4[0],    // +45° diagonal (X cross)
      mid: _atomTilts4[1],      // -45° diagonal (X cross)
      outer: _atomTilts4[2],    // 0° horizontal through middle
      projects: _atomTilts4[3]  // 90° vertical (+ cross with outer)
    };

    function rotateTilt(x, y, z, rx, rz) {
      const zx = x * Math.cos(rz) - y * Math.sin(rz);
      const zy = x * Math.sin(rz) + y * Math.cos(rz);
      const fy = zy * Math.cos(rx) - z * Math.sin(rx);
      const fz = zy * Math.sin(rx) + z * Math.cos(rx);
      return { x: zx, y: fy, z: fz };
    }

    function clamp(v, lo, hi) {
      return v < lo ? lo : (v > hi ? hi : v);
    }

    function hexToCss(hex) {
      return "#" + hex.toString(16).padStart(6, "0");
    }

    const nodes = [];
    const nodeMap = Object.create(null);

    function computeRingRadii(order) {
      const norm = normalizeOrbitRingOrder(order);
      const devIdx = norm.indexOf("devices");
      if (devIdx === 0) {
        return {
          inner: { r3: 6.4, r2: 5.9, size: 0.30 },
          mid: { r3: 9.8, r2: 9.1, size: 0.38 },
          outer: { r3: 12.8, r2: 11.9, size: 0.36 }
        };
      }
      if (devIdx === 1) {
        return {
          inner: { r3: 4.5, r2: 4.0, size: 0.46 },
          mid: { r3: 9.3, r2: 8.6, size: 0.30 },
          outer: { r3: 12.9, r2: 12.0, size: 0.36 }
        };
      }
      return {
        inner: { r3: 4.7, r2: 4.2, size: 0.46 },
        mid: { r3: 8.5, r2: 7.9, size: 0.36 },
        outer: { r3: 12.6, r2: 11.7, size: 0.28 }
      };
    }

