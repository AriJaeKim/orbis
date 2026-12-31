"use strict";
// Force-directed dashboard graph. Read the mount lazily after DOMContentLoaded.
const createFleetGraph = ({
  $, esc, num, unknown, reducedMotion, kick, getMount,
  CFG, KIND_LABEL, KIND_COLOR, FWX_W3_DEMO, state
}) => {
  /* ═════════ Derived live metrics ═════════ */
  function normalizeWorktrees(raw) {
    if (typeof window !== "undefined" && window.fwNormalizeWorktrees) return window.fwNormalizeWorktrees(raw);
    if (Array.isArray(raw)) return { items: raw, total: raw.length, partial: false, unavailable: false };
    if (raw && typeof raw === "object" && Array.isArray(raw.items)) {
      const partial = raw.ok === false && raw.items.length > 0;
      const unavailable = raw.ok === false && raw.items.length === 0;
      const total = unavailable ? null : (num(raw.total_count) != null ? num(raw.total_count) : raw.items.length);
      return { items: unavailable ? null : raw.items, total, partial, unavailable };
    }
    return { items: null, total: null, partial: false, unavailable: true };
  }
  function activeAgents(d) {
    const wt = normalizeWorktrees(d && d.worktrees);
    const list = wt.items || [];
    const ref = Date.parse(d && d.generated_at) || Date.now();
    return list.filter((w) => {
      const t = Date.parse(w && (w.modified_at || w.updated_at));
      return isFinite(t) && ref - t <= CFG.agentActiveMin * CFG.msPerMin;
    });
  }
  function gateLists(d) {
    const g = d && d.gate_queue && typeof d.gate_queue === "object" ? d.gate_queue : {};
    return { running: Array.isArray(g.running) ? g.running : [], queued: Array.isArray(g.queued) ? g.queued : [], available: g.available !== false && !!d.gate_queue };
  }
  function rangeEntry(d, range) {
    const te = d && d.token_economics;
    const br = te && te.by_range && te.by_range[range];
    return br && br.available !== false && num(br.processed_tokens) != null ? br : null;
  }
  function metrics(d) {
    const agents = activeAgents(d);
    const gl = gateLists(d);
    const r24 = rangeEntry(d, "24h");
    const days = r24 && r24.window && num(r24.window.days_covered) ? r24.window.days_covered : 1;
    const tpm = r24 ? r24.processed_tokens / (days * CFG.minPerDay) : null;
    const hit = r24 ? num(r24.cache_hit_pct) : num(d && d.token_economics && d.token_economics.totals && d.token_economics.totals.cache_hit_pct);
    const pv = d && d.providers ? ["claude", "codex", "gemini"].map((k) => d.providers[k] && num(d.providers[k].session_pct)).filter((v) => v != null) : [];
    const burn = pv.length ? pv.reduce((s, v) => s + v, 0) / pv.length : null;
    const wt = normalizeWorktrees(d && d.worktrees);
    return {
      throughput: tpm,
      // A partial or truncated listing cannot establish the total active count.
      concurrency: wt.unavailable || wt.partial || wt.total > wt.items.length || !gl.available
        ? null : agents.length + gl.running.length,
      agents: !wt.unavailable ? agents.length : null,
      gateRunning: gl.available ? gl.running.length : null,
      gateQueued: gl.available ? gl.queued.length : null,
      cacheHit: hit,
      burn
    };
  }

  /* ═════════ Obsidian Graph (force-directed, live data only) ═════════ */
  const SVGNS = "http://www.w3.org/2000/svg";
  const graph = { nodes: new Map(), links: [], adj: new Map(), alpha: 1, w: 0, h: 0, sized: false, drag: null, hot: null, built: false };
  function hash(s) { let h = 2166136261; for (let i = 0; i < s.length; i++) { h ^= s.charCodeAt(i); h = Math.imul(h, 16777619); } return (h >>> 0) / 4294967296; }
  function buildGraphModel(d) {
    const nodes = [], links = [];
    if (!d || typeof d !== "object") return { nodes, links };
    nodes.push({ id: "core", kind: "core", label: "Fleet Watch", r: 13, title: "Fleet Watch core" });
    const addCat = (kind, count) => {
      nodes.push({ id: "cat-" + kind, kind: "cat", cat: kind, label: KIND_LABEL[kind] + " (" + count + ")", r: 9, title: KIND_LABEL[kind] + ": " + count });
      links.push(["cat-" + kind, "core"]);
    };
    const add = (kind, id, label, title, status) => { nodes.push({ id, kind, label: String(label).slice(0, 34), r: 6, title, status }); links.push([id, "cat-" + kind]); };
    // Providers: only those present in the live payload.
    const health = (ok) => ok === true ? "up" : ok === false ? "down" : "unknown";
    const provs = [];
    const P = d.providers && typeof d.providers === "object" ? d.providers : {};
    [["claude", "Claude"], ["codex", "Codex"], ["gemini", "Gemini"]].forEach(([k, name]) => {
      const p = P[k];
      if (!p || typeof p !== "object") return;
      const pct = num(p.session_pct);
      provs.push([k, name, name + " · session " + (pct == null ? "unknown" : pct + "%") + (p.ok === false ? " · offline" : ""), health(p.ok)]);
    });
    const S = d.services && typeof d.services === "object" ? d.services : {};
    [["bonsai", "Bonsai"], ["ollama", "Ollama"]].forEach(([k, name]) => {
      const s = S[k];
      if (!s || typeof s !== "object") return;
      provs.push([k, name, name + " · " + health(s.up) + " · latency " + unknown(num(s.latency_ms), (v) => v + " ms"), health(s.up)]);
    });
    if (provs.length) { addCat("provider", provs.length); provs.forEach((p) => add("provider", "prov-" + p[0], p[1], p[2], p[3])); }
    const agents = activeAgents(d);
    if (agents.length) {
      const wt = normalizeWorktrees(d.worktrees);
      addCat("agent", agents.length + (wt.partial || wt.total > wt.items.length ? "+" : ""));
      agents.slice(0, CFG.perBucketMax).forEach((w) => add("agent", "agent-" + w.name, w.name, "Agent worktree " + w.name + " · updated " + (w.modified_at || w.updated_at || "unknown"), "up"));
    }
    const prs = d.open_prs && Array.isArray(d.open_prs.items) ? d.open_prs.items : [];
    if (prs.length) {
      addCat("pr", num(d.open_prs.count) != null ? d.open_prs.count : prs.length);
      prs.slice(0, CFG.perBucketMax).forEach((p) => add("pr", "pr-" + p.number, "#" + p.number + " " + (p.title || ""),
        "PR #" + p.number + " · " + (p.title || "") + (p.isDraft ? " · draft" : ""), p.isDraft ? "draft" : "up"));
    }
    const gl = gateLists(d);
    const gates = gl.running.map((g) => [g, "running"]).concat(gl.queued.map((g) => [g, "queued"]));
    if (gates.length) {
      addCat("gate", gates.length);
      gates.slice(0, CFG.perBucketMax).forEach(([g, st], i) => {
        const id = "gate-" + (g.id != null ? g.id : i);
        add("gate", id, "Gate " + (g.pr != null ? "#" + g.pr : (g.id != null ? g.id : "")) + " " + st,
          "Gate job " + (g.id != null ? g.id : "") + " · PR " + unknown(g.pr) + " · " + st + (g.slot ? " · " + g.slot : ""), st === "running" ? "up" : "draft");
        if (g.pr != null && prs.some((p) => p.number === g.pr)) links.push([id, "pr-" + g.pr]);
      });
    }
    const shipped = d.merged_prs && Array.isArray(d.merged_prs.items) ? d.merged_prs.items : [];
    if (shipped.length) {
      addCat("shipped", num(d.merged_prs.count) != null ? d.merged_prs.count : shipped.length);
      shipped.slice(0, CFG.shippedMax).forEach((p) => add("shipped", "ship-" + p.number, "#" + p.number + " " + (p.title || ""),
        "Shipped PR #" + p.number + " · " + (p.title || "") + (p.mergedAt ? " · " + p.mergedAt : ""), "up"));
    }
    const rag = d.rag_server && typeof d.rag_server === "object" ? d.rag_server : null;
    if (rag) {
      nodes.push({ id: "rag", kind: "rag", label: "RAG Server", r: 10, status: rag.status === "online" ? "up" : rag.status === "offline" ? "down" : "unknown",
        title: "RAG Server · " + unknown(rag.status) + " · docs " + unknown(num(rag.indexed_docs)) + " · chunks " + unknown(num(rag.indexed_chunks)) });
      links.push(["rag", "core"]);
      if (agents.length) links.push(["rag", "cat-agent"]);
    }
    // Agent ↔ PR when the worktree name matches the PR branch.
    agents.slice(0, CFG.perBucketMax).forEach((w) => prs.slice(0, CFG.perBucketMax).forEach((p) => {
      if (p.headRefName && w.name && (p.headRefName === w.name || p.headRefName.endsWith("/" + w.name))) links.push(["agent-" + w.name, "pr-" + p.number]);
    }));
    return { nodes, links };
  }
  function sizeGraph() {
    const svg = $("fwxGraphSvg");
    if (!svg) return;
    const mount = getMount();
    const w = Math.max(320, svg.clientWidth || (mount && mount.clientWidth) || 800);
    const h = Math.max(240, svg.clientHeight || (mount && mount.clientHeight) || 460);
    if (w !== graph.w || h !== graph.h) { graph.w = w; graph.h = h; svg.setAttribute("viewBox", "0 0 " + w + " " + h); }
    graph.sized = true;
  }
  function mountTopology(mount) {
    mount.innerHTML =
      '<div class="fwx-viz-pane" data-pane="graph"><svg class="fwx-graph" id="fwxGraphSvg" role="group" aria-label="Live fleet graph"><g class="fwx-graph-vp"></g></svg>' +
      '<div class="fwx-viz-caption" id="fwxGraphCaption"></div><div class="fwx-graph-legend" id="fwxGraphLegend"></div></div>';
  }
  function renderGraph() {
    const svg = $("fwxGraphSvg");
    if (!svg) return;
    if (!graph.sized) sizeGraph();
    const model = buildGraphModel(state.data);
    const keep = new Map();
    const cx = graph.w / 2, cy = graph.h / 2;
    model.nodes.forEach((n) => {
      const old = graph.nodes.get(n.id);
      if (old) { Object.assign(old, { kind: n.kind, cat: n.cat, label: n.label, r: n.r, title: n.title, status: n.status }); keep.set(n.id, old); return; }
      const parentId = (model.links.find((l) => l[0] === n.id) || [])[1];
      const parent = parentId && (keep.get(parentId) || graph.nodes.get(parentId));
      const a = hash(n.id) * Math.PI * 2, rr = 30 + hash(n.id + "r") * 60;
      n.x = (parent ? parent.x : cx) + Math.cos(a) * rr;
      n.y = (parent ? parent.y : cy) + Math.sin(a) * rr;
      n.vx = 0; n.vy = 0;
      keep.set(n.id, n);
    });
    const changed = keep.size !== graph.nodes.size || model.links.length !== graph.links.length || [...keep.keys()].some((k) => !graph.nodes.has(k));
    graph.nodes = keep;
    graph.links = model.links.filter((l) => keep.has(l[0]) && keep.has(l[1]));
    graph.adj = new Map();
    graph.nodes.forEach((_, id) => graph.adj.set(id, new Set([id])));
    graph.links.forEach(([a, b]) => { graph.adj.get(a).add(b); graph.adj.get(b).add(a); });
    // DOM reconcile
    let gl = svg.querySelector(".fwx-gl-layer"), gn = svg.querySelector(".fwx-gn-layer");
    const vpHost = svg.querySelector(".fwx-graph-vp") || svg;
    if (!gl) { gl = document.createElementNS(SVGNS, "g"); gl.setAttribute("class", "fwx-gl-layer"); vpHost.appendChild(gl); }
    if (!gn) { gn = document.createElementNS(SVGNS, "g"); gn.setAttribute("class", "fwx-gn-layer"); vpHost.appendChild(gn); }
    gl.textContent = "";
    graph.links.forEach(([a, b]) => {
      const line = document.createElementNS(SVGNS, "line");
      line.setAttribute("class", "fwx-gl");
      line.dataset.a = a; line.dataset.b = b;
      gl.appendChild(line);
    });
    const existing = new Map([...gn.children].map((g) => [g.dataset.id, g]));
    existing.forEach((g, id) => { if (!graph.nodes.has(id)) g.remove(); });
    graph.nodes.forEach((n, id) => {
      let g = existing.get(id);
      if (!g) {
        g = document.createElementNS(SVGNS, "g");
        g.setAttribute("class", "fwx-gn");
        g.setAttribute("tabindex", "0");
        g.setAttribute("role", "group");
        g.dataset.id = id;
        g.appendChild(document.createElementNS(SVGNS, "circle"));
        g.appendChild(document.createElementNS(SVGNS, "text"));
        g.appendChild(document.createElementNS(SVGNS, "title"));
        g.addEventListener("pointerenter", () => { if (!graph.drag) spotlight(id); });
        g.addEventListener("pointerleave", () => { if (!graph.drag) spotlight(null); });
        g.addEventListener("focus", () => spotlight(id));
        g.addEventListener("blur", () => spotlight(null));
        g.addEventListener("pointerdown", (ev) => startNodeDrag(ev, id, g));
        gn.appendChild(g);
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
    graph.nodes.forEach((n) => { if (n.kind !== "core" && n.kind !== "cat") counts[n.kind] = (counts[n.kind] || 0) + 1; });
    const cap = $("fwxGraphCaption");
    if (cap) {
      cap.textContent = !state.data ? "Waiting for live data…" :
        graph.nodes.size <= 1 ? "No live entities right now" :
        graph.nodes.size + " nodes · " + graph.links.length + " links · " + (FWX_W3_DEMO ? "sanitized demo data" : "live") + " · hover a node to spotlight its neighbours, drag to arrange";
    }
    const leg = $("fwxGraphLegend");
    if (leg) leg.innerHTML = Object.keys(KIND_LABEL).filter((k) => counts[k]).map((k) => '<span><i style="background:' + KIND_COLOR[k] + '"></i>' + esc(KIND_LABEL[k]) + "</span>").join("");
    if (graph.hot && !graph.nodes.has(graph.hot)) graph.hot = null;
    spotlight(graph.hot);
    if (changed || !graph.built) graph.alpha = 1;
    graph.built = true;
    if (reducedMotion()) { for (let i = 0; i < CFG.graph.staticTicks && graph.alpha > CFG.graph.alphaMin; i++) tickGraph(); paintGraph(); }
    else { paintGraph(); kick(); }
  }
  function tickGraph() {
    const G = CFG.graph;
    const arr = [...graph.nodes.values()];
    const a = graph.alpha;
    for (let i = 0; i < arr.length; i++) {
      const p = arr[i];
      for (let j = i + 1; j < arr.length; j++) {
        const q = arr[j];
        let dx = p.x - q.x, dy = p.y - q.y;
        const d2 = Math.max(dx * dx + dy * dy, G.minDist2);
        const f = G.charge * a / d2;
        const d = Math.sqrt(d2);
        dx /= d; dy /= d;
        p.vx += dx * f; p.vy += dy * f; q.vx -= dx * f; q.vy -= dy * f;
      }
    }
    graph.links.forEach(([ia, ib]) => {
      const p = graph.nodes.get(ia), q = graph.nodes.get(ib);
      const len = p.kind === "cat" || q.kind === "cat" ? (p.kind === "core" || q.kind === "core" ? G.catLen : G.itemLen) : G.catLen;
      const dx = q.x - p.x, dy = q.y - p.y;
      const d = Math.max(1, Math.hypot(dx, dy));
      const f = (d - len) * G.spring * a;
      const fx = dx / d * f, fy = dy / d * f;
      p.vx += fx; p.vy += fy; q.vx -= fx; q.vy -= fy;
    });
    const cx = graph.w / 2, cy = graph.h / 2;
    arr.forEach((n) => {
      if (n.fx != null) { n.x = n.fx; n.y = n.fy; n.vx = 0; n.vy = 0; return; }
      n.vx += (cx - n.x) * G.center * a; n.vy += (cy - n.y) * G.center * a;
      n.vx *= G.damping; n.vy *= G.damping;
      n.x = Math.min(graph.w - G.pad, Math.max(G.pad, n.x + n.vx));
      n.y = Math.min(graph.h - G.pad, Math.max(G.pad, n.y + n.vy));
    });
    graph.alpha *= G.alphaDecay;
  }
  function stepGraph() {
    if (!graph.sized) sizeGraph();
    if (graph.alpha <= CFG.graph.alphaMin && !graph.drag) return false;
    tickGraph();
    paintGraph();
    return true;
  }
  function paintGraph() {
    const svg = $("fwxGraphSvg");
    if (!svg) return;
    svg.querySelectorAll(".fwx-gl").forEach((l) => {
      const a = graph.nodes.get(l.dataset.a), b = graph.nodes.get(l.dataset.b);
      if (!a || !b) return;
      l.setAttribute("x1", a.x.toFixed(1)); l.setAttribute("y1", a.y.toFixed(1));
      l.setAttribute("x2", b.x.toFixed(1)); l.setAttribute("y2", b.y.toFixed(1));
    });
    svg.querySelectorAll(".fwx-gn").forEach((g) => {
      const n = graph.nodes.get(g.dataset.id);
      if (n) g.setAttribute("transform", "translate(" + n.x.toFixed(1) + " " + n.y.toFixed(1) + ")");
    });
  }
  function spotlight(id) {
    graph.hot = id || null;
    const svg = $("fwxGraphSvg");
    if (!svg) return;
    const near = id ? graph.adj.get(id) : null;
    svg.classList.toggle("is-spot", !!near);
    svg.querySelectorAll(".fwx-gn").forEach((g) => g.classList.toggle("is-hot", !!near && near.has(g.dataset.id)));
    svg.querySelectorAll(".fwx-gl").forEach((l) => l.classList.toggle("is-hot", !!near && (l.dataset.a === id || l.dataset.b === id)));
  }
  function svgPoint(ev) {
    const svg = $("fwxGraphSvg");
    const m = (svg.querySelector(".fwx-graph-vp") || svg).getScreenCTM();
    if (!m) return { x: 0, y: 0 };
    const p = new DOMPoint(ev.clientX, ev.clientY).matrixTransform(m.inverse());
    return { x: p.x, y: p.y };
  }
  function startNodeDrag(ev, id, g) {
    if (ev.button !== 0) return;
    const n = graph.nodes.get(id);
    if (!n) return;
    ev.preventDefault();
    ev.stopPropagation();
    graph.drag = id;
    spotlight(id);
    try { g.setPointerCapture(ev.pointerId); } catch (_) {}
    const move = (e) => {
      const p = svgPoint(e);
      n.fx = Math.min(graph.w - CFG.graph.pad, Math.max(CFG.graph.pad, p.x));
      n.fy = Math.min(graph.h - CFG.graph.pad, Math.max(CFG.graph.pad, p.y));
      graph.alpha = Math.max(graph.alpha, CFG.graph.reheat);
      if (reducedMotion()) { tickGraph(); paintGraph(); } else kick();
    };
    const up = () => {
      g.removeEventListener("pointermove", move);
      g.removeEventListener("pointerup", up);
      g.removeEventListener("pointercancel", up);
      n.fx = null; n.fy = null;
      graph.drag = null;
      graph.alpha = Math.max(graph.alpha, CFG.graph.reheat / 2);
      kick();
    };
    g.addEventListener("pointermove", move);
    g.addEventListener("pointerup", up);
    g.addEventListener("pointercancel", up);
  }

  return { mountTopology, graph, spotlight, buildGraphModel, renderGraph, stepGraph, metrics, rangeEntry };
};
