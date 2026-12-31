(() => {
  "use strict";
  const FWX_W3_DEMO = false;
  const CFG = {
    vizKey: "fw_viz_mode_v1",
    rangeKey: "fw_tok_hist_range_v1",
    provKey: "fw_tok_provider_v1",
    histModeKey: "fw_tok_hist_mode_v1",
    defaultViz: "3d",
    defaultRange: "7d",
    chartRange: "7d",
    agentActiveMin: 15,
    perBucketMax: 14,
    shippedMax: 10,
    sampleMax: 60,
    graph: { charge: 2600, minDist2: 400, spring: 0.06, catLen: 120, itemLen: 64, center: 0.012, damping: 0.6, alphaMin: 0.02, alphaDecay: 0.975, reheat: 0.35, staticTicks: 300, pad: 22 },
    pulse: { bars: 72, base: 0.16, amp: 0.62, idleAmp: 0.07, concScale: 16, gateScale: 6, innerFrac: 0.26, outerFrac: 0.46 },
    demoSeed: 20261207,
    msPerMin: 60000,
    minPerDay: 1440
  };
  const VIZ_MODES = [
    ["3d", "Orbit 3D"],
    ["flashy", "Orbit 3D Flashy"],
    ["2d", "Orbit 2D"],
    ["graph", "Topology"]
  ];
  const RANGES = [["24h", "24hr"], ["3d", "3d"], ["7d", "7d"], ["30d", "30d"], ["all_time", "All Time"]];
  const PROVS = [["all", "All"], ["claude", "Claude"], ["codex", "Codex"], ["gemini", "Gemini"], ["bonsai", "Bonsai"], ["ollama", "Ollama"]];
  const PROV_COLOR = { claude: "#e8835a", codex: "#a78bfa", gemini: "#60a5fa", bonsai: "#34d399", ollama: "#f472b6" };
  const KIND_COLOR = { core: "#f8fafc", cat: "#94a3b8", provider: "#60a5fa", agent: "#34d399", pr: "#fbbf24", gate: "#f472b6", shipped: "#a78bfa", rag: "#22d3ee" };
  const KIND_LABEL = { provider: "Providers", agent: "Agents", pr: "Open PRs", gate: "Gate Queue", shipped: "Shipped", rag: "RAG Server" };
  const HIST_CACHED = "#10b981", HIST_REST = "#38bdf8";
  const fw5Notify = (kind, value) => { try { const h = window.fwW5; if (h && typeof h.on === "function") h.on(kind, value); } catch (err) { console.warn("[FW] W5 hook failed", err); } };
  const RAG_EXPLAINER = "Keeps local repo docs, code symbols, and lessons indexed locally so agents retrieve exact context in ms instead of burning tokens re-reading files";

  const $ = (id) => document.getElementById(id);
  const esc = (s) => String(s == null ? "" : s).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
  const num = (v) => (typeof v === "number" && isFinite(v) ? v : null);
  const store = {
    get(key, fallback) { try { const v = JSON.parse(localStorage.getItem(key)); return v == null ? fallback : v; } catch (_) { return fallback; } },
    set(key, value) { try { localStorage.setItem(key, JSON.stringify(value)); } catch (_) {} }
  };
  const reducedMotion = () => { try { return window.matchMedia("(prefers-reduced-motion: reduce)").matches; } catch (_) { return false; } };
  function fmtTok(n) {
    n = num(n);
    if (n == null) return "—";
    const a = Math.abs(n);
    if (a >= 1e9) return (n / 1e9).toFixed(2) + "B";
    if (a >= 1e6) return (n / 1e6).toFixed(1) + "M";
    if (a >= 1e3) return (n / 1e3).toFixed(1) + "K";
    return String(Math.round(n));
  }
  const fmtUsd = (n) => (num(n) == null ? "—" : "$" + n.toLocaleString("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 2 }));
  const fmtPct = (n) => (num(n) == null ? "—" : (Math.round(n * 10) / 10) + "%");
  const unknown = (v, fmt) => (v == null || (typeof v === "number" && !isFinite(v)) ? "unknown" : (fmt ? fmt(v) : String(v)));
  const pick = (list, key, fallback) => (list.some((r) => r[0] === key) ? key : fallback);

  const rawSavedViz = store.get(CFG.vizKey, null);
  const initialViz = pick(VIZ_MODES, rawSavedViz, CFG.defaultViz);
  if (rawSavedViz != null && initialViz !== rawSavedViz) {
    store.set(CFG.vizKey, initialViz);
  }
  const state = {
    viz: initialViz,
    range: pick(RANGES, store.get(CFG.rangeKey, CFG.defaultRange), CFG.defaultRange),
    prov: pick(PROVS, store.get(CFG.provKey, "all"), "all"),
    histMode: store.get(CFG.histModeKey, "cache") === "provider" ? "provider" : "cache",
    data: null,
    samples: [],
    syncing: false
  };

  /* ═════════ Demo-only sanitized synthesis (never used on live) ═════════ */
  let demoTe = null;
  let demoTick = 0;
  function lcg(seed) { let s = seed >>> 0; return () => { s = (s * 1664525 + 1013904223) >>> 0; return s / 4294967296; }; }
  function demoTokenEconomics() {
    const rand = lcg(CFG.demoSeed);
    const PV = { claude: { w: 0.4, hit: 0.97, rate: 2.7, model: "claude-opus-5-5" }, codex: { w: 0.3, hit: 0.95, rate: 1.1, model: "gpt-6-sol" },
      gemini: { w: 0.2, hit: 0.93, rate: 1.4, model: "gemini-4-pro" },
        bonsai: { w: 0.07, hit: 0.88, rate: 0, model: "bonsai-local-8b" }, ollama: { w: 0.03, hit: 0.8, rate: 0, model: "qwen3-coder-30b" } };
    const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    const today = new Date(); today.setHours(0, 0, 0, 0);
    function bucket(label, start, total) {
      const bp = {};
      let cached = 0, rest = 0;
      Object.keys(PV).forEach((p) => {
        const t = Math.round(total * PV[p].w * (0.75 + rand() * 0.5));
        const c = Math.round(t * PV[p].hit);
        bp[p] = { cached_input: c, uncached_and_output: t - c, total: t };
        cached += c; rest += t - c;
      });
      return { label, start, cached_input: cached, uncached_and_output: rest, by_provider: bp };
    }
    const days = [];
    for (let i = 59; i >= 0; i--) {
      const d = new Date(today.getTime() - i * 86400000);
      const weekend = d.getDay() === 0 || d.getDay() === 6;
      days.push(bucket(MONTHS[d.getMonth()] + " " + d.getDate(), d.toISOString().slice(0, 10), Math.round((weekend ? 55e6 : 120e6) + rand() * 95e6)));
    }
    const hours = [];
    const nowH = new Date().getHours();
    for (let i = 23; i >= 0; i--) {
      const h = (nowH - i + 24) % 24;
      const busy = h >= 9 && h <= 23 ? 1 : 0.25;
      hours.push(bucket(String(h).padStart(2, "0") + ":00", null, Math.round((1.2e6 + rand() * 7.5e6) * busy)));
    }
    function pack(range, buckets) {
      const byp = {};
      let cached = 0, rest = 0, sav = 0;
      Object.keys(PV).forEach((p) => {
        const c = buckets.reduce((s, b) => s + b.by_provider[p].cached_input, 0);
        const r = buckets.reduce((s, b) => s + b.by_provider[p].uncached_and_output, 0);
        const sv = Math.round(c * PV[p].rate / 1e6 * 100) / 100;
        byp[p] = { processed_tokens: c + r, cached_input: c, uncached_and_output: r, cache_savings: sv, cache_savings_usd: sv, top_model: PV[p].model };
        cached += c; rest += r; sav += sv;
      });
      const top = Object.keys(byp).sort((a, b) => byp[b].processed_tokens - byp[a].processed_tokens)[0];
      return { range, available: true, error: null, window: { since_day: buckets[0].start, until_day: buckets[buckets.length - 1].start,
        days_covered: range === "24h" ? 1 : buckets.length, resolution: range === "24h" ? "hour" : "calendar_day", approximate: false },
        processed_tokens: cached + rest, cached_input: cached, uncached_and_output: rest, cache_hit_pct: Math.round(cached / (cached + rest) * 1000) / 10,
        cache_savings_usd: Math.round(sav * 100) / 100, cache_savings: Math.round(sav * 100) / 100, top_model: byp[top].top_model, by_provider: byp, histogram: buckets };
    }
    const by_range = { "24h": pack("24h", hours), "3d": pack("3d", days.slice(-3)), "7d": pack("7d", days.slice(-7)), "30d": pack("30d", days.slice(-30)), all_time: pack("all_time", days) };
    const all = by_range.all_time;
    return {
      available: true, demo: true, by_range,
      totals: { processed_tokens: all.processed_tokens, cached_input_tokens: all.cached_input, cache_hit_pct: all.cache_hit_pct, cache_savings_usd: all.cache_savings_usd },
      by_provider: Object.keys(all.by_provider).map((p) => ({ provider: p, tokens: all.by_provider[p].processed_tokens,
        share_pct: Math.round(all.by_provider[p].processed_tokens / all.processed_tokens * 1000) / 10 })),
      by_model: Object.keys(all.by_provider).map((p) => ({ model: all.by_provider[p].top_model, provider: p, tokens: all.by_provider[p].processed_tokens })).sort((a, b) => b.tokens - a.tokens)
    };
  }
  const DEMO_RAG_DIRECTORY = [
    { name: "atlas-api/src", docs: 312, chunks: 10840, files: [{ name: "router.ts", chunks: 214 }, { name: "billing.ts", chunks: 188 },
      { name: "auth/session.ts", chunks: 161 }, { name: "queue/worker.ts", chunks: 149 }, { name: "telemetry.ts", chunks: 122 }] },
    { name: "atlas-api/tests", docs: 226, chunks: 7315, files: [{ name: "router.test.ts", chunks: 176 }, { name: "billing.test.ts", chunks: 158 },
      { name: "worker.test.ts", chunks: 133 }, { name: "fixtures.ts", chunks: 61 }] },
    { name: "atlas-web/components", docs: 248, chunks: 8120, files: [{ name: "Dashboard.tsx", chunks: 205 }, { name: "Timeline.tsx", chunks: 171 },
      { name: "Graph.tsx", chunks: 158 }, { name: "Settings.tsx", chunks: 117 }, { name: "Toast.tsx", chunks: 42 }] },
    { name: "atlas-web/hooks", docs: 64, chunks: 1890, files: [{ name: "useLiveFeed.ts", chunks: 96 }, { name: "useTheme.ts", chunks: 48 }, { name: "usePanZoom.ts", chunks: 77 }] },
    { name: "docs/architecture", docs: 118, chunks: 4870, files: [{ name: "overview.md", chunks: 142 }, { name: "data-flow.md", chunks: 131 },
      { name: "adr-012-queues.md", chunks: 88 }, { name: "adr-019-retrieval.md", chunks: 94 }] },
    { name: "docs/runbooks", docs: 96, chunks: 3415, files: [{ name: "deploy.md", chunks: 118 }, { name: "rollback.md", chunks: 92 },
      { name: "incident-triage.md", chunks: 104 }, { name: "on-call.md", chunks: 71 }] },
    { name: "ops/pipelines", docs: 84, chunks: 2460, files: [{ name: "ci.yml", chunks: 66 }, { name: "release.yml", chunks: 58 }, { name: "nightly-eval.yml", chunks: 49 }] },
    { name: "lessons/agents", docs: 136, chunks: 2380, files: [{ name: "review-checklist.md", chunks: 54 }, { name: "flaky-tests.md", chunks: 47 },
      { name: "token-budgeting.md", chunks: 39 }, { name: "handoff-notes.md", chunks: 33 }] }
  ];
  function demoRag() {
    const jitter = [14, 11, 17, 12, 19, 13, 15, 10];
    return { status: "online", endpoint: "local", port: 8765, indexed_docs: 1284, indexed_chunks: 41290,
      corpus_updated_at: new Date(Date.now() - 2 * 3600000).toISOString(), last_query_ms: jitter[demoTick % jitter.length],
      backend: "sqlite-fts5 + bge-small (demo)", mode: "server", directory: DEMO_RAG_DIRECTORY };
  }
  function augment(d) {
    if (!FWX_W3_DEMO) return d;
    demoTick++;
    if (!demoTe) demoTe = demoTokenEconomics();
    const out = Object.assign({}, d);
    if (!out.token_economics || !out.token_economics.by_range) out.token_economics = demoTe;
    if (!out.rag_server) out.rag_server = demoRag();
    return out;
  }

  /* ═════════ Visualizer shell + mode switcher ═════════ */
  let mount = null;
  let requested = initialViz;
  function initViz() {
    const wrap = $("orb-stage-wrap");
    const shell = $("orbStageShell");
    if (!wrap || !shell || $("fwxVizMount")) return;
    const bar = document.createElement("div");
    bar.className = "fwx-viz-modes";
    bar.id = "fwxVizModes";
    bar.setAttribute("role", "tablist");
    bar.setAttribute("aria-label", "Visualizer mode");
    bar.innerHTML = VIZ_MODES.map((m) => '<button type="button" role="tab" class="fwx-viz-btn" data-fwx-viz="' + m[0] + '" aria-selected="false">' + esc(m[1]) + "</button>").join("");
    shell.insertBefore(bar, wrap);
    mount = document.createElement("div");
    mount.className = "fwx-viz-mount";
    mount.id = "fwxVizMount";
    wrap.appendChild(mount);
    bar.addEventListener("click", (ev) => {
      const b = ev.target.closest("[data-fwx-viz]");
      if (b) setViz(b.dataset.fwxViz, true);
    });
    bar.addEventListener("keydown", (ev) => {
      if (ev.key !== "ArrowRight" && ev.key !== "ArrowLeft") return;
      const modes = VIZ_MODES.filter(([id]) => effectiveMode(id) === id);
      const index = modes.findIndex(([id]) => id === state.viz);
      const n = modes[(index + (ev.key === "ArrowRight" ? 1 : modes.length - 1)) % modes.length][0];
      setViz(n, true);
      const btn = bar.querySelector('[data-fwx-viz="' + n + '"]');
      if (btn) btn.focus();
    });
    // Keep in sync when the legacy Orbis controls change mode.
    document.querySelectorAll("[data-orb-mode]").forEach((b) => b.addEventListener("click", () => {
      if (state.syncing) return;
      setViz(b.dataset.orbMode, true);
    }));
    const dimSel = $("orb-dim-select");
    dimSel?.addEventListener("change", () => setViz(dimSel.value, true));
    const header = $("orb-title-bar");
    if (header && !syncMapSelect() && typeof MutationObserver !== "undefined") {
      const ready = new MutationObserver(() => { if (syncMapSelect()) ready.disconnect(); });
      ready.observe(header, { childList: true, subtree: true });
    }
    let graphResizeRafId = 0;
    const onGraphResize = () => {
      if (graphResizeRafId || state.viz !== "graph") return;
      graphResizeRafId = requestAnimationFrame(() => {
        graphResizeRafId = 0;
        graph.sized = false;
        kick();
      });
    };
    document.addEventListener("click", (ev) => { if (ev.target.closest && ev.target.closest("[data-tab]")) setTimeout(kick, 0); });
    window.addEventListener("fw-tab-change", () => {
      if (state.viz === "graph") window.__fwOrbit?.setActive(false);
      renderViz();
    });
    const sync = () => setViz(requested, false);
    window.matchMedia?.("(prefers-reduced-motion: reduce)").addEventListener?.("change", sync);
    const fallback = $("orb-svg-fallback-stage");
    if (fallback && typeof MutationObserver !== "undefined") {
      new MutationObserver(() => {
        if (effectiveMode(requested) !== state.viz) sync();
        else syncMapSelect();
      }).observe(fallback, { attributes: true, attributeFilter: ["class"] });
    }
    document.addEventListener("visibilitychange", renderViz);
    window.addEventListener("resize", onGraphResize, { passive: true });
    setViz(state.viz, false);
  }
  function legacyClick(id) {
    const b = $(id);
    if (!b) return;
    state.syncing = true;
    try { b.click(); } finally { state.syncing = false; }
  }
  function syncMapSelect() {
    const select = $("fw5VizModeSelect");
    if (!select) return false;
    select.setAttribute("aria-label", "Map mode");
    for (const option of select.options) {
      if (option.value === "graph") option.textContent = "Topology";
      option.disabled = effectiveMode(option.value) !== option.value;
    }
    return true;
  }
  function effectiveMode(mode) {
    const flat = reducedMotion() || window.__fwOrbit?.isFallbackVisible?.();
    return flat && (mode === "3d" || mode === "flashy") ? "2d" : mode;
  }
  function setViz(mode, persist) {
    // The tile store can restore a temporary 2D fallback. Prefer an explicit pick.
    if (persist || store.get(CFG.vizKey, null) == null) {
      requested = pick(VIZ_MODES, mode, CFG.defaultViz);
      if (persist) store.set(CFG.vizKey, requested);
    }
    mode = effectiveMode(requested);
    const leavingGraph = state.viz === "graph" && mode !== "graph";
    state.viz = mode;
    document.querySelectorAll("[data-fwx-viz]").forEach((b) => {
      const on = b.dataset.fwxViz === mode;
      b.disabled = effectiveMode(b.dataset.fwxViz) !== b.dataset.fwxViz;
      b.classList.toggle("is-active", on);
      b.setAttribute("aria-selected", String(on));
      b.tabIndex = on ? 0 : -1;
    });
    syncMapSelect();
    if (mode !== "graph") legacyClick("orb-mode-" + mode);
    if (!mount) return;
    const custom = mode === "graph";
    if (custom) window.__fwOrbit?.setActive(false);
    else if (leavingGraph && $("tab-constellation")?.classList.contains("is-active")) {
      window.__fwOrbit?.setActive(true);
    }
    if (custom && !$("fwxGraphSvg")) mountTopology(mount);
    if (custom) graph.sized = false;
    mount.classList.toggle("is-on", custom);
    mount.dataset.mode = mode;
    mount.querySelectorAll(".fwx-viz-pane").forEach((p) => { p.hidden = p.dataset.pane !== mode; });
    renderViz();
    fw5Notify("mode", mode);
  }
  function vizVisible() {
    if (!mount || !mount.classList.contains("is-on") || document.hidden || document.visibilityState === "hidden") return false;
    const tabPanel = mount.closest ? mount.closest(".tab-panel") : null;
    if (tabPanel && !tabPanel.classList.contains("is-active")) return false;
    return mount.offsetParent !== null;
  }
  function renderViz() {
    if (rafId && (!vizVisible() || reducedMotion())) {
      cancelAnimationFrame(rafId);
      rafId = 0;
    }
    if (state.viz === "graph" && vizVisible()) renderGraph();
  }
  let rafId = 0;
  function kick() {
    if (!vizVisible()) return;
    if (reducedMotion()) return renderGraph();
    if (rafId) return;
    rafId = requestAnimationFrame(loop);
  }
  function loop(t) {
    rafId = 0;
    if (!vizVisible()) return;
    let more = false;
    if (state.viz === "graph") more = stepGraph();
    else if (state.viz === "pulse") { drawPulse(t); more = !window.__fw5PulseOn; }
    if (more && !reducedMotion() && vizVisible()) rafId = requestAnimationFrame(loop);
  }

  const { mountTopology, graph, spotlight, buildGraphModel, renderGraph, stepGraph, metrics, rangeEntry } = createFleetGraph({
    $, esc, num, unknown, reducedMotion, kick, getMount: () => mount,
    CFG, KIND_LABEL, KIND_COLOR, FWX_W3_DEMO, state
  });

  /* ═════════ Pulse Spectrum (radial harmonic equalizer) ═════════ */
  const PULSE_METRICS = [
    { key: "throughput", label: "Throughput", color: "#38bdf8",
      norm: (m, s) => (m.throughput == null ? null : Math.min(1, m.throughput / Math.max(1, s.maxThroughput))), fmt: (v) => fmtTok(v) + " tok/min (24h avg)" },
    { key: "concurrency", label: "Concurrency", color: "#34d399", norm: (m) => (m.concurrency == null ? null : Math.min(1, m.concurrency / CFG.pulse.concScale)), fmt: (v) => v + " active" },
    { key: "cacheHit", label: "Cache hit", color: "#10b981", norm: (m) => (m.cacheHit == null ? null : m.cacheHit / 100), fmt: fmtPct },
    { key: "burn", label: "Burn", color: "#f59e0b", norm: (m) => (m.burn == null ? null : Math.min(1, m.burn / 100)), fmt: (v) => fmtPct(v) + " session" },
    { key: "gate", label: "Gate activity", color: "#f472b6",
      norm: (m) => (m.gateRunning == null ? null : Math.min(1, (m.gateRunning + (m.gateQueued || 0)) / CFG.pulse.gateScale)), fmt: (v, m) => m.gateRunning + " running · " + m.gateQueued + " queued" }
  ];
  function pulseLevels() {
    const m = state.data ? metrics(state.data) : {};
    const s = { maxThroughput: Math.max(1, ...state.samples.map((x) => x.throughput || 0)) };
    const levels = PULSE_METRICS.map((p) => p.norm(m, s));
    return { m, levels, idle: levels.every((v) => v == null || v === 0) };
  }
  function drawPulse(t) {
    const cv = $("fwxPulseCanvas");
    if (!cv) return;
    if (window.__fw5PulseOn) { const pl = pulseLevels(); fwxPulseLegendPaint(pl.m, pl.levels, pl.idle); return; }
    const dpr = Math.min(2, window.devicePixelRatio || 1);
    const w = cv.clientWidth || 800, h = cv.clientHeight || 420;
    if (cv.width !== Math.round(w * dpr) || cv.height !== Math.round(h * dpr)) { cv.width = Math.round(w * dpr); cv.height = Math.round(h * dpr); }
    const ctx = cv.getContext("2d");
    if (!ctx) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, w, h);
    const P = CFG.pulse;
    const still = reducedMotion();
    const time = still ? 0 : t / 1000;
    const { m, levels, idle } = pulseLevels();
    const cx = w / 2, cy = h / 2, R = Math.min(w, h);
    const inner = R * P.innerFrac, outer = R * P.outerFrac;
    const per = P.bars / PULSE_METRICS.length;
    for (let i = 0; i < P.bars; i++) {
      const sector = Math.min(PULSE_METRICS.length - 1, Math.floor(i / per));
      const lv = levels[sector];
      const harmonic = 0.6 + 0.4 * Math.sin(i * 0.9 + time * 2.1) * Math.cos(i * 0.37 - time * 1.3);
      const amp = idle ? P.base * 0.5 + P.idleAmp * (1 + Math.sin(i * 0.35 + time * 0.8)) : P.base + (lv == null ? 0 : lv) * P.amp * harmonic;
      const ang = (i / P.bars) * Math.PI * 2 - Math.PI / 2;
      const len = (outer - inner) * Math.max(0.04, Math.min(1, amp));
      ctx.strokeStyle = idle ? "rgba(148,163,184,0.55)" : (lv == null ? "rgba(148,163,184,0.35)" : PULSE_METRICS[sector].color);
      ctx.lineWidth = Math.max(2, (Math.PI * 2 * inner) / P.bars * 0.55);
      ctx.lineCap = "round";
      ctx.beginPath();
      ctx.moveTo(cx + Math.cos(ang) * inner, cy + Math.sin(ang) * inner);
      ctx.lineTo(cx + Math.cos(ang) * (inner + len), cy + Math.sin(ang) * (inner + len));
      ctx.stroke();
    }
    ctx.beginPath();
    ctx.arc(cx, cy, inner * 0.82, 0, Math.PI * 2);
    ctx.strokeStyle = "rgba(148,163,184,0.25)";
    ctx.lineWidth = 1;
    ctx.stroke();
    ctx.fillStyle = "#e2e8f0";
    ctx.textAlign = "center";
    ctx.font = "600 13px ui-sans-serif, system-ui, sans-serif";
    ctx.fillText(idle ? "Idle · calm" : "Fleet pulse", cx, cy - 4);
    ctx.font = "11px ui-monospace, monospace";
    ctx.fillStyle = "#94a3b8";
    ctx.fillText(m.concurrency == null ? "concurrency unknown" : m.concurrency + " active", cx, cy + 13);
    fwxPulseLegendPaint(m, levels, idle);
  }
  function fwxPulseLegendPaint(m, levels, idle) {
    const leg = $("fwxPulseLegend");
    const sig = levels.map(String).join("|") + (idle ? "i" : "");
    if (leg && leg.dataset.sig !== sig) {
      leg.dataset.sig = sig;
      leg.innerHTML = PULSE_METRICS.map((p, i) => {
        const raw = p.key === "gate" ? m.gateRunning : m[p.key];
        return '<span><i style="background:' + p.color + '"></i>' + esc(p.label) + ": <b>" + esc(raw == null ? "unknown" : p.fmt(raw, m)) + "</b>" + (levels[i] == null ? "" : "") + "</span>";
      }).join("");
    }
  }

  /* ═════════ Graph Charts (live SVG sparkline / area charts) ═════════ */
  function sparkSvg(values, color, fmt) {
    const pts = values.map((v, i) => ({ i, v })).filter((p) => num(p.v) != null);
    if (!pts.length) return '<div class="fwx-chart-empty">No data yet</div>';
    const W = 320, H = 90, P = 6;
    const vs = pts.map((p) => p.v);
    let lo = Math.min(...vs), hi = Math.max(...vs);
    if (hi === lo) { hi += 1; lo = Math.max(0, lo - 1); }
    const n = Math.max(1, values.length - 1);
    const X = (i) => P + (W - 2 * P) * (values.length === 1 ? 0.5 : i / n);
    const Y = (v) => H - P - (H - 2 * P) * ((v - lo) / (hi - lo));
    const line = pts.map((p, k) => (k ? "L" : "M") + X(p.i).toFixed(1) + " " + Y(p.v).toFixed(1)).join(" ");
    const area = line + " L" + X(pts[pts.length - 1].i).toFixed(1) + " " + (H - P) + " L" + X(pts[0].i).toFixed(1) + " " + (H - P) + " Z";
    const last = pts[pts.length - 1];
    return '<svg class="fwx-spark" viewBox="0 0 ' + W + " " + H + '" preserveAspectRatio="none" role="img" aria-label="' + esc("range " + fmt(lo) + " to " + fmt(hi)) + '">' +
      '<path d="' + area + '" fill="' + color + '" fill-opacity="0.18"></path><path d="' + line + '" fill="none" stroke="' + color + '" stroke-width="2" vector-effect="non-scaling-stroke"></path>' +
      '<circle cx="' + X(last.i).toFixed(1) + '" cy="' + Y(last.v).toFixed(1) + '" r="3" fill="' + color + '"></circle></svg>';
  }
  function renderCharts(targetBox) {
    const box = targetBox || $("fwxCharts");
    if (!box) return;
    const d = state.data;
    const br = d ? rangeEntry(d, CFG.chartRange) || rangeEntry(d, "24h") : null;
    const hist = br && Array.isArray(br.histogram) ? br.histogram : [];
    const thr = hist.map((b) => (num(b.cached_input) == null && num(b.uncached_and_output) == null ? null : (b.cached_input || 0) + (b.uncached_and_output || 0)));
    const hit = hist.map((b) => { const c = num(b.cached_input), r = num(b.uncached_and_output); return c == null || r == null || c + r === 0 ? null : c / (c + r) * 100; });
    const conc = state.samples.map((s) => s.concurrency);
    const measured = conc.filter((v) => num(v) != null).length;
    const m = d ? metrics(d) : {};
    const unit = br && br.window && br.window.resolution === "hour" ? "hour" : "day";
    const rlabel = br ? (RANGES.find((r) => r[0] === br.range) || [0, br.range])[1] : "";
    const card = (title, value, sub, svg) => '<div class="fwx-chart-card"><div class="fwx-chart-head"><span>' + esc(title) + '</span><b>'
      + esc(value) + '</b></div>' + svg + '<div class="fwx-chart-sub">' + esc(sub) + "</div></div>";
    box.innerHTML =
      card("Throughput", m.throughput == null ? "unknown" : fmtTok(m.throughput) + " tok/min",
        hist.length ? "Processed tokens per " + unit + " · " + rlabel + " · " + hist.length + " buckets" : "No token buckets reported", sparkSvg(thr, "#38bdf8", fmtTok)) +
      card("Concurrency", m.concurrency == null ? "unknown" : String(m.concurrency),
        "Active agents + running gates · " + measured + " live sample" + (measured === 1 ? "" : "s"), sparkSvg(conc, "#34d399", (v) => String(Math.round(v)))) +
      card("Cache hit ratio", m.cacheHit == null ? "unknown" : fmtPct(m.cacheHit),
        hist.length ? "Cached input share per " + unit + " · " + rlabel : "No token buckets reported", sparkSvg(hit, "#10b981", fmtPct));
  }

  /* ═════════ RAG Server view ═════════ */
  function renderRag() {
    const box = $("fwxRag");
    if (!box) return;
    const r = state.data && state.data.rag_server && typeof state.data.rag_server === "object" ? state.data.rag_server : null;
    const st = r ? String(r.status || "unknown") : "unknown";
    const tone = st === "online" ? "ok" : st === "offline" ? "bad" : "warn";
    const when = r && r.corpus_updated_at ? (() => { const t = Date.parse(r.corpus_updated_at); return isFinite(t) ? new Date(t).toLocaleString() : "unknown"; })() : "unknown";
    const stat = (label, value) => '<div class="fwx-rag-stat"><span>' + esc(label) + "</span><b>" + esc(value) + "</b></div>";
    const stages = ["Local Corpus", "Embeddings/BM25 Index", "Hybrid Retrieval", "Context Injection"];
    box.innerHTML =
      '<div class="fwx-rag-head"><span class="fwx-rag-dot is-' + tone + '"></span><span class="fwx-rag-title">RAG Server</span><span class="tag mono">' + esc(st) + "</span>" +
      (FWX_W3_DEMO ? '<span class="tag mono">sanitized demo</span>' : "") + "</div>" +
      '<p class="fwx-rag-explain">' + esc(RAG_EXPLAINER) + "</p>" +
      '<div class="fwx-rag-stats">' +
      stat("Health", r ? st : "unknown") + stat("Port", unknown(r && num(r.port))) + stat("Indexed docs", unknown(r && num(r.indexed_docs), (v) => v.toLocaleString("en-US"))) +
      stat("Chunks", unknown(r && num(r.indexed_chunks), (v) => v.toLocaleString("en-US"))) + stat("Last query latency", unknown(r && num(r.last_query_ms), (v) => v + " ms")) +
      stat("Corpus updated", when) + "</div>" +
      (r && r.backend ? '<div class="fwx-rag-backend mono">' + esc(r.backend) + (r.mode ? " · " + esc(r.mode) : "") + "</div>" : "") +
      '<ol class="fwx-rag-pipe' + (st === "online" ? " is-live" : "") + '" aria-label="RAG pipeline">' +
      stages.map((s, i) => '<li><span class="fwx-rag-step">' + (i + 1) + "</span>" + esc(s) + "</li>").join("") + "</ol>";
  }

  /* ═════════ Live hook ═════════ */
  function onLive(raw) {
    if (!raw || typeof raw !== "object") return;
    const d = augment(raw);
    state.data = d;
    const m = metrics(d);
    state.samples.push({ t: Date.now(), concurrency: m.concurrency, throughput: m.throughput, cacheHit: m.cacheHit });
    if (state.samples.length > CFG.sampleMax) state.samples.splice(0, state.samples.length - CFG.sampleMax);
    // Legacy renderers run after this hook inside hydrate; re-assert our views afterwards.
    setTimeout(() => { renderViz(); fw5Notify("live", d); }, 0);
  }
  function hook() {
    const ux5 = window.fwUx5;
    if (!ux5 || ux5.__w3) return;
    const orig = ux5.onLive;
    ux5.onLive = function (data) { try { if (typeof orig === "function") orig.call(ux5, data); } finally { onLive(data); } };
    ux5.__w3 = true;
  }

  function init() {
    try { hook(); } catch (err) { console.warn("[FW] W3 live hook failed", err); }
    try { initViz(); } catch (err) { console.warn("[FW] visualizer init failed", err); }
  }
  window.fwUxW3 = {
    setViz, spotlight, onLive,
    buildGraphModel, KIND_COLOR, KIND_LABEL,
    renderChartsInto: (box) => renderCharts(box),
    data: () => state.data,
    metrics: () => (state.data ? metrics(state.data) : null),
    state: () => ({ viz: state.viz, range: state.range, prov: state.prov, histMode: state.histMode, samples: state.samples.length, hasData: !!state.data }),
    graph: () => ({ nodes: [...graph.nodes.values()].map((n) => ({ id: n.id, kind: n.kind })), links: graph.links.map((l) => l.slice()), hot: graph.hot }),
    config: CFG
  };
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", init); else init();
})();
