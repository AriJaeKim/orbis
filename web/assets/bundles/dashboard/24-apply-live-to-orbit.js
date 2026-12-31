    function applyLiveToOrbit(data) {
      if (!data) return;
      lastLiveData = data;
      if (oState.mode === "flowchart") renderFlowchartView(data);
      const provs = data.providers || {};
      const claude = provs.claude || {};
      const codex = provs.codex || {};
      const gemini = provs.gemini || {};
      const hw = data.hardware || {};
      const gq = data.gate_queue || {};
      const tg = data.team_gate || {};
      const svcs = data.services || {};
      const hooks = data.hooks || {};
      const prs = (data.open_prs && Array.isArray(data.open_prs.items)) ? data.open_prs.items : [];
      const prOk = !!(data.open_prs && data.open_prs.ok);
      const conflicts = prs.filter((p) => String(p.mergeable || "").toUpperCase() === "CONFLICTING").length;
      const fleetNodes = (data.fleet && Array.isArray(data.fleet.nodes)) ? data.fleet.nodes : [];
      const wtInfo = fwNormalizeWorktrees(data.worktrees);
      const skills = Array.isArray(data.skills) ? data.skills : [];
      const collabInfo = fwNormalizeCollab(data);
      const collab = collabInfo.items;
      const collabCount = collabInfo.count;
      const heldPools = (tg.pools || []).filter((pl) => pl.state === "hold").length;

      const setN = (id, patch) => { liveNodeState[id] = patch; };

      // Named Orbis telemetry thresholds (no magic numbers)
      const ORBIS_RAM_CRIT_PCT = 90;
      const ORBIS_CLAUDE_WARN_PCT = 80;
      const ORBIS_CODEX_WARN_PCT = 85;
      const ORBIS_DISK_WARN_PCT = 90;

      // Core
      const ramPct = hw.ram && hw.ram.used_pct != null ? Math.round(hw.ram.used_pct) : null;
      const cpuPct = hw.cpu_pct != null ? Math.round(hw.cpu_pct) : null;
      const selfHubName = String((fleetNodes.find((fn) => fn && fn.is_self)?.host) || "Local Host");
      setN("fw-daemon", {
        label: selfHubName + " Hub",
        desc: "Live Personal Host (" + (hw.os_name || "Windows") + ") · RAM " + fmtPctOrUnknown(ramPct) + " · CPU " + fmtPctOrUnknown(cpuPct) + " · Uptime " + fmtDurShort(hw.uptime_s),
        loadText: ramPct != null ? (ramPct + "% RAM") : "UNKNOWN",
        latText: cpuPct != null ? (cpuPct + "% CPU") : "—",
        status: "LIVE",
        tone: ramPct != null && ramPct >= ORBIS_RAM_CRIT_PCT ? "crit" : "ok",
        colorKey: ramPct != null && ramPct >= ORBIS_RAM_CRIT_PCT ? "crit" : "gold",
        isUnknown: ramPct == null,
        isOff: false
      });

      // Inner providers
      const cLevel = String(claude.level || provs.level || "unknown").toUpperCase();
      setN("claude", {
        label: "Claude",
        desc: claude.ok ? ("Live 7d " + fmtPctOrUnknown(claude.weekly_pct) + " · 5h " + fmtPctOrUnknown(claude.session_pct) + " (resets " + fmtClockShort(
          claude.session_resets_at) + ") · Level " + cLevel) : ("Claude meter unavailable: " + (claude.error || "unknown")),
        loadText: claude.ok ? fmtPctOrUnknown(claude.weekly_pct) : "UNKNOWN",
        latText: claude.ok ? ("5h " + fmtPctOrUnknown(claude.session_pct)) : "? STALE",
        status: !claude.ok ? "UNKNOWN" : cLevel,
        tone: !claude.ok ? "unknown" : (cLevel === "STOP" ? "crit" : (claude.weekly_pct >= ORBIS_CLAUDE_WARN_PCT ? "warn" : "ok")),
        colorKey: !claude.ok ? "unknown" : (cLevel === "STOP" ? "crit" : (claude.weekly_pct >= ORBIS_CLAUDE_WARN_PCT ? "warn" : "accent")),
        isUnknown: !claude.ok,
        isOff: false
      });

      setN("codex", {
        label: "Codex",
        desc: codex.ok ? ("Live 7d " + fmtPctOrUnknown(codex.weekly_pct) + " · Plan " + (codex.plan_type || "live") + " · Resets " + fmtDateTimeShort(codex.weekly_resets_at)) : (
          "Codex meter unavailable: " + (codex.error || "unknown")),
        loadText: codex.ok ? fmtPctOrUnknown(codex.weekly_pct) : "UNKNOWN",
        latText: codex.ok ? (codex.plan_type || "7d") : "? STALE",
        status: !codex.ok ? "UNKNOWN" : "ACTIVE",
        tone: !codex.ok ? "unknown" : (codex.weekly_pct >= ORBIS_CODEX_WARN_PCT ? "warn" : "ok"),
        colorKey: !codex.ok ? "unknown" : (codex.weekly_pct >= ORBIS_CODEX_WARN_PCT ? "warn" : "ok"),
        isUnknown: !codex.ok,
        isOff: false
      });

      setN("gemini", {
        label: "Gemini",
        desc: gemini.ok ? ("Live Gemini quota " + fmtPctOrUnknown(gemini.weekly_pct)) : ("Gemini telemetry unverified (" + (gemini.error || "account_unverified") + "). Strict Unknown ≠ 0% enforced."),
        loadText: gemini.ok ? fmtPctOrUnknown(gemini.weekly_pct) : "UNKNOWN",
        latText: gemini.ok ? "LIVE" : "? UNVERIFIED",
        status: gemini.ok ? "ACTIVE" : "UNKNOWN",
        tone: gemini.ok ? "ok" : "unknown",
        colorKey: gemini.ok ? "info" : "unknown",
        isUnknown: !gemini.ok,
        isOff: false
      });

      const bUp = !!(svcs.bonsai && svcs.bonsai.up);
      setN("bonsai", {
        label: "Bonsai 27B",
        desc: bUp ? ("Local Bonsai server UP on 127.0.0.1:8089 (" + svcs.bonsai.latency_ms + "ms TCP).") : "Local Bonsai server (:8089) is currently stopped.",
        loadText: bUp ? "UP" : "OFF",
        latText: bUp ? (svcs.bonsai.latency_ms + "ms") : ":8089",
        status: bUp ? "ONLINE" : "OFFLINE",
        tone: bUp ? "ok" : "off",
        colorKey: bUp ? "violet" : "unknown",
        isUnknown: false,
        isOff: !bUp
      });

      // Mid control plane — Usage Daemon reflects daemon health strictly (Claude quota STOP stays on Claude node)
      const dUp = !!(svcs.usage_daemon && svcs.usage_daemon.up);
      const dPid = provs.daemon && provs.daemon.pid ? (" · PID " + provs.daemon.pid) : "";
      setN("pace", {
        label: "Usage Daemon",
        desc: dUp ? ("Usage ledger daemon online (age " + svcs.usage_daemon.age_s + "s" + dPid + ").") : "Usage daemon status.json stale or unavailable.",
        loadText: dUp ? "LIVE" : "OFF",
        latText: svcs.usage_daemon && svcs.usage_daemon.age_s != null ? (svcs.usage_daemon.age_s + "s") : "—",
        status: dUp ? "ONLINE" : "STALE",
        tone: dUp ? "ok" : "unknown",
        colorKey: dUp ? "ok" : "unknown",
        isUnknown: !dUp,
        isOff: false
      });

      const guards = guardModules(hooks), knownGuards = guards.length > 0, hooksOff = knownGuards && hooks.enabled === false;
      setN("hooks", {
        label: "FW Hooks",
        desc: guardSummary(hooks) + ". Enforcement unverified.",
        loadText: guardSummary(hooks),
        latText: "registration unknown",
        status: !knownGuards ? "UNKNOWN" : hooksOff ? "OFF" : !guards.some(m => m.enabled) ? "NONE SELECTED" : hooks.enabled === true ? "CONFIGURED ON" : "SETTINGS",
        tone: !knownGuards ? "unknown" : hooksOff ? "off" : "info",
        colorKey: knownGuards && !hooksOff ? "info" : "unknown",
        isUnknown: !knownGuards,
        isOff: hooksOff
      });

      const runLen = (gq.running || []).length;
      const qLen = (gq.queued || []).length;
      setN("gate-queue", {
        label: "CORE Gate",
        desc: runLen > 0
          ? ("Running PR #" + gq.running[0].pr + " (" + fmtDurShort(gq.running[0].elapsed_s) + ") · " + qLen + " queued.")
          : ("CORE gate idle · " + qLen + " queued · " + (gq.counts ? gq.counts.passed + " passed total." : "")),
        loadText: runLen + "r · " + qLen + "q",
        latText: runLen > 0 ? fmtDurShort(gq.running[0].elapsed_s) : "IDLE",
        status: runLen > 0 ? "RUNNING" : "IDLE",
        tone: runLen > 0 ? "info" : "ok",
        colorKey: "info",
        isUnknown: !gq.available,
        isOff: false
      });

      const t3Up = !!(svcs.t3_code && svcs.t3_code.up);
      setN("mcp-mesh", {
        label: "T3 Code :3773",
        desc: t3Up ? ("T3 Code local orchestrator bridge UP (" + svcs.t3_code.latency_ms + "ms TCP).") : "T3 Code port 3773 not responding.",
        loadText: t3Up ? "UP" : "OFF",
        latText: t3Up ? (svcs.t3_code.latency_ms + "ms") : ":3773",
        status: t3Up ? "ONLINE" : "OFFLINE",
        tone: t3Up ? "ok" : "off",
        colorKey: t3Up ? "info" : "unknown",
        isUnknown: false,
        isOff: !t3Up
      });

      setN("t3", t3AgentsReading());

      setN("rag", {
        label: "Open PRs",
        desc: prOk ? (prs.length + " open PRs · " + conflicts + " conflicting.") : "GitHub PR list unavailable.",
        loadText: prOk ? (prs.length + " PRs") : "UNKNOWN",
        latText: prOk ? (conflicts + " conf") : "—",
        status: !prOk ? "UNKNOWN" : (conflicts > 0 ? "CONFLICT" : "CLEAN"),
        tone: !prOk ? "unknown" : (conflicts > 0 ? "crit" : "ok"),
        colorKey: !prOk ? "unknown" : (conflicts > 0 ? "crit" : "info"),
        isUnknown: !prOk,
        isOff: false
      });

      setN("ledger", {
        label: "Team Gate",
        desc: tg.available ? ("Team gate " + (tg.enabled ? "enabled" : "disabled") + " · " + heldPools + " pools held of " + (tg.pools || []).length + ".") : "team_gate.json unavailable.",
        loadText: tg.available ? (heldPools + " held") : "UNKNOWN",
        latText: tg.available ? ((tg.pools || []).length + " pools") : "—",
        status: !tg.available ? "UNKNOWN" : (heldPools > 0 ? "HOLD" : "OPEN"),
        tone: !tg.available ? "unknown" : (heldPools > 0 ? "warn" : "ok"),
        colorKey: !tg.available ? "unknown" : (heldPools > 0 ? "warn" : "violet"),
        isUnknown: !tg.available,
        isOff: false
      });

      setN("memory-sync", {
        label: "Collab Log",
        desc: collabInfo.available
          ? ("Append-only collab.md · " + collabCount + " recent entries loaded.")
          : "Collab log unavailable from live snapshot.",
        loadText: collabInfo.available ? (collabCount + " entries") : "UNKNOWN",
        latText: collabInfo.available ? "LIVE" : "—",
        status: !collabInfo.available ? "UNKNOWN" : (collabCount > 0 ? "ACTIVE" : "EMPTY"),
        tone: collabInfo.available ? "ok" : "unknown",
        colorKey: collabInfo.available ? "ok" : "unknown",
        isUnknown: !collabInfo.available,
        isOff: false
      });

      // Outer shell: map real Tailscale peers + live local surfaces cleanly onto the 14 outer slots
      const outerIds = ["tauri", "cli", "mobile", "laptop", "workstation", "schedules", "agent-loops", "worktrees", "colab-gpu", "verify-runner", "watchdog", "skills", "plugins", "notify-bus"];
      const nonSelfPeers = fleetNodes.filter((fn) => !fn.is_self);

      // First 8 outer slots -> real Tailscale peers (up to 8) + attached remote task counts
      const remoteByHost = Object.create(null);
      (Array.isArray(data.remote_tasks) ? data.remote_tasks : []).forEach((rt) => {
        if (!rt || !rt.host) return;
        const k = String(rt.host).toLowerCase();
        if (!remoteByHost[k]) remoteByHost[k] = [];
        remoteByHost[k].push(rt);
      });
      const localHubLower = selfHubName.toLowerCase();
      (Array.isArray(gq.running) ? gq.running : []).forEach((gr) => {
        if (!gr || !gr.runner_host) return;
        const k = String(gr.runner_host).toLowerCase();
        if (k === localHubLower) return;
        if (!remoteByHost[k]) remoteByHost[k] = [];
        remoteByHost[k].push({ title: "CORE #" + gr.pr, provider: "gate", status: "running" });
      });

      const activeRemoteOuterIds = [];
      for (let i = 0; i < 8; i++) {
        const oid = outerIds[i];
        const peer = nonSelfPeers[i];
        if (peer) {
          const rTasks = remoteByHost[String(peer.host || "").toLowerCase()] || [];
          const hasTasks = rTasks.length > 0;
          if (hasTasks) activeRemoteOuterIds.push(oid);
          const taskNames = hasTasks ? (" · Active: " + rTasks.slice(0, 3).map((t) => t.title).join(", ")) : "";
          setN(oid, {
            label: String(peer.host || "peer").slice(0, 14) + (hasTasks ? (" (" + rTasks.length + ")") : ""),
            desc: "Tailnet peer (" + (peer.os || "OS?") + ") · IP " + (peer.ip || "—") + (peer.online ? " · Online now" : (" · Last seen " + fmtDateTimeShort(peer.last_seen))) + taskNames,
            loadText: hasTasks ? (rTasks.length + " ACTIVE") : (peer.online ? "ONLINE" : "OFFLINE"),
            latText: peer.ip || "tailnet",
            status: hasTasks ? "RUNNING" : (peer.online ? "ONLINE" : "OFFLINE"),
            tone: (hasTasks || peer.online) ? "ok" : "off",
            colorKey: hasTasks ? "accent" : (peer.online ? "ok" : "muted"),
            isUnknown: false,
            isOff: !peer.online && !hasTasks
          });
        } else {
          setN(oid, {
            label: "Spare Slot " + (i + 1),
            desc: "No additional Tailscale peer in this slot.",
            loadText: "—",
            latText: "—",
            status: "IDLE",
            tone: "off",
            colorKey: "muted",
            isUnknown: false,
            isOff: true
          });
        }
      }

      // Remaining 6 outer slots -> real local subsystems
      const diskPct = hw.disk_c && hw.disk_c.used_pct != null ? Math.round(hw.disk_c.used_pct) : null;
      setN("colab-gpu", {
        label: "Disk C:",
        desc: hw.disk_c ? (hw.disk_c.free_gb + " GB free of " + hw.disk_c.total_gb + " GB (" + hw.disk_c.used_pct + "% used).") : "Disk C: unknown.",
        loadText: diskPct != null ? (diskPct + "%") : "UNKNOWN",
        latText: hw.disk_c ? (hw.disk_c.free_gb + "G free") : "—",
        status: diskPct != null && diskPct >= ORBIS_DISK_WARN_PCT ? "HIGH" : "OK",
        tone: diskPct != null && diskPct >= ORBIS_DISK_WARN_PCT ? "warn" : "ok",
        colorKey: diskPct != null && diskPct >= ORBIS_DISK_WARN_PCT ? "warn" : "ok",
        isUnknown: diskPct == null,
        isOff: false
      });
      const wtLabel = worktreeCountLabel(wtInfo);
      setN("verify-runner", {
        label: "Worktrees",
        desc: wtInfo.unavailable ? "Worktree scan unavailable." : wtLabel + " active worktree directories.",
        loadText: wtLabel + " wt",
        latText: "worktrees",
        status: wtInfo.unavailable ? "UNKNOWN" : wtInfo.partial ? "PARTIAL" : wtInfo.total ? "ACTIVE" : "IDLE",
        tone: wtInfo.unavailable ? "muted" : wtInfo.partial ? "warn" : "ok",
        colorKey: wtInfo.unavailable ? "muted" : wtInfo.partial ? "warn" : "info",
        isUnknown: wtInfo.unavailable,
        isOff: false
      });
      setN("watchdog", {
        label: "Ollama :11434",
        desc: svcs.ollama && svcs.ollama.up ? ("Ollama local runtime UP (" + svcs.ollama.latency_ms + "ms).") : "Ollama (:11434) not running.",
        loadText: svcs.ollama && svcs.ollama.up ? "UP" : "OFF",
        latText: ":11434",
        status: svcs.ollama && svcs.ollama.up ? "ONLINE" : "OFFLINE",
        tone: svcs.ollama && svcs.ollama.up ? "ok" : "off",
        colorKey: svcs.ollama && svcs.ollama.up ? "ok" : "muted",
        isUnknown: false,
        isOff: !(svcs.ollama && svcs.ollama.up)
      });
      setN("skills", {
        label: "Skills (" + skills.length + ")",
        desc: skills.length + " installed local skills across providers.",
        loadText: skills.length + " skills",
        latText: "LOCAL",
        status: "READY",
        tone: "ok",
        colorKey: "ok",
        isUnknown: false,
        isOff: false
      });
      const hasAuditLog = Array.isArray(data.audit_log);
      const auditArr = hasAuditLog ? data.audit_log : [];
      setN("plugins", {
        label: "Audit Log",
        desc: hasAuditLog
          ? (auditArr.length + " recent gate/breaker events from run-log.jsonl.")
          : "Audit log telemetry unavailable from live snapshot.",
        loadText: hasAuditLog ? (auditArr.length + " ev") : "UNKNOWN",
        latText: hasAuditLog ? "jsonl" : "—",
        status: hasAuditLog ? "LIVE" : "UNKNOWN",
        tone: hasAuditLog ? "ok" : "unknown",
        colorKey: hasAuditLog ? "violet" : "unknown",
        isUnknown: !hasAuditLog,
        isOff: false
      });
      setN("notify-bus", {
        label: "Tailnet :8444",
        desc: "Private Tailscale HTTPS Serve proxy forwarding :8444 → 127.0.0.1:39180 (native Rust fw-daemon).",
        loadText: "LIVE",
        latText: "TLS",
        status: "ONLINE",
        tone: "ok",
        colorKey: "accent",
        isUnknown: false,
        isOff: false
      });

      // Ring 04 — Active Projects (hydrated strictly from real configured projects; never fake samples)
      const ORBIT_PROJECT_SLOT_IDS = ["proj-web-app", "proj-orbis", "proj-api-svc", "proj-docs-ops"];
      const ORBIT_PROJECT_SLOT_COLORS = ["accent", "gold", "info", "violet"];
      const realProjects = (
        Array.isArray(data && data.projects) && data.projects.length
          ? data.projects
          : (window.FW_PROJECTS_API && typeof window.FW_PROJECTS_API.list === "function"
              ? window.FW_PROJECTS_API.list()
              : [])
      ).filter((p) => p && typeof p === "object" && p.name);
      for (let i = 0; i < ORBIT_PROJECT_SLOT_IDS.length; i++) {
        const slotId = ORBIT_PROJECT_SLOT_IDS[i];
        const colorKey = ORBIT_PROJECT_SLOT_COLORS[i];
        const proj = realProjects[i];
        if (proj) {
          const prio = proj.priority != null ? ("P" + proj.priority) : "LIVE";
          const st = String(proj.status || "active").toUpperCase();
          setN(slotId, {
            label: String(proj.name).slice(0, 28),
            desc: String(proj.goal || proj.repoTag || "Configured Orbis project."),
            loadText: prio,
            latText: st,
            status: st,
            tone: st === "PAUSED" ? "warn" : "ok",
            colorKey,
            isUnknown: false,
            isOff: false
          });
        } else {
          setN(slotId, {
            label: "Open Slot " + (i + 1),
            desc: "No project configured in this slot. Add a project in Projects.",
            loadText: "—",
            latText: "—",
            status: "UNASSIGNED",
            tone: "muted",
            colorKey: "muted",
            isUnknown: false,
            isOff: true
          });
        }
      }

      // REAL LIVE firing: strictly active agents, active prompt runs, running gate jobs, and active remote tasks
      computeSustainedFiringFromRuntime(data);
      // Transient firing only when a real reading genuinely changes between polls
      noteLiveChange("pace", provs.updated_at || null, "Usage ledger updated");
      noteLiveChange("claude", claude.ok ? (claude.session_pct + "|" + claude.weekly_pct) : null, "Claude quota reading updated");
      noteLiveChange("codex", codex.ok ? String(codex.weekly_pct) : null, "Codex quota reading updated");
      noteLiveChange("gate-queue", gq.available ? (runLen + "|" + qLen + "|" + ((gq.running && gq.running[0] && gq.running[0].pr) || "")) : null, "CORE Gate queue changed");
      const collabKey = (entry) => (entry && typeof entry === "object")
        ? [entry.timestamp, entry.agent, entry.type, entry.summary || entry.line || entry.message].filter(Boolean).join("|")
        : String(entry || "");
      noteLiveChange("memory-sync", collabInfo.available ? (collabCount + "|" + collabKey(collab[0]) + "|" + collabKey(collab[collab.length - 1])) : null, "Collab log updated");
      noteLiveChange("plugins", hasAuditLog ? (auditArr.length + "|" + ((auditArr[0] && auditArr[0].ts) || "")) : null, "Audit log event");
      noteLiveChange("rag", prOk ? prs.map((x) => x.number + ":" + x.mergeable).join(",") : null, "Open PR state updated");
      noteLiveChange("ledger", tg.available ? String(heldPools) : null, "Team gate state updated");
      for (let i = 0; i < 8; i++) {
        const peer = nonSelfPeers[i];
        noteLiveChange(outerIds[i], peer ? (peer.host + "|" + peer.online + "|" + peer.last_seen) : null, peer ? ("Peer " + peer.host + " status changed") : "");
      }

      // Update node labels/descriptions in place so 3D HTML labels + inspector reflect real names!
      for (let i = 0; i < nodes.length; i++) {
        const n = nodes[i];
        const st = liveNodeState[n.id];
        if (st) {
          if (st.label) n.label = st.label;
          if (st.desc) n.desc = st.desc;
          if (n.labelTextEl) n.labelTextEl.textContent = n.label;
        }
      }

      // Compute real KPIs strictly from /v1/live (missing data stays null / em dash, never coerced to 0)
      const pctOrDash = (v) => (v == null || v === "" || typeof v === "boolean" || !isFinite(Number(v)))
        ? "\u2014" : (Number(v).toFixed(1).replace(/\.0$/, "") + "%");
      const claudeWeekly = claude.ok ? pctOrDash(claude.weekly_pct) : "\u2014";
      const codexWeekly = codex.ok ? pctOrDash(codex.weekly_pct) : "\u2014";
      const aa = data.active_agents || {};
      const t3a = aa.t3 || {};
      const subRunning = (window.__fwOrchSubagents && typeof window.__fwOrchSubagents.runningCount === "number")
        ? window.__fwOrchSubagents.runningCount : 0;
      const t3Running = typeof t3a.running_runs === "number" ? t3a.running_runs : 0;
      const promptRunning = window.__fwWorkingTurns ? window.__fwWorkingTurns.size : (window.__fwOrchPromptActive ? 1 : 0);
      const realActiveStreams = (gq.available || typeof t3a.running_runs === "number" || subRunning > 0 || promptRunning > 0)
        ? (runLen + Math.max(t3Running, subRunning, promptRunning) + activeRemoteOuterIds.length)
        : null;
      const hooksSummary = guardSummary(hooks);
      liveOrbitKpis = {
        hasLiveData: true,
        quotaText: claudeWeekly + " / " + codexWeekly,
        quotaTone: cLevel === "STOP" ? "is-crit" : (claude.ok ? "is-ok" : "is-unknown"),
        hookText: gq.available ? (runLen + "r · " + qLen + "q") : null,
        hookTone: runLen > 0 ? "is-ok" : "",
        flowText: (ramPct != null || cpuPct != null)
          ? ((ramPct != null ? ramPct + "%" : "—") + " / " + (cpuPct != null ? cpuPct + "%" : "—"))
          : null,
        activeStreams: realActiveStreams,
        hooksSummary,
        badgeText: cLevel === "STOP"
          ? ("STOP · CLAUDE " + claudeWeekly)
          : ("LIVE · CLAUDE " + claudeWeekly + " · CODEX " + codexWeekly),
        badgeTone: cLevel === "STOP" ? "is-crit" : (!gemini.ok ? "is-unknown" : "")
      };

      renderLiveTelemetryFeed();

      // Sync optional dynamic Active Thread nodes (OFF by default)
      syncThreadNodes(data);

      updateAllUI();
      updateOrbitLauncherSummary();
      syncSceneStyles();
      if (oState.isActive && !oState.webglActive && dom.svgFallback.classList.contains("is-visible")) {
        renderSvgFallback();
      }
      if (oState.isActive && oState.webglActive) requestRenderOnce();
    }

    function getReachableEnabledSet() {
      const hub = nodeMap["fw-daemon"];
      const seen = new Set();
      if (!hub || !hub.enabled) return seen;
      const q = [hub.id];
      seen.add(hub.id);
      while (q.length > 0) {
        const cur = nodeMap[q.shift()];
        if (!cur || !Array.isArray(cur.neighbors)) continue;
        for (let i = 0; i < cur.neighbors.length; i++) {
          const nbId = cur.neighbors[i];
          if (seen.has(nbId)) continue;
          const nb = nodeMap[nbId];
          if (nb && nb.enabled) {
            seen.add(nbId);
            q.push(nbId);
          }
        }
      }
      return seen;
    }

