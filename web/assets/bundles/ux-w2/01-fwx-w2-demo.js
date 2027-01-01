(() => {
  "use strict";
  const FWX_W2_DEMO = false;
  const CFG = {
    holdMs: 350,
    holdSlopPx: 8,
    layoutKey: "fw_grid_layout_v1",
    engineKey: "fw_engine_w2_v1",
    zoomKey: "fw_flow_zoom_v1",
    zoomMin: 0.35,
    zoomMax: 2,
    zoomStep: 0.1,
    fitStep: 0.05,
    limitMax: 100000, staggerMaxMs: 30000,
    gridMax: 40,
    rulesMax: 50,
    fallbacksMax: 8,
    priorityMax: 1000,
    minStreamsDefault: 4,
    ramMinPct: 10,
    ramMaxPct: 95,
    ramDefaultPct: 90,
    refillDefault: false,
    finiteDefaults: { parallel_streams: 4, max_concurrent_agents: 8, max_open_prs: 10, max_backlog_items: 50 }
  };
  const SAFE_ID = /^[A-Za-z0-9][A-Za-z0-9_-]{0,39}$/;
  const SAFE_MODEL = /^[A-Za-z0-9][A-Za-z0-9._:/@+ -]{0,59}$/;
  const CTRL = /[\x00-\x1f\x7f]/g;
  const LIMITS = [
    { key: "parallel_streams", id: "fwxLimitStreams", name: "Parallel Streams", desc: "Concurrent workstreams the engine may run at once" },
    { key: "max_concurrent_agents", id: "fwxLimitAgents", name: "Max Agents", desc: "Total agents running across all streams" },
    { key: "max_open_prs", id: "fwxLimitPrs", name: "Max Open PRs", desc: "Open pull requests allowed before new work pauses" },
    { key: "max_backlog_items", id: "fwxLimitBacklog", name: "Max Backlog Items", desc: "Queued backlog items kept ready for pickup" }
  ];
  const DEFAULT_RULES = [
    { id: "review", enabled: true, name: "Code review", task_match: "review|audit|blind-review", primary: "claude-opus-5-6", fallbacks: ["claude-sonnet-5-6", "gpt-6.2-sol"], offload:
      null, priority: 10 },
    { id: "rust-core", enabled: true, name: "Rust core builds", task_match: "rust|cargo|core|daemon", primary: "gpt-6.2-sol", fallbacks: ["claude-opus-5-6"], offload: null, priority: 20 },
    { id: "ui-polish", enabled: true, name: "UI polish", task_match: "ui|gui|css|dashboard|index.html", primary: "claude-sonnet-5-6", fallbacks: ["gpt-6.2-sol"], offload: null, priority: 30 },
    { id: "heavy-verify", enabled: true, name: "Heavy verification", task_match: "verify|regression|gate|smoke", primary: "claude-opus-5-6", fallbacks: ["gpt-6.2-sol"], offload:
      "bonsai", priority: 40 },
    { id: "docs", enabled: true, name: "Docs and onboarding", task_match: "docs|readme|onboarding", primary: "claude-haiku-5-5", fallbacks: ["claude-sonnet-5-6"], offload: "bonsai", priority: 50 }
  ];
  const DEFAULT_RULE_IDS = new Set(DEFAULT_RULES.map((r) => r.id));
  const FEATURE_GOALS = {
    "Desktop UI": "Desktop Daily-Driver Parity",
    "Daemon / IPC": "Release Readiness",
    "CORE Gate": "CORE Fast-Lane Unblock",
    "Docs & Onboarding": "Collaborator Onboarding",
    "Engine / Hooks": "Burn-Mode Automation",
    "Connectors": "Release Readiness",
    "Telemetry": "Burn-Mode Automation",
    "General": "Release Readiness"
  };
  const FEATURE_RULES = [
    ["Desktop UI", /\b(desktop|gui|ui|ux|tray|dashboard|tauri|css|panel|overview|flowchart|layout)\b/i],
    ["CORE Gate", /\b(gate|gates|receipt|receipts|core|fast-lane|gate_queue)\b/i],
    ["Daemon / IPC", /\b(daemon|ipc|socket|service|pipe|supervisor)\b/i],
    ["Docs & Onboarding", /\b(docs?|readme|onboarding|guide|handbook)\b/i],
    ["Connectors", /\b(connector|connectors|provider|providers|auth|oauth|mcp|integration)\b/i],
    ["Telemetry", /\b(telemetry|metric|metrics|histogram|token|tokens|cache|usage|meter|latency|query|benchmark|perf)\b/i],
    ["Engine / Hooks", /\b(engine|hook|hooks|dispatch|pace|pacing|balancer|burn|refill|lane|lanes|routing|reserve|cap|caps|quota|budget|limit|limits)\b/i]
  ];

  const $ = (id) => document.getElementById(id);
  const store = {
    get(key) { try { const v = localStorage.getItem(key); return v ? JSON.parse(v) : null; } catch (_) { return null; } },
    set(key, value) { try { localStorage.setItem(key, JSON.stringify(value)); return true; } catch (_) { return false; } },
    del(key) { try { localStorage.removeItem(key); } catch (_) {} }
  };
  function post(update) {
    if (window.fwUx5 && typeof window.fwUx5.postToggles === "function") return window.fwUx5.postToggles(update);
    return Promise.resolve({ ok: false, demo: FWX_W2_DEMO, error: "unavailable" });
  }
  let serverTogglesPromise = null;
  function serverToggles() {
    if (FWX_W2_DEMO) return Promise.resolve(null);
    if (!serverTogglesPromise) {
      serverTogglesPromise = fetch("/v1/toggles", { cache: "no-store", credentials: "same-origin" })
        .then((res) => (res.ok ? res.json() : null))
        .then(body => body && typeof body === "object" && "toggles" in body ? body.toggles : body)
        .then(t => t && typeof t === "object" && !Array.isArray(t) ? t : null)
        .catch(() => null)
        .then((t) => { if (!t) serverTogglesPromise = null; return t; });
    }
    return serverTogglesPromise;
  }
  function initTokenEconomics() {
    const KEY = "token_cache_economics_enabled";
    const ENDPOINT = "/v1/token-economics";
    const MAX_PERCENT = 100;
    const USD = new Intl.NumberFormat("en-US", { style: "currency", currency: "USD" });
    const toggle = document.getElementById("tokEconEnabled");
    const refresh = document.getElementById("tokEconRefresh");
    const status = document.getElementById("tokEconStatus");
    const body = document.getElementById("tokenEconomicsBody");
    const explanation = document.getElementById("tokEconSub");
    let pending;
    let lastData = null;
    let activeRange = "all";
    const measured = n => Number.isFinite(n) && n >= 0;
    const tokens = n => measured(n) && Number.isSafeInteger(n) ? n.toLocaleString() : "—";
    const compactTokens = n => !measured(n) ? "—" : n >= 1e9 ? (n / 1e9).toFixed(2) + "B" : n >= 1e6 ? (n / 1e6).toFixed(1) + "M" : n >= 1e3 ? (n / 1e3).toFixed(1) + "K" : n.toLocaleString();
    const money = n => measured(n) ? USD.format(n) : "—";
    const pct = n => measured(n) && n <= MAX_PERCENT ? (Number.isInteger(n) ? n.toLocaleString() : n.toFixed(1)) + "%" : "—";

    const el = (tag, className, text) => typeof window !== "undefined" && typeof window.fwElClassText === "function"
      ? window.fwElClassText(tag, className, text)
      : Object.assign(document.createElement(tag), className ? { className } : null, text != null ? { textContent: String(text) } : null);

    function scopeFor(data, rangeKey) {
      const r = data?.by_range && typeof data.by_range === "object" ? data.by_range[rangeKey] : null;
      if (r && r.totals && typeof r.totals === "object") {
        return {
          totals: r.totals,
          cost_by_type: r.cost_by_type ?? null,
          priced_cost_by_type: r.priced_cost_by_type ?? null,
          by_provider: Array.isArray(r.by_provider) ? r.by_provider : [],
          by_model: Array.isArray(r.by_model) ? r.by_model : [],
          daily: Array.isArray(r.daily) ? r.daily : []
        };
      }
      return {
        totals: data,
        cost_by_type: data.cost_by_type ?? null,
        priced_cost_by_type: data.priced_cost_by_type ?? null,
        by_provider: Array.isArray(data.by_provider) ? data.by_provider : [],
        by_model: Array.isArray(data.by_model) ? data.by_model : [],
        daily: Array.isArray(data.daily) ? data.daily : []
      };
    }

    const charts = () => window.FwTokenEconCharts || null;
    const share = (next) => { try { charts()?.publish(next); } catch { /* charts are additive; never break the panel */ } };

    function render(data) {
      lastData = data;
      const frag = document.createDocumentFragment();
      const ranges = data?.by_range && typeof data.by_range === "object"
        ? ["7d", "30d", "all"].filter(k => data.by_range[k]) : [];
      if (ranges.length && !ranges.includes(activeRange)) activeRange = "all";

      if (ranges.length > 1 || data?.window?.read_at) {
        const bar = el("div", "tok-toolbar");
        if (ranges.length > 1) {
          const tabs = el("div", "tok-range-tabs");
          for (const rk of ranges) {
            const btn = el("button", "tok-range-btn" + (rk === activeRange ? " is-active" : ""), rk === "all" ? "All" : rk.toUpperCase());
            btn.type = "button";
            btn.dataset.range = rk;
            btn.addEventListener("click", () => { activeRange = rk; render(lastData); });
            tabs.append(btn);
          }
          bar.append(tabs);
        }
        if (data?.window?.since_day && data?.window?.until_day) {
          bar.append(el("span", "tok-window-meta mono", data.window.since_day + " → " + data.window.until_day));
        }
        frag.append(bar);
      }

      const scope = scopeFor(data, activeRange);
      const t = scope.totals || data;
      const hit = t.cache_hit_pct;
      const complete = t.cost_complete !== false;
      const costVal = complete ? money(t.total_cost_usd) : (measured(t.priced_cost_usd) ? money(t.priced_cost_usd) : "—");
      const saveVal = complete ? money(t.cache_savings_usd) : (measured(t.priced_cache_savings_usd) ? money(t.priced_cache_savings_usd) : "—");

      const grid = el("div", "tok-kpi-grid");
      const metrics = [
        ["Processed tokens", tokens(t.processed_tokens)],
        ["Cached input", tokens(t.cached_input_tokens)],
        ["Uncached input", tokens(t.uncached_input_tokens)],
        ["Output", tokens(t.output_tokens)],
        ["Cache hit rate", measured(hit) && hit <= MAX_PERCENT ? hit.toLocaleString() + "%" : "—"],
        [complete ? "Estimated cost" : "Priced cost", costVal],
        [complete ? "Estimated savings" : "Priced savings", saveVal]
      ];
      for (const [label, value] of metrics) {
        const card = el("div", "tok-kpi");
        card.append(el("div", "tok-kpi-label", label), el("div", "tok-kpi-val mono", value));
        grid.append(card);
      }
      frag.append(grid);

      if (!complete && measured(t.unpriced_tokens) && t.unpriced_tokens > 0) {
        const share = measured(t.unpriced_pct) ? " (" + (t.unpriced_pct < 0.01 ? "<0.01" : t.unpriced_pct.toFixed(2)) + "%)" : "";
        frag.append(el("div", "tok-note",
          "Partial pricing: " + tokens(t.unpriced_tokens) + " tokens" + share +
          " are from unpriced models and excluded from cost totals (never treated as $0)."));
      }

      try {
        const graphs = charts()?.buildCharts(data, activeRange);
        if (graphs) {
          const sec = el("div", "tok-subsec");
          sec.dataset.tokGraphs = "1";
          sec.append(el("div", "tok-section-title", "Interactive charts"), graphs);
          frag.append(sec);
        }
      } catch { /* chart failure leaves KPIs and tables intact */ }

      try {
        const mix = charts()?.tokenMixPanel(scope);
        if (mix) frag.append(mix);
      } catch { /* the mix panel is additive; KPIs and tables stay */ }

      const split = complete ? (scope.cost_by_type || scope.priced_cost_by_type)
        : (scope.priced_cost_by_type || scope.cost_by_type);
      if (split && typeof split === "object") {
        const parts = [
          ["Input", split.input, "#38bdf8"],
          ["Cache read", split.cache_read, "#34d399"],
          ["Cache write", split.cache_write, "#f59e0b"],
          ["Output", split.output, "#a78bfa"],
          ["Unsplit", split.unsplit, "#94a3b8"]
        ].filter(([, v]) => measured(v) && v > 0);
        const sum = parts.reduce((acc, [, v]) => acc + v, 0);
        if (sum > 0) {
          const sec = el("div", "tok-subsec");
          sec.append(el("div", "tok-section-title", "Cost by token type" + (complete ? "" : " (priced subset)")));
          const track = el("div", "tok-split-bar");
          const legend = el("div", "tok-split-legend");
          for (const [lbl, v, color] of parts) {
            const seg = el("div", "tok-split-seg");
            const percent = v / sum * 100;
            const share = percent < 0.1 ? "<0.1%" : percent.toFixed(1) + "%";
            seg.style.width = percent.toFixed(2) + "%";
            seg.style.background = color;
            seg.title = lbl + ": " + money(v) + " (" + share + ")";
            track.append(seg);
            const item = el("span", "tok-split-item");
            const dot = el("span", "tok-split-dot");
            dot.style.background = color;
            item.append(dot, document.createTextNode(lbl + " " + money(v) + " · " + share));
            legend.append(item);
          }
          sec.append(track, legend);
          frag.append(sec);
        }
      }

      const days = window.fwTokenEconFillDayGaps?.(scope.daily) ?? scope.daily;
      if (days.length > 0) {
        const sec = el("div", "tok-subsec");
        sec.append(el("div", "tok-section-title", "Daily activity (" + days.length + " days)"));
        const chart = el("div", "tok-daily-chart");
        const maxTok = Math.max(...scope.daily.map(d => measured(d.processed_tokens) ? d.processed_tokens : 0), 1);
        for (const d of days) {
          const col = el("div", "tok-bar-col");
          if (d.gap) {
            col.title = d.day + " · not reported";
            col.style.borderBottom = "1px dashed var(--ink-2, #94a3b8)";
            chart.append(col);
            continue;
          }
          const bar = el("div", "tok-bar");
          const h = Math.max(4, Math.round(((d.processed_tokens || 0) / maxTok) * 100));
          bar.style.height = h + "%";
          const dayCost = d.cost_complete !== false ? money(d.total_cost_usd) : (measured(d.priced_cost_usd) ? money(d.priced_cost_usd) + " (partial)" : "unpriced");
          col.title = d.day + " · " + compactTokens(d.processed_tokens) + " tok · " + pct(d.cache_hit_pct) + " cache · " + dayCost;
          col.append(bar);
          chart.append(col);
        }
        sec.append(chart);
        const axis = el("div", "tok-daily-axis mono");
        axis.append(el("span", "", days[0].day), el("span", "", days[days.length - 1].day));
        sec.append(axis);
        frag.append(sec);
      }

      function renderBreakdown(title, rows, keyFn) {
        if (!rows.length) return;
        const sorted = rows.slice().sort((a, b) => (b.totals?.processed_tokens || 0) - (a.totals?.processed_tokens || 0));
        const totalTok = measured(t.processed_tokens) && t.processed_tokens > 0 ? t.processed_tokens : 1;
        const sec = el("div", "tok-subsec");
        sec.append(el("div", "tok-section-title", title));
        const table = el("table", "tok-table");
        const thead = document.createElement("thead");
        const hr = document.createElement("tr");
        for (const h of [title.includes("Model") ? "Model" : "Provider", "Tokens", "Share", "Cache hit", "Cost"]) {
          hr.append(el("th", "", h));
        }
        thead.append(hr);
        const tbody = document.createElement("tbody");
        for (const row of sorted) {
          const rt = row.totals || {};
          const tr = document.createElement("tr");
          tr.append(el("td", "mono", keyFn(row)));
          tr.append(el("td", "mono", compactTokens(rt.processed_tokens)));
          tr.append(el("td", "mono", measured(rt.processed_tokens) ? (rt.processed_tokens / totalTok * 100).toFixed(1) + "%" : "—"));
          tr.append(el("td", "mono", pct(rt.cache_hit_pct)));
          const cCell = el("td", "mono");
          if (rt.cost_complete !== false && measured(rt.total_cost_usd)) {
            cCell.textContent = money(rt.total_cost_usd);
          } else if (measured(rt.priced_cost_usd)) {
            cCell.textContent = money(rt.priced_cost_usd) + "*";
            cCell.title = "Partial pricing: excludes " + tokens(rt.unpriced_tokens) + " unpriced tokens";
          } else {
            cCell.append(el("span", "tok-unpriced", "unpriced"));
          }
          tr.append(cCell);
          tbody.append(tr);
        }
        table.append(thead, tbody);
        sec.append(table);
        frag.append(sec);
      }

      renderBreakdown("By provider", scope.by_provider, r => r.provider || "unknown");
      renderBreakdown("By model", scope.by_model, r => (r.provider ? r.provider + " / " : "") + (r.model || "unknown"));

      body.replaceChildren(frag);
    }

    async function load() {
      if (!toggle.checked || pending) return;
      const controller = new AbortController();
      pending = controller;
      refresh.disabled = true;
      status.textContent = "Reading local telemetry…";
      share({ status: "loading" });
      body.replaceChildren();
      try {
        const response = await fetch(ENDPOINT, {
          cache: "no-store", credentials: "same-origin", signal: controller.signal
        });
        if (!response.ok) throw new Error();
        const data = await response.json();
        if (controller.signal.aborted) return;
        if (data?.available !== true) {
          status.textContent = "Telemetry unavailable. The display is on, but the daemon has no readable summary. Set token_economics.enabled to true " +
            "and point token_economics.summary_path to a valid local summary in config.json. Restart the daemon after configuration changes, then refresh.";
          share({ status: "unavailable" });
          return;
        }
        render(data);
        share({ status: "ready", data });
        if (typeof window.refreshPaceGoalEvidence === "function") window.refreshPaceGoalEvidence();
        status.textContent = "";
      } catch {
        if (!controller.signal.aborted) {
          status.textContent = "Cannot read daemon telemetry. Check your connection and refresh.";
          share({ status: "error" });
        }
      } finally {
        if (pending === controller) {
          pending = null;
          refresh.disabled = false;
        }
      }
    }

    function display(enabled) {
      toggle.checked = enabled;
      refresh.hidden = !enabled;
      explanation.hidden = enabled;
      status.textContent = "";
      if (enabled) return load();
      pending?.abort();
      pending = null;
      refresh.disabled = false;
      body.replaceChildren();
      share({ status: "off" });
    }

    function remember(enabled) {
      try { localStorage.setItem(KEY, String(enabled)); } catch { /* Storage may be disabled. */ }
    }

    refresh.addEventListener("click", load);
    try { charts()?.setRefresher(() => { if (toggle.checked) load(); }); } catch { /* optional */ }
    toggle.addEventListener("change", async () => {
      const enabled = toggle.checked;
      toggle.disabled = true;
      if (!enabled) {
        remember(false);
        display(false);
      }
      try {
        const response = await fetch("/v1/toggles", {
          method: "PATCH", credentials: "same-origin", headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ [KEY]: enabled })
        });
        if (!response.ok || (await response.json()).toggles?.[KEY] !== enabled) throw new Error();
        remember(enabled);
        display(enabled);
      } catch {
        display(false);
        remember(false);
        status.textContent = "Off in this browser. Could not save your preference to the daemon.";
      } finally {
        toggle.disabled = false;
      }
    });

    display(false);
    // Require browser consent and reuse the dashboard's shared daemon settings read.
    try { if (localStorage.getItem(KEY) !== "true") return; } catch { return; }
    toggle.disabled = true;
    serverToggles().then(settings => {
      toggle.disabled = false;
      if (settings?.[KEY] === true) display(true);
      else if (!settings) status.textContent = "Could not verify daemon settings. Economics remains off.";
      else remember(false);
    });
  }

  function toast(msg) { try { (window.fwToast || window.showToast)?.(msg); } catch (_) {} }
  function setInvalid(el, bad) { if (bad) el.setAttribute("aria-invalid", "true"); else el.removeAttribute("aria-invalid"); }
  function clean(text, max) { return String(text == null ? "" : text).replace(CTRL, " ").trim().slice(0, max); }

  /* ---------- (3) Stage 05 tags ---------- */
  function shippedTags(raw) {
    raw = raw && typeof raw === "object" ? raw : {};
    const labels = Array.isArray(raw.labels) ? raw.labels.map((l) => (l && typeof l === "object" ? l.name : l)).filter(Boolean).join(" ") : "";
    const hay = [raw.title, labels, raw.headRefName, raw.branch, raw.area].filter(Boolean).join(" ");
    const given = typeof raw.feature === "string" && raw.feature.trim() ? raw.feature.trim() : "";
    let feature = given;
    if (!feature || feature === "General") {
      const hit = FEATURE_RULES.find((entry) => entry[1].test(hay));
      feature = hit ? hit[0] : "General";
    }
    const givenGoal = typeof raw.goal === "string" && raw.goal.trim() ? raw.goal.trim() : "";
    const keepGoal = givenGoal && (feature === given || raw.goal_source === "milestone");
    const goal = keepGoal ? givenGoal : (FEATURE_GOALS[feature] || FEATURE_GOALS.General);
    return { feature: clean(feature, 40), goal: clean(goal, 60) };
  }

  /* ---------- (1) Universal long-press tiles: every card on every tab and settings page ---------- */
  const LAYOUTS_KEY = "fw_grid_layout_v2";
  const SECTIONS = [
    { key: "timeline", root: "#tab-quotas", grids: ["#tab-quotas .timeline-stack", "#tab-quotas #overviewLiveWorkStack", "#tab-quotas .fw-proj-primary-grid",
      "#fwLegacyFleetTimelineDetails .timeline-quota-body"] },
    { key: "visualizer", root: "#tab-constellation", grids: ["#tab-constellation .orb-app", "#tab-constellation .orb-workspace", "#tab-constellation .orb-console"] },
    { key: "monitor", root: "#tab-monitor", grids: ["#tab-monitor > .simple-only.simple-shell", "#tab-monitor > .pro-only.stack", "#tab-monitor .fleet-subpanel"] },
    { key: "safety", root: "#fleet-safety", grids: ["#fleetSafetySimpleSection", "#fleetSafetyProSection"] },
    { key: "fleet", root: "#tab-fleet", grids: ["#tab-fleet > .simple-only.simple-shell", "#tab-fleet > .pro-only.stack", "#tab-fleet .fleet-subpanel"] },
    { key: "general", root: "#settingsPageGeneral", grids: ["#settingsPageGeneral"] },
    { key: "appearance", root: "#settingsPageAppearance", grids: ["#settingsPageAppearance"] },
    { key: "providers", root: "#settingsPageProviders", grids: ["#settingsPageProviders", "#fwxPaneQuick", "#fwxPaneAdv"] },
    { key: "orbit", root: "#settingsPageOrbit", grids: ["#settingsPageOrbit"] },
    { key: "engine", root: "#settingsPageEngine", grids: ["#settingsPageEngine"] }
  ];
  const SECTION_ALIASES = {
    overview: ["overview"],
    project: ["timeline"],
    timeline: ["timeline"],
    constellation: ["visualizer"],
    orbis: ["visualizer"],
    visualizer: ["visualizer"],
    monitor: ["monitor"],
    fleet: ["fleet", "safety"],
    safety: ["safety"]
  };
  const GRID_SELECTORS = SECTIONS.reduce((all, s) => all.concat(s.grids), []);
