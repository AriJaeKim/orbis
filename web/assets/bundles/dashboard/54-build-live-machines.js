  function buildLiveMachines(data) {
    const nodes = (data && data.fleet && Array.isArray(data.fleet.nodes)) ? data.fleet.nodes : [];
    const hw = (data && data.hardware) || {};
    const gq = (data && data.gate_queue) || {};
    const gqAvailable = Boolean(data && data.gate_queue) && gq.available !== false;
    const svcs = (data && data.services) || {};

    return nodes.map((n, idx) => {
      const isSelf = !!n.is_self;
      const status = n.online ? "ONLINE" : "OFFLINE";
      if (isSelf) {
        const ramStr = hw.ram && hw.ram.total_gb != null
          ? (hw.ram.used_gb + " / " + hw.ram.total_gb + " GB (" + hw.ram.used_pct + "%) · Commit " + hw.ram.commit_pct + "%")
          : "Unknown";
        const cpuStr = (hw.cpu_cores ? hw.cpu_cores + " Cores · " : "") + (hw.cpu_pct != null ? hw.cpu_pct + "%" : "Unknown");
        const diskStr = hw.disk_c && hw.disk_c.total_gb != null
          ? (hw.disk_c.free_gb + " GB free · " + hw.disk_c.used_gb + " / " + hw.disk_c.total_gb + " GB (" + hw.disk_c.used_pct + "%)")
          : "Unknown";
        const svcStr = [
          "T3 Code " + (svcs.t3_code && svcs.t3_code.up ? ("UP " + svcs.t3_code.latency_ms + "ms") : "OFF"),
          "Bonsai " + (svcs.bonsai && svcs.bonsai.up ? ("UP " + svcs.bonsai.latency_ms + "ms") : "OFF")
        ].join(" · ");
        const jobStr = !gqAvailable
          ? "CORE Gate unavailable (Unknown)"
          : ((gq.running || []).length > 0
            ? ("CORE Gate PR #" + gq.running[0].pr + " (" + fmtDurShort(gq.running[0].elapsed_s) + ") + " + (gq.queued || []).length + " queued")
            : ("CORE Gate idle · " + (gq.queued || []).length + " queued"));
        return {
          id: "ts-self-" + idx,
          name: n.host || "Local Host",
          simpleName: (n.host || "This PC") + " (This Host)",
          role: "Primary Host · " + (n.ip || "local") + (n.dns ? " · " + n.dns : ""),
          status: status,
          load: "RAM " + fmtPctOrUnknown(hw.ram && hw.ram.used_pct) + " · CPU " + fmtPctOrUnknown(hw.cpu_pct),
          isSelf: true,
          sys: {
            cpu: cpuStr,
            ram: ramStr,
            disk: diskStr,
            gpu: window.fwGpuMemoryText(hw.gpu),
            os: hw.os_name || n.os || "Windows",
            uptime: hw.uptime_s != null ? fmtDurShort(hw.uptime_s) : "Unknown",
            jobs: jobStr + " · " + svcStr
          }
        };
      }
      return {
        id: "ts-peer-" + idx,
        name: n.host || ("peer-" + idx),
        simpleName: n.host || ("Peer " + idx),
        role: "Tailnet Peer · " + (n.os || "unknown OS") + " · " + (n.ip || "no IP"),
        status: status,
        load: n.online ? ("Online · " + (n.ip || "tailnet")) : ("Offline · Last seen " + fmtDateTimeShort(n.last_seen)),
        isSelf: false,
        sys: {
          cpu: "Remote peer (no local CPU probe)",
          ram: "Remote peer (no local RAM probe)",
          disk: "Tailscale DNS: " + (n.dns || "—"),
          gpu: "Tailscale IP: " + (n.ip || "—"),
          os: n.os || "Unknown",
          uptime: n.online ? "Online now" : ("Last seen " + fmtDateTimeShort(n.last_seen)),
          jobs: n.online ? "Reachable over Tailscale mesh" : "Currently offline on tailnet"
        }
      };
    });
  }

  function renderTeamGatePoolsMarkup(tg) {
    if (!tg || !tg.available) {
      return '<div class="live-empty-note">team_gate.json unavailable</div>';
    }
    const pools = Array.isArray(tg.pools) ? tg.pools : [];
    const toggles = tg.toggles || {};
    const toggleChips = Object.keys(toggles).map((k) =>
      '<span class="tag ' + (toggles[k] ? "ok" : "") + ' mono">' + escapeHtml(k) + ': ' + (toggles[k] ? "ON" : "OFF") + '</span>'
    ).join(" ");
    const poolCards = pools.length > 0
      ? '<div class="live-team-gate-grid">' + pools.map((pl) => {
          const isHold = pl.state === "hold";
          const pctStr = pl.usage_percent != null ? (Number(pl.usage_percent).toFixed(1) + "%") : "Unknown";
          const gapStr = pl.gap_pts != null ? ((Number(pl.gap_pts) >= 0 ? "+" : "") + Number(pl.gap_pts).toFixed(1) + " pts") : "—";
          return '<div class="live-pool-card">' +
            '<div class="live-pool-top">' +
              '<span class="live-pool-name">' + escapeHtml(pl.name) + '</span>' +
              '<span class="tag ' + (isHold ? "danger" : "ok") + ' mono">' + escapeHtml(String(pl.state || "unknown").toUpperCase()) + '</span>' +
            '</div>' +
            '<div class="live-pool-sub mono">Usage ' + escapeHtml(pctStr) + ' · Gap ' + escapeHtml(gapStr) + '</div>' +
            '<div class="live-pool-sub">' + escapeHtml(pl.reason || "—") + (pl.latched ? " · LATCHED" : "") + '</div>' +
          '</div>';
        }).join("") + '</div>'
      : '<div class="live-empty-note">No team gate pools configured.</div>';
    return '<div style="display:flex;flex-wrap:wrap;gap:5px;margin-bottom:8px;">' + toggleChips + '</div>' + poolCards;
  }

  function renderLiveOverviewStream(data) {
    const snapshot = data?.open_prs;
    const { visible: prs, conflicts, label, conflictLabel, summary: activity } = openPrView(snapshot);
    const prOk = snapshot?.ok === true && Array.isArray(snapshot.items) &&
      (snapshot.count === undefined || snapshot.count === snapshot.items.length);
    const summary = prOk ? snapshot.items.length + (snapshot.items.length === 1 ? " open PR · " : " open PRs · ") + activity : "Unknown";
    const gq = data?.gate_queue || {}, hw = data?.hardware || {};
    const running = Array.isArray(gq.running) ? gq.running : [];
    const queued = Array.isArray(gq.queued) ? gq.queued : [];
    const count = prOk ? conflicts.length : 0;
    if ($("openPrsMinSummary")) $("openPrsMinSummary").textContent = summary;
    if ($("openPrsLed")) $("openPrsLed").className = "led " + (count ? "danger" : (prOk ? "ok" : "amber"));
    if ($("ragQueryText")) $("ragQueryText").textContent = prOk ? "Connected Repo · " + summary : "Open PRs unavailable";
    if ($("ragLatencyTag")) {
      $("ragLatencyTag").textContent = count ? count + " CONFLICT" : (prOk ? "LIVE" : "WAIT");
      $("ragLatencyTag").className = "tag " + (count ? "danger" : "ok");
    }
    if ($("ragStage1Stat")) $("ragStage1Stat").textContent = prOk ? label : "Unknown";
    if ($("ragStage2Stat")) $("ragStage2Stat").textContent = prOk ? conflictLabel : "Unknown";

    const list = $("ragChunksList");
    if (list && !$("workOpenPrsList")) {
      list.innerHTML = "";
      if (!prOk) {
        list.innerHTML = '<div class="live-empty-note">Fetching open PRs from GitHub…</div>';
      } else if (prs.length === 0) {
        list.innerHTML = '<div class="live-empty-note">No open PRs with activity in the last 24 hours.</div>';
      } else {
        const runningPrs = new Set(running.map(r => String(r.pr)));
        const queuedPrs = new Set(queued.map(q => String(q.pr)));
        prs.slice(0, Math.max(count, 6)).forEach(pr => {
          const m = String(pr.mergeable || "UNKNOWN").toUpperCase(), key = String(pr.number);
          const gateLbl = m === "CONFLICTING" ? m : runningPrs.has(key) ? "CORE RUN" : queuedPrs.has(key) ? "QUEUED" : pr.isDraft ? "DRAFT" : m;
          const row = document.createElement("div");
          row.className = "rag-chunk";
          const prHref = escapeHtml(safeHttpUrl(pr.url));
          row.innerHTML =
            '<span class="rag-chunk-path"><a class="live-pr-link" href="' + prHref +
            '" target="_blank" rel="noopener noreferrer">#' + escapeHtml(pr.number) + ' ' + escapeHtml(pr.title || "") + '</a></span>' +
            '<span class="rag-chunk-meta"><span>' + escapeHtml(pr.head_short || "—") + '</span><span class="rag-score">' + escapeHtml(gateLbl) + '</span></span>';
          list.appendChild(row);
        });
      }
    }
    // 2. CORE Gate Queue panel (independent from Open PRs)
    const gqAvailable = Boolean(data?.gate_queue) && gq.available !== false;
    const queueActive = gqAvailable && (running.length > 0 || queued.length > 0);
    if ($("gateQueueLed")) {
      $("gateQueueLed").className = "led " + (!gqAvailable ? "amber" : (running.length > 0 ? "accent" : (queued.length > 0 ? "amber" : "ok")));
    }
    if ($("gateQueueMinSummary")) {
      $("gateQueueMinSummary").textContent = gqAvailable ? (running.length + " running · " + queued.length + " queued") : "Unavailable";
    }
    if ($("overviewQueueTag")) {
      $("overviewQueueTag").textContent = !gqAvailable
        ? "UNAVAILABLE"
        : (running.length > 0 ? ("RUNNING (" + running.length + ")") : (queued.length > 0 ? ("QUEUED (" + queued.length + ")") : "IDLE"));
      $("overviewQueueTag").className = "tag mono " + (!gqAvailable ? "amber" : (running.length > 0 ? "accent" : (queued.length > 0 ? "amber" : "ok")));
    }
    if ($("ragStage3Stat")) {
      $("ragStage3Stat").textContent = gqAvailable ? (running.length + " run · " + queued.length + " q") : "Unknown";
    }
    if ($("overviewQueueSummaryText")) {
      $("overviewQueueSummaryText").textContent = !gqAvailable
        ? "CORE gate queue unavailable (Unknown ≠ 0)"
        : (queueActive
          ? ("CORE runner active · " + running.length + " running, " + queued.length + " queued")
          : "CORE gate queue is idle (0 running, 0 queued)");
    }

    const qHost = $("overviewQueueList");
    if (qHost && !document.getElementById?.("workCoreQueueList")) {
      qHost.innerHTML = "";
      if (!gqAvailable) {
        qHost.innerHTML = '<div class="live-empty-note">CORE gate queue unavailable.</div>';
      } else if (!queueActive) {
        qHost.innerHTML = '<div class="live-empty-note">CORE gate queue is idle (0 running, 0 queued).</div>';
      } else {
        running.forEach((r) => {
          const elap = r.elapsed_s != null ? (Math.floor(r.elapsed_s / 60) + "m" + String(r.elapsed_s % 60).padStart(2, "0") + "s") : "running";
          const row = document.createElement("div");
          row.className = "rag-chunk";
          row.innerHTML =
            '<span class="rag-chunk-path">PR #' + escapeHtml(r.pr != null ? r.pr : "—") + ' · ' + escapeHtml(r.slot || "core") + '</span>' +
            '<span class="rag-chunk-meta"><span>' + escapeHtml(r.head_short || "—") + '</span><span class="rag-score">RUN ' + escapeHtml(elap) + '</span></span>';
          qHost.appendChild(row);
        });
        queued.slice(0, 6).forEach((q, idx) => {
          const row = document.createElement("div");
          row.className = "rag-chunk";
          row.innerHTML =
            '<span class="rag-chunk-path">#' + (idx + 1) + ' PR #' + escapeHtml(q.pr != null ? q.pr : "—") + ' · ' + escapeHtml(q.slot || "core") + '</span>' +
            '<span class="rag-chunk-meta"><span>' + escapeHtml(q.head_short || "—") + '</span><span class="rag-score">QUEUED</span></span>';
          qHost.appendChild(row);
        });
      }
    }

    // Bottom bar reflects real Disk C: & RAM utilization
    const ramPct = hw.ram && hw.ram.used_pct != null ? Number(hw.ram.used_pct) : 0;
    const diskPct = hw.disk_c && hw.disk_c.used_pct != null ? Number(hw.disk_c.used_pct) : 0;
    if ($("ragBarSeg")) $("ragBarSeg").style.width = Math.max(2, Math.min(100, ramPct)) + "%";
    if ($("ragTokenSummary")) {
      $("ragTokenSummary").textContent = (hw.ram ? ("RAM " + hw.ram.used_gb + "/" + hw.ram.total_gb + " GB (" + ramPct + "%)") : "RAM Unknown") +
        (hw.disk_c ? (" · Disk C: " + hw.disk_c.free_gb + " GB free (" + diskPct + "%)") : "");
    }

    // 3. Backlog panel (100% real data from /v1/live -> backlog)
    const bl = (data && data.backlog && typeof data.backlog === "object") ? data.backlog : {};
    const stagedBranches = Array.isArray(bl.staged_branches) ? bl.staged_branches : [];
    const queueItems = Array.isArray(bl.queue_items) ? bl.queue_items : [];
    // /v1/live caps the item preview and sends null for unmeasured staged branches.
    const countOf = (value, rows) => Number.isSafeInteger(value) && value >= rows.length
      ? value : rows.length || "Unknown";
    const staged = countOf(bl.staged_count, stagedBranches);
    const queuedItems = countOf(bl.queue_count, queueItems);
    const backlogSummary = staged + " staged · " + queuedItems + " queued";
    if ($("backlogCountTag")) {
      $("backlogCountTag").textContent = queuedItems + " queued";
      $("backlogCountTag").className = "tag mono " + (queuedItems === 0 ? "ok" : "amber");
    }
    if ($("backlogMinSummary")) $("backlogMinSummary").textContent = backlogSummary;
    if ($("backlogLed")) $("backlogLed").className = "led " + (staged === 0 && queuedItems === 0 ? "ok" : "amber");
    if ($("backlogSummaryText")) $("backlogSummaryText").textContent = "Backlog · " + backlogSummary;
    if ($("backlogBranchesLabel")) $("backlogBranchesLabel").textContent = "Staged Local Branches (" + staged + ")";
    if ($("backlogQueueLabel")) $("backlogQueueLabel").textContent = "Queued To-Do Items (" + queuedItems + ")";

    const brHost = $("backlogBranchesList");
    if (brHost) {
      brHost.innerHTML = "";
      if (stagedBranches.length === 0) {
        brHost.innerHTML = '<div class="live-empty-note">' + (staged === 0 ? "No staged local branches." : "Branch details unavailable.") + '</div>';
      } else {
        stagedBranches.slice(0, 8).forEach((br) => {
          const row = document.createElement("div");
          row.className = "backlog-row";
          row.innerHTML =
            '<div class="backlog-row-main">' +
              '<div class="backlog-branch-name" title="' + escapeHtml(br.name || "") + '">' + escapeHtml(br.name || "") + '</div>' +
              '<div class="backlog-subject" title="' + escapeHtml(br.subject || "") + '">' + escapeHtml(br.subject || "—") + '</div>' +
            '</div>' +
            '<div class="backlog-row-meta">' +
              '<span>' + escapeHtml(br.sha || "—") + '</span>' +
              '<span class="backlog-pill is-ahead">+' + escapeHtml(br.ahead != null ? br.ahead : 0) + '</span>' +
            '</div>';
          brHost.appendChild(row);
        });
      }
    }

    const blQHost = $("backlogQueueList");
    if (blQHost) {
      blQHost.innerHTML = "";
      if (queueItems.length === 0) {
        blQHost.innerHTML = '<div class="live-empty-note">' + (queuedItems === 0 ? "No queued items." : "Queue details unavailable.") + '</div>';
      } else {
        queueItems.slice(0, 8).forEach((item) => {
          const row = document.createElement("div");
          row.className = "backlog-row";
          row.innerHTML =
            '<div class="backlog-row-main">' +
              '<div class="backlog-subject" style="color:var(--ink);font-weight:500;" title="' + escapeHtml(item.title || "") + '">' + escapeHtml(item.title || "") + '</div>' +
            '</div>' +
            '<div class="backlog-row-meta">' +
              (item.tag ? '<span class="backlog-pill is-tag">' + escapeHtml(item.tag) + '</span>' : '') +
              '<span class="backlog-pill">' + escapeHtml(item.status || "To-Do") + '</span>' +
            '</div>';
          blQHost.appendChild(row);
        });
      }
    }
  }

  function applySwimlaneZoom(nextZoom) {
    swimlaneZoom = Math.max(1.0, Math.min(2.6, Math.round(nextZoom * 100) / 100));
    const board = $("liveSwimlaneBoard");
    if (board) {
      board.style.minWidth = Math.round(680 * swimlaneZoom) + "px";
    }
    if ($("swimlaneZoomVal")) {
      $("swimlaneZoomVal").textContent = Math.round(swimlaneZoom * 100) + "%";
    }
    saveLivePrefs();
  }

  function classifySwimlaneProject(text) {
    const s = String(text || "");
    if (/\b(web-app|api-service|integration|plugin|worker|webhook)\b/i.test(s)) {
      return "Apps & Services";
    }
    if (/\b(mobile|pwa|phone|android|ios|apk|tailscale-pwa)\b/i.test(s)) {
      return "Mobile / PWA";
    }
    if (/\((desktop|ui|gui|electron|tauri|frontend|renderer|tray)\)|\b(desktop|tray|orbit|swimlane|timeline|composer|panel|slice\s*\d+)\b/i.test(s)) {
      return "Desktop UI";
    }
    return "Daemon & Core";
  }

  function inferSwimlaneChip(text, statusHint) {
    if (statusHint === "conflict") return { label: "Conflict", cls: "is-fail" };
    if (statusHint === "core_run" || statusHint === "core_queue" || statusHint === "core_done") {
      return { label: "CORE", cls: "is-core" };
    }
    const s = String(text || "");
    if (/\b(gemini|agy|antigravity)\b/i.test(s)) return { label: "Gemini", cls: "is-gemini" };
    if (/\b(codex|t3|fw-daemon|daemon|compactor|sse)\b/i.test(s)) return { label: "Codex", cls: "is-codex" };
    if (/\b(claude|desktop|hook|orbit|slice|timeline|work queue)\b/i.test(s)) return { label: "Claude", cls: "is-claude" };
    return { label: "CORE", cls: "is-core" };
  }

  function shortSwimlanePrTitle(title) {
    return String(title || "")
      .replace(/^(feat|fix|perf|chore|docs|refactor|test)(\([^)]+\))?:\s*/i, "")
      .replace(/^add\s+/i, "")
      .trim();
  }

