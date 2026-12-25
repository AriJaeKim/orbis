(() => {
  "use strict";

  /* ═════════ 1. Dynamic Per-Visualizer ? Guide ═════════ */
  const GUIDE_COPY = {
    graph: {
      title: "Obsidian Graph Guide",
      sub: "Live node relationships, orbits, gestures, and label priority.",
      sections: [
        {
          head: "Obsidian Graph Controls",
          led: "accent",
          items: [
            ["Nodes & Orbits", "Connected agents, providers, gates, and repos cluster by live activity. Brighter nodes have active runs or fresh heartbeats."],
            ["Drag / Pinch / Tap", "Drag to pan or reposition nodes; pinch or scroll to zoom; tap any node to inspect live metrics and highlight its direct neighbors."],
            ["Label Priority", "Active and hovered nodes keep crisp readable labels while distant idle labels dim automatically to prevent collisions."],
            ["Real Telemetry", "Edges light up only from real /v1/live activity — unknown values stay unknown, never coerced to 0."]
          ]
        }
      ]
    },
    pulse: {
      title: "Pulse Spectrum Guide",
      sub: "Live cadence, burn-rate, and throughput waveforms.",
      sections: [
        {
          head: "Reading the Pulse Spectrum",
          led: "accent",
          items: [
            ["Waveforms", "Each band streams live provider cadence, gate throughput, and agent heartbeats over time."],
            ["Spike Reading", "Sharp upward spikes mark active tool bursts, CORE gate verifications, or parallel subagent dispatches."],
            ["Pace Bands", "Watch provider headroom lines against your 5-hour reserve and weekly pace cap — amber/coral bands signal throttling or hold states."],
            ["Reduced Motion", "Respects system prefers-reduced-motion by rendering a clean static snapshot instead of continuous animation."]
          ]
        }
      ]
    },
    charts: {
      title: "Graph Charts Guide",
      sub: "Trend series, quota pacing curves, and comparison bars.",
      sections: [
        {
          head: "Understanding Graph Charts",
          led: "ok",
          items: [
            ["Trend Series", "Tracks token economics, cache efficiency, and merged throughput across recent windows."],
            ["Quota Pacing Curves", "Compares 5-hour session usage and 7-day weekly burn against target pace so you spot headroom early."],
            ["Comparison Bars", "Side-by-side provider and repo breakdowns show where compute and gate time are concentrated."],
            ["Honest Unknowns", "Missing or stale provider readings are shown as Unknown rather than plotted as fake zeros."]
          ]
        }
      ]
    },
    rag: {
      title: "RAG Server Visualizer Guide",
      sub: "4-stage retrieval pipeline: Query → Vector Embed → Semantic Cluster Map → Context Window.",
      sections: [
        {
          head: "4-Stage Retrieval Flow",
          led: "accent",
          items: [
            ["1. Query", "Click any preset chip or type a custom query to run a real FTS5 top-K lookup against the local RAG index."],
            ["2. Vector Embed", "Visualizes the query's semantic feature signature and extracts matched key terms."],
            ["3. Semantic Cluster Map", "Glowing dot constellation grouped by indexed repo/source. Similarity rays and rings highlight the exact Top-K hits; click a cluster to focus it."],
            ["4. Context Window Meter", "Shows estimated token savings of retrieving Top-K chunks vs. loading entire files. Full file inventory lives under Fleet → RAG & Stores."]
          ]
        }
      ]
    },
    flow: {
      title: "PM Flow Chart Guide",
      sub: "Animated PM pipeline swimlanes, critical path, bottlenecks, and stage inspection.",
      sections: [
        {
          head: "PM Pipeline Swimlanes",
          led: "ok",
          items: [
            ["5 Stages", "Tracks live work across Queue → In Progress → Review → CORE Gate → Merged / Shipped using real /v1/live data."],
            ["Animated Flow Pulses", "Glowing directional particles along cubic Bezier connectors show active work moving downstream (paused when prefers-reduced-motion is enabled)."],
            ["Bottlenecks & Holds", "Stages with a Team Gate hold, failed check, or deep queue highlight in amber/coral with a warning badge."],
            ["Click-to-Inspect & Zoom", "Click any stage card to inspect its live PRs, worktrees, or gate jobs below; use − / + / Fit to zoom cleanly without label collisions."]
          ]
        }
      ]
    }
  };

  let origGuideSnapshot = null;
  function detectActiveVizMode() {
    const mount = document.getElementById("fwxVizMount");
    if (mount && mount.dataset && mount.dataset.mode) return mount.dataset.mode;
    const wrap = document.getElementById("orb-stage-wrap");
    if (wrap && wrap.classList.contains("is-flowchart")) return "flow";
    return "orbit";
  }

  function renderDynamicGuide() {
    const titleEl = document.getElementById("orbGuideTitle");
    const bodyEl = document.getElementById("orbGuideBody");
    const bd = document.getElementById("orbGuideBackdrop");
    if (!titleEl || !bodyEl || !bd) return;
    const subEl = bd.querySelector(".sheet-head .setting-desc");
    const tabsEl = bd.querySelector(".orb-guide-tabs");

    if (!origGuideSnapshot) {
      origGuideSnapshot = {
        title: titleEl.textContent,
        sub: subEl ? subEl.textContent : "",
        bodyNodes: Array.from(bodyEl.childNodes).map((n) => n.cloneNode(true))
      };
    }

    const mode = detectActiveVizMode();
    const spec = GUIDE_COPY[mode];
    if (!spec) {
      titleEl.textContent = origGuideSnapshot.title;
      if (subEl) subEl.textContent = origGuideSnapshot.sub;
      if (tabsEl) tabsEl.hidden = false;
      bodyEl.textContent = "";
      origGuideSnapshot.bodyNodes.forEach((n) => bodyEl.appendChild(n.cloneNode(true)));
      return;
    }

    titleEl.textContent = spec.title;
    if (subEl) subEl.textContent = spec.sub;
    if (tabsEl) tabsEl.hidden = true;
    bodyEl.textContent = "";

    spec.sections.forEach((sec) => {
      const head = document.createElement("div");
      head.className = "orb-guide-section-head";
      const led = document.createElement("span");
      led.className = "led " + (sec.led || "accent");
      const span = document.createElement("span");
      span.textContent = sec.head;
      head.append(led, span);
      bodyEl.appendChild(head);

      sec.items.forEach(([k, desc]) => {
        const row = document.createElement("div");
        row.className = "orb-guide-item";
        const keyEl = document.createElement("span");
        keyEl.className = "orb-guide-key";
        keyEl.textContent = k;
        const descEl = document.createElement("div");
        descEl.className = "orb-guide-desc";
        descEl.textContent = desc;
        row.append(keyEl, descEl);
        bodyEl.appendChild(row);
      });
    });
  }

  const guideBtn = document.getElementById("orb-btn-guide");
  if (guideBtn) {
    guideBtn.addEventListener("click", () => renderDynamicGuide(), true);
  }

  /* ═════════ 2. PM-Grade Animated Flowchart Overhaul ═════════ */
  const SVGNS = "http://www.w3.org/2000/svg";
  function sv(tag, attrs, cls) {
    const n = document.createElementNS(SVGNS, tag);
    if (attrs) Object.keys(attrs).forEach((k) => n.setAttribute(k, String(attrs[k])));
    if (cls) n.setAttribute("class", cls);
    return n;
  }
  function clip(s, n) {
    const t = String(s == null ? "" : s).replace(/\s+/g, " ").trim();
    return t.length > n ? t.slice(0, n - 1) + "…" : t;
  }

  let pmSelectedStage = "gate";
  let pmZoom = 1;
  let pmLastMergedCount = null;
  let pmMergedPulseUntil = 0;
  const PM_FLOW_ACTIVE_WINDOW_MS = 6000;

  function buildPmStages(snap) {
    const d = snap && typeof snap === "object" ? snap : {};
    const now = Date.now();
    const backlog = Array.isArray(d.backlog) ? d.backlog : (Array.isArray(d.backlog?.items) ? d.backlog.items : []);
    const unavailable = source => source?.ok === false || source?.available === false || source?.stale === true
      || ["unavailable", "unknown", "stale"].includes(source?.status);
    const listOrNull = source => unavailable(source) ? null
      : Array.isArray(source) ? source : Array.isArray(source?.items) ? source.items : null;
    const knownPrs = listOrNull(d.open_prs);
    const openPrs = knownPrs ?? [];
    const wtInfo = window.fwNormalizeWorktrees(d.worktrees);
    const wts = wtInfo.items || [];
    const gq = d.gate_queue || {};
    const gRunning = Array.isArray(gq.running) ? gq.running : [];
    const gQueued = Array.isArray(gq.queued) ? gq.queued : [];
    const mergedSource = d.merged_recent ?? d.merged_prs;
    const mergedRows = listOrNull(mergedSource);
    const mergedRecent = mergedRows ?? [];
    const count = d.merged_count ?? d.merged_prs?.count;
    const mergedCount = unavailable(mergedSource) ? null
      : Number.isSafeInteger(count) && count >= 0 ? count : mergedRows?.length ?? null;
    if (mergedCount != null && pmLastMergedCount != null && mergedCount > pmLastMergedCount) {
      pmMergedPulseUntil = now + PM_FLOW_ACTIVE_WINDOW_MS;
    }
    if (mergedCount != null) pmLastMergedCount = mergedCount;
    const tg = d.team_gate || {};
    const tgHold = String(tg.status || tg.state || "").toLowerCase().includes("hold") || tg.hold === true;

    const draftPrs = openPrs.filter((p) => p && (p.isDraft || p.draft));
    const reviewPrs = openPrs.filter((p) => p && !(p.isDraft || p.draft));
    const activeAgents = d.active_agents && typeof d.active_agents.count === "number" ? d.active_agents.count : null;
    const subRunning = (window.__fwOrchSubagents && typeof window.__fwOrchSubagents.runningCount === "number")
      ? window.__fwOrchSubagents.runningCount : 0;
    const promptActive = Boolean(window.__fwOrchPromptActive);
    const recentTrace = Boolean(window.__fwOrbitTraceTs && (now - window.__fwOrbitTraceTs) <= PM_FLOW_ACTIVE_WINDOW_MS);
    const liveProgressActive = (activeAgents != null && activeAgents > 0) || subRunning > 0 || promptActive || recentTrace;
    const liveGateActive = gRunning.length > 0;
    const liveMergedActive = mergedCount > 0 && pmMergedPulseUntil > now;

    const queueItems = backlog.slice(0, 12).map((b) => ({
      name: b.title || b.id || String(b),
      meta: (b.priority || b.area || "Backlog") + (b.status ? " · " + b.status : "")
    }));
    const inProgItems = [
      ...draftPrs.map((p) => ({ name: "#" + (p.number || "?") + " " + (p.title || "Draft PR"), meta: "Draft · " + (p.headRefName || p.branch || "wip") })),
      ...wts.slice(0, 8).map((w) => ({ name: w.name || w.branch || "Worktree", meta: "Worktree · " + (w.branch || w.status || "active") }))
    ];
    // The inspector lists at most eight checkouts, but the stage uses the full scan total.
    const progressCount = wtInfo.unavailable && !draftPrs.length && !activeAgents ? null
      : Math.max(activeAgents || 0, draftPrs.length + (wtInfo.total ?? 0));
    const progressPartial = wtInfo.partial || wtInfo.unavailable;
    const reviewItems = reviewPrs.map((p) => ({
      name: "#" + (p.number || "?") + " " + (p.title || "Open PR"),
      meta: (p.reviewDecision || p.mergeable || "Awaiting review")
    }));
    const gateItems = [
      ...gRunning.map((r) => ({ name: "CORE #" + (r.pr || "?") + " (Running)", meta: (r.runner_host || "runner") + " · " + (r.head_short || "head") })),
      ...gQueued.map((q) => ({ name: "CORE #" + (q.pr || "?") + " (Queued)", meta: "Waiting in gate queue" }))
    ];
    const mergedItems = mergedRecent.slice(0, 12).map((m) => ({
      name: "#" + (m.number || "?") + " " + (m.title || "Merged PR"),
      meta: "Merged · " + (m.mergedAt ? String(m.mergedAt).slice(0, 10) : "shipped")
    }));

    return [
      {
        id: "queue",
        step: "01",
        label: "Queue",
        accent: "#94a3b8",
        count: backlog.length + gQueued.length,
        status: (backlog.length + gQueued.length) >= 8 ? "DEEP QUEUE" : "READY",
        bottleneck: (backlog.length + gQueued.length) >= 8,
        liveActive: liveProgressActive && (backlog.length > 0 || promptActive),
        items: queueItems
      },
      {
        id: "progress",
        step: "02",
        label: "In Progress",
        accent: "#38bdf8",
        count: progressCount,
        partial: progressPartial,
        status: liveProgressActive ? ((Math.max(activeAgents || 0, subRunning) || 1) + " RUNNING")
          : progressCount == null ? "UNKNOWN" : progressPartial ? "PARTIAL" : progressCount ? "STAGED" : "IDLE",
        bottleneck: false,
        liveActive: liveProgressActive,
        items: inProgItems
      },
      {
        id: "review",
        step: "03",
        label: "Review",
        accent: "#a78bfa",
        count: knownPrs === null ? null : reviewItems.length,
        status: knownPrs === null ? "UNKNOWN" : reviewItems.length >= 6 ? "BACKLOGGED" : (reviewItems.length ? "IN REVIEW" : "CLEAR"),
        bottleneck: reviewItems.length >= 6,
        liveActive: liveGateActive && reviewItems.length > 0,
        items: reviewItems
      },
      {
        id: "gate",
        step: "04",
        label: "CORE Gate",
        accent: "#fbbf24",
        count: gRunning.length + gQueued.length,
        status: tgHold ? "HOLD" : (gRunning.length > 0 ? "VERIFYING" : (gQueued.length > 0 ? "QUEUED" : "IDLE")),
        bottleneck: tgHold || gQueued.length >= 5,
        liveActive: liveGateActive,
        items: gateItems
      },
      {
        id: "merged",
        step: "05",
        label: "Merged / Shipped",
        accent: "#34d399",
        count: mergedCount,
        status: mergedCount == null ? "UNKNOWN" : mergedCount ? "SHIPPED" : "NONE",
        bottleneck: false,
        liveActive: liveMergedActive,
        items: mergedItems
      }
    ];
  }

