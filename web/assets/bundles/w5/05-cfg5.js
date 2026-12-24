/* ═══ UX WAVE 5: mode dropdown · multi-visualizer tiles · 2D pan/zoom · abstract pulse · RAG directory ═══ */
(() => {
  "use strict";
  const PRO = window.FW_VISUALIZERS_PRO;
  if (!PRO) return;
  const CFG5 = {
    storeKey: "fw_viz_instances_v1",
    limit: 6,
    historyMax: 48,
    bootRetriesMs: [0, 400, 1200, 3000, 7000],
    primaryModes: [["3d", "Orbit 3D"], ["flashy", "Orbit 3D Flashy"], ["2d", "Orbit 2D"], ["graph", "Obsidian Graph"]],
    modes: [["graph", "Obsidian Graph"]],
    preferred: ["graph"],
    zoomStep: 1.2
  };
  const MODE_IDS = new Set(CFG5.modes.map((m) => m[0]));
  const PRIMARY_MODE_IDS = new Set(CFG5.primaryModes.map((m) => m[0]));
  const $ = (id) => document.getElementById(id);
  const W3 = () => window.fwUxW3 || null;
  const safe = (fn, label) => { try { return fn(); } catch (err) { console.warn("[FW] W5 " + label + " failed", err); return null; } };
  const el = (tag, cls, text) => { const n = document.createElement(tag); if (cls) n.className = cls; if (text !== undefined) n.textContent = text; return n; };
  const SVGNS = "http://www.w3.org/2000/svg";
  const vec = (tag, attrs) => { const n = document.createElementNS(SVGNS, tag); Object.entries(attrs || {}).forEach(([k, v]) => n.setAttribute(k, v)); return n; };
  const numOrNull = (v) => (typeof v === "number" && isFinite(v) && v >= 0 ? v : null);
  const countOf = (v) => {
    if (Array.isArray(v)) return v.length;
    if (v && typeof v === "object" && Array.isArray(v.items)) {
      if (v.ok === false && v.items.length === 0) return null;
      return numOrNull(v.total_count) != null ? v.total_count : v.items.length;
    }
    return null;
  };
  const fmt = (v, unit) => (v == null ? "Unknown" : v.toLocaleString(undefined, { maximumFractionDigits: 1 }) + (unit || ""));

  /* ── Shared live accessors (same snapshot the W3 suite renders) ── */
  function snapshot() { const w = W3(); return w && typeof w.data === "function" ? w.data() : null; }
  function telemetry() {
    const d = snapshot();
    const w = W3();
    if (!d || !w || typeof w.metrics !== "function") return null;
    const m = w.metrics() || {};
    const bm = d.toggles && d.toggles.burn_mode;
    const burn = bm && typeof bm === "object" ? Object.values(bm).some((v) => v === true) : bm === true;
    const te = d.token_economics;
    const r24 = te && te.by_range && te.by_range["24h"];
    const mix = r24 && r24.by_provider && typeof r24.by_provider === "object"
      ? Object.keys(r24.by_provider).map((k) => ({ id: k, share: numOrNull(r24.by_provider[k] && r24.by_provider[k].processed_tokens) || 0 }))
      : null;
    const agents = m.agents != null ? m.agents : (countOf(d.active_agents) != null ? countOf(d.active_agents) : numOrNull(d.active_agents));
    return { activeAgents: agents, tokensPerMin: m.throughput, cacheHitPct: m.cacheHit, burnMode: burn, gateQueueDepth: m.gateQueued, providerMix: mix };
  }

  /* ── Persistence ── */
  function readStore() {
    try {
      const s = JSON.parse(localStorage.getItem(CFG5.storeKey));
      if (s && Array.isArray(s.duplicates)) {
        const primary = typeof s.primary === "string" && PRIMARY_MODE_IDS.has(s.primary) ? s.primary : null;
        return { primary, duplicates: s.duplicates.filter((m) => MODE_IDS.has(m)).slice(0, CFG5.limit - 1) };
      }
    } catch (_) { /* storage blocked or old format */ }
    return { primary: null, duplicates: [] };
  }
  function writeStore() {
    try {
      const w = W3();
      const primary = w && typeof w.state === "function" ? w.state().viz : null;
      localStorage.setItem(CFG5.storeKey, JSON.stringify({ primary, duplicates: tiles.map((t) => t.mode) }));
    } catch (_) { /* keep controls usable when storage is blocked */ }
  }

  /* ═════════ Primary tile: header dropdown + duplicate, pan/zoom, abstract pulse, RAG directory ═════════ */
  const primary = { select: null, dup: null, pz: null, pzLabel: null, pzBar: null, pzSvg: null, pzVp: null, pulse: null, rag: null };
  function zoomLabel(pz, label) { if (pz && label) { const t = pz.getTransform(); label.textContent = Math.round(t.scale * 100) + "%"; } }
  function pzControls(getPz, onChange) {
    const bar = el("div", "fw5-pz-ctl");
    bar.setAttribute("data-pz-ignore", "");
    bar.setAttribute("role", "toolbar");
    bar.setAttribute("aria-label", "Graph pan and zoom");
    const label = el("span", "fw5-pz-pct", "100%");
    const btn = (text, aria, fn) => { const b = el("button", "fw5-pz-btn", text); b.type = "button"; b.setAttribute("aria-label", aria); b.title = aria; b.addEventListener("click",
      () => { const pz = getPz(); if (pz) { fn(pz); onChange(); } }); return b; };
    bar.append(
      btn("−", "Zoom out", (pz) => pz.zoomOut()),
      label,
      btn("+", "Zoom in", (pz) => pz.zoomIn()),
      btn("Fit All", "Fit all nodes", (pz) => pz.fitAll()),
      btn("Reset", "Reset pan and zoom", (pz) => pz.reset())
    );
    return { bar, label };
  }
  function initPrimaryGraph() {
    const svg = $("fwxGraphSvg");
    const vp = svg && svg.querySelector(".fwx-graph-vp");
    if (!svg || !vp) return;
    if (primary.pz && primary.pzSvg === svg && primary.pzVp === vp && svg.isConnected) return;
    if (primary.pz) { safe(() => primary.pz.destroy(), "pan/zoom reset"); primary.pz = null; }
    if (primary.pzBar) { primary.pzBar.remove(); primary.pzBar = null; }
    primary.pz = PRO.attachObsidianPanZoom(svg, vp);
    if (!primary.pz) return;
    primary.pzSvg = svg;
    primary.pzVp = vp;
    const pane = svg.closest(".fwx-viz-pane");
    const ctl = pzControls(() => primary.pz, () => zoomLabel(primary.pz, primary.pzLabel));
    primary.pzLabel = ctl.label;
    primary.pzBar = ctl.bar;
    if (pane) pane.insertBefore(ctl.bar, pane.firstChild);
    const sync = () => zoomLabel(primary.pz, primary.pzLabel);
    svg.addEventListener("wheel", () => requestAnimationFrame(sync), { passive: true });
    svg.addEventListener("pointerup", sync);
    svg.addEventListener("dblclick", () => requestAnimationFrame(sync));
  }
  function syncPrimaryPulse(mode) {
    const host = $("fw5PulseHost");
    const pane = host && host.closest(".fwx-viz-pane");
    if (mode === "pulse" && host) {
      if (!primary.pulse) primary.pulse = PRO.mountAbstractPulse(host, telemetry);
      window.__fw5PulseOn = !!primary.pulse;
    } else if (primary.pulse) {
      primary.pulse.destroy();
      primary.pulse = null;
      window.__fw5PulseOn = false;
    }
    if (pane) pane.classList.toggle("fw5-pulse-on", !!primary.pulse);
  }
  function syncPrimaryRag() {
    const host = $("fw5RagDir");
    if (!host) return;
    const d = snapshot();
    const rag = d && d.rag_server && typeof d.rag_server === "object" ? d.rag_server : null;
    if (!primary.rag) primary.rag = (window.FW_RAG_VISUAL ? window.FW_RAG_VISUAL.mount : PRO.mountRagDirectory)(host, rag);
    else primary.rag.update(rag);
    const pane = host.closest(".fwx-viz-pane");
    if (pane) pane.classList.toggle("fw5-rag-on", !!primary.rag);
  }
  function initHeader() {
    if (primary.select) return true;
    const head = document.querySelector("#orb-title-bar .orb-stage-header-actions");
    const w = W3();
    if (!head || !w || typeof w.setViz !== "function") return false;
    const wrap = el("div", "fw5-viz-head");
    wrap.dataset.minId = "wave5-viz-controls";
    const select = el("select", "orb-bar-select fw5-viz-select");
    select.id = "fw5VizModeSelect";
    select.setAttribute("aria-label", "Visualizer mode");
    select.title = "Visualizer mode";
    CFG5.primaryModes.forEach(([id, label]) => { const o = el("option", "", label); o.value = id; select.append(o); });
    select.value = w.state().viz;
    select.addEventListener("change", () => { w.setViz(select.value, true); });
    const dup = el("button", "fw5-dup-btn", "+ Duplicate");
    dup.type = "button";
    dup.id = "fw5VizDuplicateBtn";
    dup.title = "Open another independent Visualizer tile (up to " + CFG5.limit + ")";
    dup.addEventListener("click", () => { const t = addTile(nextMode(), true); if (t) t.select.focus(); });
    wrap.append(select, dup);
    const lock = $("orb-btn-auto");
    if (lock && lock.parentElement === head) lock.after(wrap); else head.insertBefore(wrap, head.firstChild);
    primary.select = select;
    primary.dup = dup;
    return true;
  }
  function onMode(mode) {
    safe(initPrimaryGraph, "pan/zoom");
    if (primary.select && primary.select.value !== mode) primary.select.value = mode;
    const titleBar = primary.select && $("orb-title-bar");
    if (titleBar) titleBar.dataset.fw5Mode = mode;
    syncPrimaryPulse(mode);
    if (mode === "rag") syncPrimaryRag();
    if (mode === "graph") requestAnimationFrame(() => zoomLabel(primary.pz, primary.pzLabel));
    writeStore();
  }

  /* ═════════ Duplicate tiles (inlined FW_MULTI_VISUALIZER, upgraded with Pro views) ═════════ */
  const tiles = [];
  const history = [];
  let model = null;
  let grid = null;
  let dragging = null;
  const accent = "#38bdf8", green = "#34d399", violet = "#a78bfa";

  function derive(d) {
    const range = d.token_economics && d.token_economics.by_range && d.token_economics.by_range["24h"];
    const daily = range && range.available === false ? null : range;
    const gates = d.gate_queue && d.gate_queue.available === false ? null : d.gate_queue;
    return {
      providers: [["claude", "Claude"], ["codex", "Codex"], ["gemini", "Gemini"]].flatMap(([id, label]) => {
        const p = d.providers && d.providers[id];
        return p && typeof p === "object" ? [[label, numOrNull(p.session_pct)]] : [];
      }),
      worktrees: countOf(d.worktrees),
      partialWorktrees: d.worktrees?.ok === false && d.worktrees?.items?.length > 0,
      running: countOf(gates && gates.running),
      queued: countOf(gates && gates.queued),
      open: numOrNull(d.open_prs && d.open_prs.count) != null ? d.open_prs.count : countOf(d.open_prs && d.open_prs.items),
      merged: numOrNull(d.merged_prs && d.merged_prs.count) != null ? d.merged_prs.count : countOf(d.merged_prs && d.merged_prs.items),
      tokens: numOrNull(daily && daily.processed_tokens),
      cache: numOrNull(daily && daily.cache_hit_pct) != null ? daily.cache_hit_pct : numOrNull(d.token_economics && d.token_economics.totals && d.token_economics.totals.cache_hit_pct),
      rag: d.rag_server && typeof d.rag_server === "object" ? d.rag_server : null
    };
  }

  function renderGraph(tile) {
    const w = W3();
    const d = snapshot();
    if (!w || typeof w.buildGraphModel !== "function") return;
    const KIND_COLOR = w.KIND_COLOR || {};
    const KIND_LABEL = w.KIND_LABEL || {};
    const G = (w.config && w.config.graph) || { charge: 900, spring: 0.04, center: 0.014, damping: 0.84, catLen: 78, itemLen: 46, pad: 24, minDist2: 24, alphaDecay: 0.96, alphaMin:
      0.02, reheat: 0.35, staticTicks: 140 };
    const hash = (s) => { let h = 2166136261; for (let i = 0; i < s.length; i++) { h ^= s.charCodeAt(i); h = Math.imul(h, 16777619); } return (h >>> 0) / 4294967296; };
    const reduced = !!(window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches);
    const modelData = w.buildGraphModel(d);

    let gstate = tile.graphState;
    let svg = tile.body.querySelector("svg.fwx-graph");
    if (!gstate || !svg) {
      if (tile.raf) { cancelAnimationFrame(tile.raf); tile.raf = 0; }
      if (tile.pz) { tile.pz.destroy(); tile.pz = null; }
      if (tile.mo) { tile.mo.disconnect(); tile.mo = null; }
      tile.body.replaceChildren();
      const rectW = Math.max(320, tile.body.clientWidth || 480);
      const rectH = Math.max(240, tile.body.clientHeight || 300);
      svg = vec("svg", { class: "fwx-graph", viewBox: "0 0 " + rectW + " " + rectH, role: "img", "aria-label": "Interactive Obsidian entity graph" });
      const vp = vec("g", { class: "fwx-graph-vp" });
      const gl = vec("g", { class: "fwx-gl-layer" });
      const gn = vec("g", { class: "fwx-gn-layer" });
      vp.append(gl, gn);
      svg.append(vp);
      const cap = el("div", "fwx-graph-cap");
      const leg = el("div", "fwx-graph-legend");
      const ctl = pzControls(() => tile.pz, () => zoomLabel(tile.pz, ctl.label));
      tile.body.append(ctl.bar, cap, svg, leg);
      tile.pz = PRO.attachObsidianPanZoom(svg, vp);
      zoomLabel(tile.pz, ctl.label);
      const sync = () => zoomLabel(tile.pz, ctl.label);
      svg.addEventListener("wheel", () => requestAnimationFrame(sync), { passive: true });
      svg.addEventListener("pointerup", sync);
      svg.addEventListener("dblclick", () => requestAnimationFrame(sync));
      gstate = { nodes: new Map(), links: [], adj: new Map(), alpha: 1, w: rectW, h: rectH, drag: null, hot: null, built: false, svg, vp, gl, gn, cap, leg };
      tile.graphState = gstate;
    } else {
      const rectW = Math.max(320, tile.body.clientWidth || gstate.w || 480);
      const rectH = Math.max(240, tile.body.clientHeight || gstate.h || 300);
      if (rectW !== gstate.w || rectH !== gstate.h) {
        gstate.w = rectW;
        gstate.h = rectH;
        gstate.svg.setAttribute("viewBox", "0 0 " + rectW + " " + rectH);
      }
    }

    const keep = new Map();
    const cx = gstate.w / 2, cy = gstate.h / 2;
    modelData.nodes.forEach((n) => {
      const old = gstate.nodes.get(n.id);
      if (old) { Object.assign(old, { kind: n.kind, cat: n.cat, label: n.label, r: n.r, title: n.title, status: n.status }); keep.set(n.id, old); return; }
      const parentId = (modelData.links.find((l) => l[0] === n.id) || [])[1];
      const parent = parentId && (keep.get(parentId) || gstate.nodes.get(parentId));
      const a = hash(n.id) * Math.PI * 2, rr = 30 + hash(n.id + "r") * 60;
      const copy = Object.assign({}, n, { x: (parent ? parent.x : cx) + Math.cos(a) * rr, y: (parent ? parent.y : cy) + Math.sin(a) * rr, vx: 0, vy: 0 });
      keep.set(copy.id, copy);
    });
    const changed = keep.size !== gstate.nodes.size || modelData.links.length !== gstate.links.length || [...keep.keys()].some((k) => !gstate.nodes.has(k));
    gstate.nodes = keep;
    gstate.links = modelData.links.filter((l) => keep.has(l[0]) && keep.has(l[1]));
    gstate.adj = new Map();
    gstate.nodes.forEach((_, id) => gstate.adj.set(id, new Set([id])));
    gstate.links.forEach(([a, b]) => { gstate.adj.get(a).add(b); gstate.adj.get(b).add(a); });

    const paintPositions = () => {
      gstate.gl.querySelectorAll(".fwx-gl").forEach((l) => {
        const a = gstate.nodes.get(l.dataset.a), b = gstate.nodes.get(l.dataset.b);
        if (!a || !b) return;
        l.setAttribute("x1", a.x.toFixed(1)); l.setAttribute("y1", a.y.toFixed(1));
        l.setAttribute("x2", b.x.toFixed(1)); l.setAttribute("y2", b.y.toFixed(1));
      });
      gstate.gn.querySelectorAll(".fwx-gn").forEach((g) => {
        const n = gstate.nodes.get(g.dataset.id);
        if (n) g.setAttribute("transform", "translate(" + n.x.toFixed(1) + " " + n.y.toFixed(1) + ")");
      });
    };
    const tick = () => {
      const arr = [...gstate.nodes.values()];
      const a = gstate.alpha;
      for (let i = 0; i < arr.length; i++) {
        const p = arr[i];
        for (let j = i + 1; j < arr.length; j++) {
          const q = arr[j];
          let dx = p.x - q.x, dy = p.y - q.y;
          const d2 = Math.max(dx * dx + dy * dy, G.minDist2);
          const f = G.charge * a / d2;
          const dist = Math.sqrt(d2);
          dx /= dist; dy /= dist;
          p.vx += dx * f; p.vy += dy * f; q.vx -= dx * f; q.vy -= dy * f;
        }
      }
      gstate.links.forEach(([ia, ib]) => {
        const p = gstate.nodes.get(ia), q = gstate.nodes.get(ib);
        const len = p.kind === "cat" || q.kind === "cat" ? (p.kind === "core" || q.kind === "core" ? G.catLen : G.itemLen) : G.catLen;
        const dx = q.x - p.x, dy = q.y - p.y;
        const dist = Math.max(1, Math.hypot(dx, dy));
        const f = (dist - len) * G.spring * a;
        const fx = dx / dist * f, fy = dy / dist * f;
        p.vx += fx; p.vy += fy; q.vx -= fx; q.vy -= fy;
      });
      const tcx = gstate.w / 2, tcy = gstate.h / 2;
      arr.forEach((n) => {
        if (n.fx != null) { n.x = n.fx; n.y = n.fy; n.vx = 0; n.vy = 0; return; }
        n.vx += (tcx - n.x) * G.center * a; n.vy += (tcy - n.y) * G.center * a;
        n.vx *= G.damping; n.vy *= G.damping;
        n.x = Math.min(gstate.w - G.pad, Math.max(G.pad, n.x + n.vx));
        n.y = Math.min(gstate.h - G.pad, Math.max(G.pad, n.y + n.vy));
      });
      gstate.alpha *= G.alphaDecay;
    };
    const isTileVisible = () => {
      if (!tile.card.isConnected || tile.mode !== "graph" || document.hidden) return false;
      const tabPanel = tile.card.closest ? tile.card.closest(".tab-panel") : null;
      return !tabPanel || tabPanel.classList.contains("is-active");
    };
    const kickTile = () => {
      if (tile.raf || reduced || !isTileVisible()) return;
      const step = () => {
        tile.raf = 0;
        if (!isTileVisible()) return;
        if (gstate.alpha <= G.alphaMin && !gstate.drag) return;
        tick();
        paintPositions();
        tile.raf = requestAnimationFrame(step);
      };
      tile.raf = requestAnimationFrame(step);
    };
    const spot = (id) => {
      gstate.hot = id || null;
      const near = id ? gstate.adj.get(id) : null;
      gstate.svg.classList.toggle("is-spot", !!near);
      gstate.gn.querySelectorAll(".fwx-gn").forEach((g) => g.classList.toggle("is-hot", !!near && near.has(g.dataset.id)));
      gstate.gl.querySelectorAll(".fwx-gl").forEach((l) => l.classList.toggle("is-hot", !!near && (l.dataset.a === id || l.dataset.b === id)));
    };
    const svgPt = (ev) => {
      const m = (gstate.vp || gstate.svg).getScreenCTM();
      if (!m) return { x: 0, y: 0 };
      const p = new DOMPoint(ev.clientX, ev.clientY).matrixTransform(m.inverse());
      return { x: p.x, y: p.y };
    };
    const dragNode = (ev, id, g) => {
      if (ev.button !== 0) return;
      const n = gstate.nodes.get(id);
      if (!n) return;
      ev.preventDefault();
      ev.stopPropagation();
      gstate.drag = id;
      spot(id);
      try { g.setPointerCapture(ev.pointerId); } catch (_) {}
      const move = (e) => {
        const p = svgPt(e);
        n.fx = Math.min(gstate.w - G.pad, Math.max(G.pad, p.x));
        n.fy = Math.min(gstate.h - G.pad, Math.max(G.pad, p.y));
        gstate.alpha = Math.max(gstate.alpha, G.reheat);
        if (reduced) { tick(); paintPositions(); } else kickTile();
      };
      const up = () => {
        g.removeEventListener("pointermove", move);
        g.removeEventListener("pointerup", up);
        g.removeEventListener("pointercancel", up);
        n.fx = null; n.fy = null;
        gstate.drag = null;
        gstate.alpha = Math.max(gstate.alpha, G.reheat / 2);
        kickTile();
      };
      g.addEventListener("pointermove", move);
      g.addEventListener("pointerup", up);
      g.addEventListener("pointercancel", up);
    };

    gstate.gl.textContent = "";
    gstate.links.forEach(([a, b]) => {
      const line = vec("line", { class: "fwx-gl" });
      line.dataset.a = a; line.dataset.b = b;
      gstate.gl.appendChild(line);
    });
    const existing = new Map([...gstate.gn.children].map((g) => [g.dataset.id, g]));
    existing.forEach((g, id) => { if (!gstate.nodes.has(id)) g.remove(); });
    gstate.nodes.forEach((n, id) => {
      let g = existing.get(id);
      if (!g) {
        g = vec("g", { class: "fwx-gn", tabindex: "0" });
        g.dataset.id = id;
        g.appendChild(vec("circle"));
        g.appendChild(vec("text"));
        g.appendChild(vec("title"));
        g.addEventListener("pointerenter", () => { if (!gstate.drag) spot(id); });
        g.addEventListener("pointerleave", () => { if (!gstate.drag) spot(null); });
        g.addEventListener("focus", () => spot(id));
        g.addEventListener("blur", () => spot(null));
        g.addEventListener("pointerdown", (ev) => dragNode(ev, id, g));
        gstate.gn.appendChild(g);
      }
      g.dataset.kind = n.kind;
      g.dataset.status = n.status || "";
      const c = g.children[0];
      c.setAttribute("r", n.r);
      c.setAttribute("fill", n.kind === "cat" ? KIND_COLOR[n.cat] || KIND_COLOR.cat : KIND_COLOR[n.kind]);
      const t = g.children[1];
      const rawLbl = String(n.label || "");
      t.textContent = rawLbl.length > 20 ? (rawLbl.slice(0, 19) + "…") : rawLbl;
      t.setAttribute("x", n.r + 4);
      t.setAttribute("y", 4);
      g.children[2].textContent = n.title || n.label;
      g.setAttribute("aria-label", n.title || n.label);
    });

    const counts = {};
    gstate.nodes.forEach((n) => { if (n.kind !== "core" && n.kind !== "cat") counts[n.kind] = (counts[n.kind] || 0) + 1; });
    gstate.cap.textContent = !d ? "Waiting for live data…" :
      gstate.nodes.size <= 1 ? "No live entities right now" :
      gstate.nodes.size + " nodes · " + gstate.links.length + " links · live · hover a node to spotlight its neighbours, drag to arrange";
    gstate.leg.replaceChildren();
    Object.keys(KIND_LABEL).filter((k) => counts[k]).forEach((k) => {
      const span = el("span");
      const dot = el("i");
      dot.style.background = KIND_COLOR[k] || "";
      span.append(dot, document.createTextNode(KIND_LABEL[k]));
      gstate.leg.append(span);
    });
    if (gstate.hot && !gstate.nodes.has(gstate.hot)) gstate.hot = null;
    spot(gstate.hot);
    if (changed || !gstate.built) gstate.alpha = 1;
    gstate.built = true;
    if (reduced) { for (let i = 0; i < G.staticTicks && gstate.alpha > G.alphaMin; i++) tick(); paintPositions(); }
    else { paintPositions(); kickTile(); }
  }
  function renderCharts(tile) {
    const w = W3();
    if (w && typeof w.renderChartsInto === "function") {
      let box = tile.body.querySelector(".fwx-charts");
      if (!box) { tile.body.replaceChildren(); box = el("div", "fwx-charts"); tile.body.append(box); }
      w.renderChartsInto(box);
      return;
    }
    tile.body.replaceChildren();
    [["Processed tokens (24h)", "tokens", accent, ""], ["Worktrees", "worktrees", violet, ""], ["Cache hit", "cache", green, "%"]].forEach(([label, field, color, unit]) => {
      const row = el("div", "fw5-chart");
      row.append(el("strong", "", label), el("span", "", fmt(model[field], unit)));
      const svg = vec("svg", { viewBox: "0 0 240 35", role: "img", "aria-label": label + " over recent snapshots" });
      const max = Math.max(1, ...history.map((s) => s[field] || 0));
      const step = 240 / Math.max(history.length, 1);
      history.forEach((s, i) => {
        const v = s[field];
        if (v == null) return;
        const h = Math.max(1, 34 * v / max);
        const bar = vec("rect", { x: i * step, y: 35 - h, width: Math.min(step * 0.75, 36), height, fill: color });
        const tt = vec("title");
        tt.textContent = fmt(v, unit);
        bar.append(tt);
        svg.append(bar);
      });
      row.append(svg);
      tile.body.append(row);
    });
  }
