    function syncThreadNodes(data) {
      clearThreadNodes();
      if (!oState.showThreads || !data) {
        if (dom.engineSubtitle) {
          dom.engineSubtitle.textContent = nodes.length + "-Node Three.js WebGL Instrument";
        }
        return;
      }

      const gq = data.gate_queue || {};
      const running = Array.isArray(gq.running) ? gq.running : [];
      const queued = Array.isArray(gq.queued) ? gq.queued : [];
      const wts = fwNormalizeWorktrees(data.worktrees).items || [];
      const prs = (data.open_prs && Array.isArray(data.open_prs.items)) ? data.open_prs.items : [];

      const specs = [];
      running.slice(0, 3).forEach((r, idx) => {
        const prNum = r.pr != null ? ("#" + r.pr) : ("#" + (idx + 1));
        specs.push({
          id: "thread-gate-run-" + (r.id || r.pr || idx),
          parentId: "gate-queue",
          label: "Gate " + prNum,
          desc: "Running CORE gate PR " + prNum + " (" + (r.head_short || "head") + ") on " + (r.runner_host || "local") + ".",
          loadText: r.elapsed_s != null ? fmtDurShort(r.elapsed_s) : "RUN",
          latText: String(r.slot || "core").toUpperCase(),
          status: "RUNNING",
          tone: "ok",
          colorKey: "ok"
        });
      });

      queued.slice(0, 2).forEach((q, idx) => {
        const prNum = q.pr != null ? ("#" + q.pr) : ("#" + (idx + 1));
        specs.push({
          id: "thread-gate-q-" + (q.id || q.pr || idx),
          parentId: "gate-queue",
          label: "Queue " + prNum,
          desc: "Queued CORE gate PR " + prNum + " (" + (q.head_short || "head") + ") waiting for slot.",
          loadText: "Q#" + (idx + 1),
          latText: "CORE",
          status: "QUEUED",
          tone: "warn",
          colorKey: "warn"
        });
      });

      wts.slice(0, 4).forEach((wt, idx) => {
        const rawName = sanitizePlainProviderText(String(wt && wt.name ? wt.name : ("wt-" + (idx + 1))), 28) || ("wt-" + (idx + 1));
        const low = rawName.toLowerCase();
        let parentId = "verify-runner";
        if (low.includes("claude")) parentId = "claude";
        else if (low.includes("codex") || low.includes("test") || low.includes("eval")) parentId = "codex";
        else if (low.includes("gemini") || low.includes("neon")) parentId = "gemini";
        else if (idx % 2 === 1) parentId = "fw-daemon";
        specs.push({
          id: "thread-wt-" + idx,
          parentId,
          label: rawName.length > 15 ? (rawName.slice(0, 14) + "…") : rawName,
          desc: "Active worktree thread: " + rawName + (wt.updated_at ? (" (updated " + fmtClockShort(wt.updated_at) + ")") : ""),
          loadText: "WT",
          latText: "LIVE",
          status: "THREAD",
          tone: "ok",
          colorKey: "info"
        });
      });

      if (specs.length === 0) {
        prs.slice(0, 3).forEach((p, idx) => {
          const prNum = p.number != null ? ("#" + p.number) : ("#" + (idx + 1));
          specs.push({
            id: "thread-pr-" + (p.number || idx),
            parentId: "fw-daemon",
            label: "PR " + prNum,
            desc: "Open PR " + prNum + ": " + sanitizePlainProviderText(String(p.title || ""), 80),
            loadText: p.isDraft ? "DRAFT" : "OPEN",
            latText: "PR",
            status: "ACTIVE",
            tone: "ok",
            colorKey: "accent"
          });
        });
      }

      // Remote machine active tasks & traces -> orbiting satellites around their respective peer node
      const peerOuterIds = ["tauri", "cli", "mobile", "laptop", "workstation", "schedules", "agent-loops", "worktrees"];
      const fleetPeers = (data.fleet && Array.isArray(data.fleet.nodes)) ? data.fleet.nodes.filter((fn) => !fn.is_self) : [];
      const hostToOuter = Object.create(null);
      for (let pi = 0; pi < Math.min(8, fleetPeers.length); pi++) {
        if (fleetPeers[pi] && fleetPeers[pi].host) {
          hostToOuter[String(fleetPeers[pi].host).toLowerCase()] = peerOuterIds[pi];
        }
      }
      const remoteTasksList = Array.isArray(data.remote_tasks)
        ? data.remote_tasks
        : running
          .filter((r) => r && r.runner_host && hostToOuter[String(r.runner_host).toLowerCase()])
          .map((r, idx) => ({
            id: r.id || r.pr || idx,
            host: r.runner_host,
            title: "CORE #" + (r.pr != null ? r.pr : (idx + 1)),
            provider: "gate",
            status: "running",
            is_remote: true
          }));
      remoteTasksList.forEach((rt, ridx) => {
        if (!rt || !rt.is_remote) return;
        const oid = hostToOuter[String(rt.host || "").toLowerCase()];
        if (!oid) return;
        specs.push({
          id: "remote-task-" + ridx + "-" + String(rt.id || ridx).replace(/[^a-z0-9_-]/gi, "").slice(0, 12),
          parentId: oid,
          label: sanitizePlainProviderText(String(rt.title || "Task"), 18),
          desc: "[" + String(rt.host || "remote") + "] " + sanitizePlainProviderText(String(rt.title || "Active remote task"), 90) + " (" + String(rt.provider || "agent") + ")",
          loadText: String(rt.status || "RUN").toUpperCase().slice(0, 8),
          latText: String(rt.host || "remote").slice(0, 14),
          status: "RUNNING",
          tone: "ok",
          colorKey: "accent"
        });
      });

      const byParent = Object.create(null);
      specs.forEach((sp) => {
        const pid = nodeMap[sp.parentId] ? sp.parentId : "fw-daemon";
        sp.parentId = pid;
        if (!byParent[pid]) byParent[pid] = [];
        byParent[pid].push(sp);
      });

      Object.keys(byParent).forEach((pid) => {
        const parent = nodeMap[pid];
        const groupList = byParent[pid];
        groupList.forEach((sp, idx) => {
          const ang = (idx / Math.max(1, groupList.length)) * Math.PI * 2 + 0.55;
          const r3 = SHELL_META.thread.r3;
          const r2 = SHELL_META.thread.r2;
          const p3 = {
            x: parent.p3.x + Math.cos(ang) * r3,
            y: parent.p3.y + ((idx % 2 === 0 ? 1 : -1) * 0.85),
            z: parent.p3.z + Math.sin(ang) * r3
          };
          const p2 = {
            x: clamp(parent.p2.x + Math.cos(ang) * r2, -14.2, 14.2),
            y: 0,
            z: clamp(parent.p2.z + Math.sin(ang) * r2, -12.4, 12.4)
          };
          const mix = oState.modeMix;
          const node = {
            id: sp.id,
            label: sp.label,
            shell: "thread",
            ring: 4,
            accent: sp.colorKey,
            baseLoad: 40,
            baseLat: sp.latText,
            desc: sp.desc,
            isThread: true,
            parentId: pid,
            enabled: true,
            p3,
            p2,
            cur: {
              x: p2.x + (p3.x - p2.x) * mix,
              y: p2.y + (p3.y - p2.y) * mix,
              z: p2.z + (p3.z - p2.z) * mix
            },
            neighbors: [pid],
            group: null,
            coreMesh: null,
            haloMesh: null,
            glowSprite: null,
            pulseRing: null,
            hitMesh: null,
            labelEl: null,
            labelDotEl: null,
            labelTextEl: null
          };
          nodes.push(node);
          nodeMap[node.id] = node;
          liveNodeState[node.id] = {
            label: sp.label,
            desc: sp.desc,
            loadText: sp.loadText,
            latText: sp.latText,
            status: sp.status,
            tone: sp.tone,
            colorKey: sp.colorKey,
            isUnknown: false,
            isOff: false
          };
          if (parent.neighbors.indexOf(node.id) === -1) parent.neighbors.push(node.id);

          const edge = {
            id: pid + "--" + node.id,
            a: parent,
            b: node,
            kind: "thread",
            isThread: true,
            seed: ((idx + 1) * 0.29) % 1,
            archSign: idx % 2 === 0 ? 1 : -1,
            solidLine: null,
            dashedLine: null,
            arrowMesh: null,
            arrowMat: null,
            curve: null,
            packets: []
          };
          edges.push(edge);

          attachThreadNode3D(node);
          attachThreadEdge3D(edge);
        });
      });

      if (dom.engineSubtitle) {
        dom.engineSubtitle.textContent = nodes.length + "-Node Three.js WebGL Instrument";
      }
    }

    function setShowThreads(enabled) {
      oState.showThreads = !!enabled;
      syncThreadNodes(lastLiveData);
      updateAllUI();
      syncSceneStyles();
      if (oState.isActive && !oState.webglActive && dom.svgFallback.classList.contains("is-visible")) {
        renderSvgFallback();
      }
      if (oState.isActive && oState.webglActive) requestRenderOnce();
      updateOrbitLauncherSummary();
    }

    // Live T3 integration threads published by the T3 monitor (window.__fwT3Agents); never double-counted with daemon agents.
    function t3AgentsInfo() {
      const raw = window.__fwT3Agents;
      if (!raw || typeof raw !== "object") return { known: false, connected: false, running: 0, threads: [] };
      const running = raw.connected && Number(raw.running) > 0 ? Math.floor(Number(raw.running)) : 0;
      return { known: true, connected: !!raw.connected, running, threads: Array.isArray(raw.threads) ? raw.threads : [] };
    }
    function t3AgentsReading() {
      const t3 = t3AgentsInfo();
      if (!t3.known) {
        return { label: "T3 Agents", desc: "T3 integration status not reported yet.", loadText: "UNKNOWN", latText: "—",
          status: "UNKNOWN", tone: "unknown", colorKey: "unknown", isUnknown: true, isOff: false };
      }
      if (!t3.connected) {
        return { label: "T3 Agents", desc: "T3 integration is not connected or has Running threads disabled. No T3 agents counted.",
          loadText: "OFF", latText: "—", status: "OFFLINE", tone: "off", colorKey: "unknown", isUnknown: false, isOff: true };
      }
      const names = t3.threads.map((th) => th && (th.title || th.id)).filter(Boolean).slice(0, 3).join(", ");
      return {
        label: "T3 Agents",
        desc: t3.running > 0
          ? (t3.running + " T3 agent" + (t3.running === 1 ? "" : "s") + " running" + (names ? (": " + names) : "") + ".")
          : "T3 integration connected · no running agents.",
        loadText: t3.running + " run",
        latText: t3.running > 0 ? "LIVE" : "IDLE",
        status: t3.running > 0 ? "RUNNING" : "IDLE",
        tone: t3.running > 0 ? "info" : "ok",
        colorKey: "info",
        isUnknown: false,
        isOff: false
      };
    }
    function setT3Agents() {
      liveNodeState.t3 = t3AgentsReading();
      const n = nodeMap.t3;
      if (n) {
        n.label = liveNodeState.t3.label;
        n.desc = liveNodeState.t3.desc;
        if (n.labelTextEl) n.labelTextEl.textContent = n.label;
      }
      computeSustainedFiringFromRuntime(lastLiveData);
      updateAllUI();
      syncSceneStyles();
      if (oState.mode === "flowchart") renderFlowchartView(lastLiveData);
      if (oState.isActive && !oState.webglActive && dom.svgFallback.classList.contains("is-visible")) {
        renderSvgFallback();
      }
      if (oState.isActive && oState.webglActive) requestRenderOnce();
      updateOrbitLauncherSummary();
    }

