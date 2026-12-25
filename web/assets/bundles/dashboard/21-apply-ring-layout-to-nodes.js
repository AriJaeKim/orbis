    function applyRingLayoutToNodes(order, opts) {
      const norm = normalizeOrbitRingOrder(order);
      const radii = computeRingRadii(norm);
      const slotKeys = ["inner", "mid", "outer"];
      const slotTitles = ["INNER", "MID", "OUTER"];

      for (let si = 0; si < 3; si++) {
        const sk = slotKeys[si];
        const grp = ORBIT_RING_GROUPS[norm[si]] || ORBIT_RING_GROUPS[DEFAULT_ORBIT_RING_ORDER[si]];
        SHELL_META[sk].r3 = radii[sk].r3;
        SHELL_META[sk].r2 = radii[sk].r2;
        SHELL_META[sk].size = radii[sk].size;
        SHELL_META[sk].label = slotTitles[si] + " · " + grp.shortLabel;
      }

      const byShell = { core: [], inner: [], mid: [], outer: [], projects: [] };
      for (let i = 0; i < nodes.length; i++) {
        const n = nodes[i];
        if (n.isThread) continue;
        if (n.ringGroup === "core") {
          n.shell = "core";
          n.ring = 0;
          byShell.core.push(n);
        } else if (n.ringGroup === "projects") {
          n.shell = "projects";
          n.ring = 4;
          byShell.projects.push(n);
        } else {
          const idx = norm.indexOf(n.ringGroup);
          const safeIdx = idx === -1 ? 2 : idx;
          n.shell = slotKeys[safeIdx];
          n.ring = safeIdx + 1;
          byShell[n.shell].push(n);
        }
      }

      byShell.core.forEach((n) => {
        n.p3 = { x: 0, y: 0, z: 0 };
        n.p2 = { x: 0, y: 0, z: 0 };
      });

      byShell.inner.forEach((n, i) => {
        const count = Math.max(1, byShell.inner.length);
        const a = (i / count) * Math.PI * 2 + Math.PI * 0.25;
        const r3 = SHELL_META.inner.r3;
        n.ringAngle = a;
        n.p3 = rotateTilt(Math.cos(a) * r3, 0, Math.sin(a) * r3, RING_TILTS.inner.rx, RING_TILTS.inner.rz);
        const r2 = SHELL_META.inner.r2;
        n.p2 = { x: Math.cos(a) * r2, y: 0, z: Math.sin(a) * r2 };
      });

      byShell.mid.forEach((n, i) => {
        const count = Math.max(1, byShell.mid.length);
        const a = (i / count) * Math.PI * 2 + 0.32;
        const r3 = SHELL_META.mid.r3;
        n.ringAngle = a;
        n.p3 = rotateTilt(Math.cos(a) * r3, 0, Math.sin(a) * r3, RING_TILTS.mid.rx, RING_TILTS.mid.rz);
        const r2 = SHELL_META.mid.r2;
        n.p2 = { x: Math.cos(a) * r2, y: 0, z: Math.sin(a) * r2 };
      });

      byShell.outer.forEach((n, i) => {
        const count = Math.max(1, byShell.outer.length);
        const a = (i / count) * Math.PI * 2 - Math.PI * 0.5;
        const r3 = SHELL_META.outer.r3;
        n.ringAngle = a;
        n.p3 = rotateTilt(Math.cos(a) * r3, 0, Math.sin(a) * r3, RING_TILTS.outer.rx, RING_TILTS.outer.rz);
        const r2 = SHELL_META.outer.r2;
        n.p2 = { x: Math.cos(a) * r2, y: 0, z: Math.sin(a) * r2 };
      });

      byShell.projects.forEach((n, i) => {
        const count = Math.max(1, byShell.projects.length);
        const a = (i / count) * Math.PI * 2 + Math.PI * 0.18;
        const r3 = SHELL_META.projects.r3;
        n.ringAngle = a;
        n.p3 = rotateTilt(Math.cos(a) * r3, 0, Math.sin(a) * r3, RING_TILTS.projects.rx, RING_TILTS.projects.rz);
        const r2 = SHELL_META.projects.r2;
        n.p2 = { x: Math.cos(a) * r2, y: 0, z: Math.sin(a) * r2 };
      });

      const mix = (opts && typeof opts.mix === "number") ? opts.mix : 1.0;
      for (let i = 0; i < nodes.length; i++) {
        const n = nodes[i];
        if (n.isThread) continue;
        n.cur = {
          x: n.p2.x + (n.p3.x - n.p2.x) * mix,
          y: n.p2.y + (n.p3.y - n.p2.y) * mix,
          z: n.p2.z + (n.p3.z - n.p2.z) * mix
        };
        if (n.group) {
          n.group.position.set(n.cur.x, n.cur.y, n.cur.z);
          const baseR = SHELL_META[n.shell].size;
          if (n.coreMesh) n.coreMesh.scale.setScalar(baseR * 0.68);
          if (n.haloMesh) n.haloMesh.scale.setScalar(baseR * 1.18);
          if (n.glowSprite) n.glowSprite.scale.setScalar(baseR * (n.shell === "core" ? 4.8 : 3.2));
        }
      }

      if (opts && opts.syncRings && Array.isArray(orbitalRings)) {
        orbitalRings.forEach((r) => {
          const meta = SHELL_META[r.spec.key];
          if (!meta) return;
          r.spec.radius = meta.r3;
          r.spec.r2 = meta.r2;
        });
      }
    }

    (function buildNodes() {
      RAW_NODES.forEach((raw) => {
        const ringGroup = raw.shell === "core"
          ? "core"
          : (raw.shell === "projects"
            ? "projects"
            : (raw.shell === "inner" ? "providers" : (raw.shell === "mid" ? "control" : "devices")));
        const n = Object.assign({}, raw, {
          ringGroup,
          enabled: true,
          p3: { x: 0, y: 0, z: 0 },
          p2: { x: 0, y: 0, z: 0 },
          cur: { x: 0, y: 0, z: 0 },
          neighbors: [],
          group: null,
          coreMesh: null,
          haloMesh: null,
          glowSprite: null,
          pulseRing: null,
          hitMesh: null,
          labelEl: null,
          labelDotEl: null,
          labelTextEl: null
        });
        nodes.push(n);
        nodeMap[n.id] = n;
      });
      applyRingLayoutToNodes(state.orbitRingOrder || DEFAULT_ORBIT_RING_ORDER);
    })();

    const edges = [];
    (function buildEdges() {
      for (let i = 0; i < RAW_EDGES.length; i++) {
        const a = nodeMap[RAW_EDGES[i][0]];
        const b = nodeMap[RAW_EDGES[i][1]];
        const kind = RAW_EDGES[i][2];
        if (!a || !b) continue;
        edges.push({
          id: a.id + "--" + b.id,
          a,
          b,
          kind,
          seed: (i * 0.371) % 1,
          archSign: i % 2 === 0 ? 1 : -1,
          solidLine: null,
          dashedLine: null,
          curve: null,
          packets: []
        });
        if (a.neighbors.indexOf(b.id) === -1) a.neighbors.push(b.id);
        if (b.neighbors.indexOf(a.id) === -1) b.neighbors.push(a.id);
      }
    })();

    const reducedMotionMQ = window.matchMedia ? window.matchMedia("(prefers-reduced-motion: reduce)") : null;

    const oState = {
      isActive: false,
      mode: "3d",             // "2d" | "3d" | "flashy" (Default: 3D Orbit)
      showThreads: false,     // Show Active Threads in Orbit (OFF by default)
      muteOffline: !!state.muteOfflineOrbit, // Mute offline/stopped/disabled/paused nodes
      ringOrder: normalizeOrbitRingOrder(state.orbitRingOrder),
      density: state.orbitDensity === "detailed" ? "detailed" : "calm",
      modeMix: 1.0,
      targetModeMix: 1.0,
      scenario: "normal",
      shellFilter: "all",
      labelMode: "compact",   // "compact" | "full" | "off"
      selectedId: "fw-daemon",
      hoveredId: null,
      theme: state.theme || "dark",
      autoOrbit: true,
      ringMotion: !(reducedMotionMQ ? reducedMotionMQ.matches : false),
      ringAngles: { inner: 0, mid: 0, outer: 0, projects: 0 },
      manualPaused: false,
      reducedMotion: reducedMotionMQ ? reducedMotionMQ.matches : false,
      docHidden: document.hidden === true,
      webglActive: false,
      time: 0,
      lastFrameTs: 0,
      fpsSmooth: 60,
      rafId: 0,
      userInteracting: false,
      tween: null
    };

    const dom = {
      stageWrap: $("orb-stage-wrap"),
      canvas: $("constellation-canvas"),
      svgFallback: $("orb-svg-fallback-stage"),
      fallbackBanner: $("orb-fallback-banner"),
      fallbackMsg: $("orb-fallback-msg"),
      btnRetryWebgl: $("orb-btn-retry-webgl"),
      labelLayer: $("orb-label-layer"),
      btnAuto: $("orb-btn-auto"),
      lblAuto: $("orb-lbl-auto"),
      ledAuto: $("orb-led-auto"),
      btnPause: $("orb-btn-pause"),
      lblPause: $("orb-lbl-pause"),
      ledMotion: $("orb-led-motion"),
      mode2d: $("orb-mode-2d"),
      mode3d: $("orb-mode-3d"),
      modeFlashy: $("orb-mode-flashy"),
      modeFlowchart: $("orb-mode-flowchart"),
      flowchartMount: $("orbFlowchartMount"),
      styleSelect: $("orb-style-select"),
      scenarioPills: Array.from(document.querySelectorAll("#tab-constellation .orb-scenario-pill")),
      hudCam: $("orb-hud-cam"),
      hudRenderer: $("orb-hud-renderer"),
      hudScenarioBadge: $("orb-hud-scenario-badge"),
      hudHint: $("orb-hud-hint"),
      hudFps: $("orb-hud-fps"),
      btnLabels: $("orb-btn-labels"),
      btnZoomOut: $("orb-btn-zoom-out"),
      btnZoomIn: $("orb-btn-zoom-in"),
      btnResetCam: $("orb-btn-reset-cam"),
      kpiOnline: $("orb-kpi-online"),
      kpiQuota: $("orb-kpi-quota"),
      kpiHook: $("orb-kpi-hook"),
      kpiFlow: $("orb-kpi-flow"),
      inspShell: $("orb-insp-shell"),
      inspName: $("orb-insp-name"),
      inspDesc: $("orb-insp-desc"),
      inspLoad: $("orb-insp-load"),
      inspLatency: $("orb-insp-latency"),
      inspStatus: $("orb-insp-status"),
      inspLinks: $("orb-insp-links"),
      inspNeighbors: $("orb-insp-neighbors"),
      btnNodeToggle: $("orb-btn-node-toggle"),
      lblNodeToggle: $("orb-lbl-node-toggle"),
      shellTabs: Array.from(document.querySelectorAll("#tab-constellation .orb-shell-tab")),
      nodeList: $("orb-node-list"),
      engineSubtitle: $("orb-engine-subtitle")
    };

    /* 2. Live Readings Evaluation (100% Real /v1/live + /v1/prompt/trace, Strict Unknown != 0% Invariant) */
    const liveNodeState = Object.create(null);
    // REAL LIVE ONLY: Orbit packets and pulse rings fire strictly from real /v1/live and /v1/prompt/trace activity.
    // When idle (no active prompts, running gates/agents, or recent trace events within ORBIT_FIRE_WINDOW_MS),
    // packets and pulses are 0 and the visualizer stays calm and still.
    const ORBIT_FIRE_WINDOW_MS = 6000;
    const ORBIT_HUB_ID = "fw-daemon";
    const ORBIT_TELEMETRY_FEED_MAX = 25;
    let liveFiringNow = Object.create(null); // sustained real activity, recomputed from real live state
    const liveFireUntil = Object.create(null); // transient real trace/change events: nodeId -> expiry ms
    const liveFireSig = Object.create(null); // last seen signature per node, to detect real changes
    const liveTelemetryFeed = [];
    let fireExpiryTimerId = 0;
    let lastActivePacketCount = 0;
    let lastActivePulseCount = 0;

    function resolveProviderNodeId(hint) {
      const s = String(hint || "").toLowerCase();
      if (!s) return null;
      if (s.includes("claude") || s.includes("opus") || s.includes("sonnet") || s.includes("haiku")) return "claude";
      if (s.includes("codex") || s.includes("openai") || s.includes("gpt")) return "codex";
      if (s.includes("gemini") || s.includes("antigravity") || s.includes("neon")) return "gemini";
      if (s.includes("bonsai") || s.includes("qwen") || s.includes("local")) return "bonsai";
      if (s.includes("ollama")) return "watchdog";
      if (s.includes("colab")) return "colab-gpu";
      return null;
    }

    function renderLiveTelemetryFeed() {
      const listEl = $("orbLiveTelemetryList");
      const noteEl = $("orbLiveFeedNote");
      const activeIds = nodes.filter((n) => isNodeFiring(n)).map((n) => n.label || n.id);
      if (noteEl) {
        if (activeIds.length > 0) {
          noteEl.textContent = "Live firing (" + activeIds.length + "): " + activeIds.slice(0, 4).join(", ") + (activeIds.length > 4 ? "…" : "");
        } else if (lastLiveData && lastLiveData.generated_at) {
          noteEl.textContent = "Idle — waiting for real activity · /v1/live " + fmtClockShort(lastLiveData.generated_at);
        } else {
          noteEl.textContent = "Idle — waiting for real activity";
        }
      }
      if (!listEl) return;
      listEl.textContent = "";
      if (liveTelemetryFeed.length === 0) {
        const empty = document.createElement("div");
        empty.className = "orb-live-feed-idle";
        empty.textContent = "Idle — waiting for real activity";
        listEl.appendChild(empty);
        return;
      }
      if (activeIds.length === 0) {
        const idleBar = document.createElement("div");
        idleBar.className = "orb-live-feed-idle";
        idleBar.textContent = "Idle — waiting for real activity (recent real events below)";
        listEl.appendChild(idleBar);
      }
      liveTelemetryFeed.slice(0, 12).forEach((ev) => {
        const row = document.createElement("div");
        row.className = "orb-live-feed-row";
        const ts = document.createElement("span");
        ts.className = "orb-live-feed-ts";
        ts.textContent = ev.timeStr;
        const nd = document.createElement("span");
        nd.className = "orb-live-feed-node";
        nd.textContent = ev.nodeLabel;
        const msg = document.createElement("span");
        msg.className = "orb-live-feed-msg";
        msg.textContent = ev.summary;
        row.append(ts, nd, msg);
        listEl.appendChild(row);
      });
    }

    function recordLiveTelemetryEvent(nodeIds, title, detail) {
      const ids = Array.isArray(nodeIds) ? nodeIds.filter(Boolean) : [];
      const firstNode = ids.length && nodeMap[ids[0]] ? nodeMap[ids[0]].label : (ids[0] || "hub");
      const now = new Date();
      const timeStr = String(now.getHours()).padStart(2, "0") + ":" + String(now.getMinutes()).padStart(2, "0") + ":" + String(now.getSeconds()).padStart(2, "0");
      const summary = [String(title || "").trim(), String(detail || "").trim()].filter(Boolean).join(" · ").slice(0, 120);
      if (!summary) return;
      liveTelemetryFeed.unshift({ ts: Date.now(), timeStr, nodeLabel: firstNode, nodeIds: ids, summary });
      if (liveTelemetryFeed.length > ORBIT_TELEMETRY_FEED_MAX) liveTelemetryFeed.length = ORBIT_TELEMETRY_FEED_MAX;
      renderLiveTelemetryFeed();
    }

    function scheduleFireExpiryCheck() {
      if (fireExpiryTimerId) {
        clearTimeout(fireExpiryTimerId);
        fireExpiryTimerId = 0;
      }
      const now = Date.now();
      let earliest = Infinity;
      for (const k in liveFireUntil) {
        if (liveFireUntil[k] > now && liveFireUntil[k] < earliest) {
          earliest = liveFireUntil[k];
        }
      }
      if (!isFinite(earliest)) return;
      fireExpiryTimerId = window.setTimeout(() => {
        fireExpiryTimerId = 0;
        const curNow = Date.now();
        for (const k in liveFireUntil) {
          if (liveFireUntil[k] <= curNow) delete liveFireUntil[k];
        }
        renderLiveTelemetryFeed();
        syncSceneStyles();
        if (oState.mode === "flowchart") renderFlowchartView(lastLiveData);
        if (oState.isActive && !oState.webglActive && dom.svgFallback.classList.contains("is-visible")) {
          renderSvgFallback();
        }
        if (oState.isActive && oState.webglActive) requestRenderOnce();
        scheduleFireExpiryCheck();
      }, Math.max(60, earliest - now + 60));
    }

    function noteLiveChange(id, sig, changeLabel) {
      if (sig == null) return;
      const prev = liveFireSig[id];
      liveFireSig[id] = sig;
      if (prev !== undefined && prev !== sig) {
        liveFireUntil[id] = Date.now() + ORBIT_FIRE_WINDOW_MS;
        scheduleFireExpiryCheck();
        if (changeLabel) recordLiveTelemetryEvent([id], changeLabel, "");
      }
    }

    function computeSustainedFiringFromRuntime(data) {
      const firing = Object.create(null);
      const d = data || lastLiveData || {};
      const aa = d.active_agents || {};
      const t3a = aa.t3 || {};
      const byProv = t3a.by_provider || {};
      const gq = d.gate_queue || {};
      const runningGates = Array.isArray(gq.running) ? gq.running : [];
      if ((byProv.claudeAgent || byProv.claude || 0) > 0) firing.claude = true;
      if ((byProv.codex || 0) > 0) firing.codex = true;
      if ((byProv.antigravity || byProv.gemini || 0) > 0) firing.gemini = true;
      if ((t3a.running_runs || 0) > 0) firing["mcp-mesh"] = true;
      if (t3AgentsInfo().running > 0) firing.t3 = true;
      if (runningGates.length > 0) {
        firing["gate-queue"] = true;
        firing["verify-runner"] = true;
      }
      if (d.colab && (d.colab.busy || Number(d.colab.running_jobs || 0) > 0)) {
        firing["colab-gpu"] = true;
      }
      // Wire real active prompt session
      if (window.__fwOrchPromptActive) {
        firing["mcp-mesh"] = true;
        firing["agent-loops"] = true;
        const st = window.__fwLastOrchStatus || {};
        const pNode = resolveProviderNodeId(st.provider || st.active_provider || st.model || st.active_model || "");
        if (pNode) firing[pNode] = true;
      }
      // Wire real active subagents from window.__fwOrchSubagents
      const subSnap = window.__fwOrchSubagents;
      if (subSnap && Array.isArray(subSnap.subs)) {
        subSnap.subs.forEach((s) => {
          if (!s || s.status !== "running") return;
          firing["agent-loops"] = true;
          firing["mcp-mesh"] = true;
          const pNode = resolveProviderNodeId((s.provider || "") + " " + (s.model || ""));
          if (pNode) firing[pNode] = true;
        });
      }
      // Wire real active remote tasks onto their mapped Tailscale outer nodes
      const fleetNodes = (d.fleet && Array.isArray(d.fleet.nodes)) ? d.fleet.nodes : [];
      const outerIds = ["tauri", "cli", "mobile", "laptop", "workstation", "schedules", "agent-loops", "worktrees"];
      const nonSelfPeers = fleetNodes.filter((fn) => !fn.is_self);
      const activeRemoteHosts = new Set();
      (Array.isArray(d.remote_tasks) ? d.remote_tasks : []).forEach((rt) => {
        if (rt && rt.host) activeRemoteHosts.add(String(rt.host).toLowerCase());
      });
      const selfHostLower = String((fleetNodes.find((fn) => fn && fn.is_self)?.host) || "local host").toLowerCase();
      runningGates.forEach((gr) => {
        if (gr && gr.runner_host && String(gr.runner_host).toLowerCase() !== selfHostLower) {
          activeRemoteHosts.add(String(gr.runner_host).toLowerCase());
        }
      });
      for (let i = 0; i < Math.min(8, nonSelfPeers.length); i++) {
        const peer = nonSelfPeers[i];
        if (peer && peer.host && activeRemoteHosts.has(String(peer.host).toLowerCase())) {
          firing[outerIds[i]] = true;
        }
      }
      liveFiringNow = firing;
    }

