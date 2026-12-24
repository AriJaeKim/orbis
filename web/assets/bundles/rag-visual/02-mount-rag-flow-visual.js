  /* ═════════ Visualizer: 4-stage retrieval flow ═════════ */
  function mountRagFlowVisual(container, ragStatus) {
    ensureStyles();
    const M = CFG.map;
    let status = ragStatus || null;
    let data = null;
    let builtFor = null;
    let timers = [];
    let seq = 0;
    let destroyed = false;
    let lastQuery = "";
    const clusters = new Map();
    const dots = new Map();

    const root = el("div", "frv");
    root.setAttribute("role", "group");
    root.setAttribute("aria-label", "RAG retrieval flow visual");

    const head = el("div", "frv-head");
    const badge = el("span", "frv-badge");
    const facts = el("div", "frv-facts");
    head.append(el("span", "frv-title", "RAG Retrieval Flow"), badge, facts);

    const controls = el("div", "frv-controls");
    const presets = el("div", "frv-presets");
    presets.setAttribute("role", "group");
    presets.setAttribute("aria-label", "Query presets");
    const presetBtns = CFG.presets.map((p) => {
      const b = el("button", "frv-chip", p);
      b.type = "button";
      b.setAttribute("aria-pressed", "false");
      b.addEventListener("click", () => run(p));
      presets.append(b);
      return b;
    });
    const form = el("form", "frv-form");
    const input = el("input", "frv-input");
    input.type = "search";
    input.maxLength = CFG.maxQueryChars;
    input.placeholder = "Trace any query…";
    input.setAttribute("aria-label", "Query to trace through the RAG index");
    const go = el("button", "frv-go", "Trace");
    go.type = "submit";
    form.append(input, go);
    form.addEventListener("submit", (e) => { e.preventDefault(); const q = input.value.trim(); if (q) run(q); });
    controls.append(presets, form);

    const stages = el("div", "frv-stages");
    const s1 = makeStage(1, "Query");
    const s2 = makeStage(2, "Vector Embed");
    const s3 = makeStage(3, "Semantic Cluster Map", "frv-stage-map");
    const s4 = makeStage(4, "Context Window", "frv-stage-ctx");
    stages.append(s1.card, s2.card, s3.card, s4.card);
    const allStages = [s1, s2, s3, s4];

    // Stage 1: query orb
    const qSvg = sv("svg", { viewBox: "0 0 220 112", role: "img", "aria-label": "Query" }, "frv-svg");
    const qRings = sv("g");
    qSvg.append(qRings, sv("circle", { cx: 34, cy: 46, r: 22 }, "frv-orb"), sv("circle", { cx: 31, cy: 43, r: 8 }, "frv-orb-glass"), sv("line", { x1: 37, y1: 49, x2: 44, y2: 56 }, "frv-orb-glass"));
    const qText = stext({ x: 66, y: 40 }, "frv-qtext", "");
    const qSub = stext({ x: 66, y: 56 }, "frv-sub", "");
    const qTerms = sv("g");
    qSvg.append(qText, qSub, qTerms);
    s1.card.append(qSvg);

    // Stage 2: embedding strip
    const eSvg = sv("svg", { viewBox: "0 0 220 112", role: "img", "aria-label": "Query embedding sketch" }, "frv-svg");
    const eBars = sv("g");
    const eSub = stext({ x: 110, y: 106, "text-anchor": "middle" }, "frv-sub", "");
    eSvg.append(sv("line", { x1: 8, y1: 52, x2: 212, y2: 52 }, "frv-axis"), eBars, eSub);
    s2.card.append(eSvg);

    // Stage 3: cluster map
    const mSvg = sv("svg", { viewBox: "0 0 " + M.w + " " + M.h, role: "img", "aria-label": "Semantic cluster map of indexed sources with top-K hits" }, "frv-svg frv-map");
    const gGrid = sv("g"), gCl = sv("g"), gDots = sv("g"), gRings = sv("g"), gRays = sv("g"), gQ = sv("g"), gTip = sv("g", { visibility: "hidden" }, "frv-tip");
    mSvg.append(sv("rect", { x: 0.5, y: 0.5, width: M.w - 1, height: M.h - 1, rx: 12 }, "frv-map-bg"));
    for (let x = 40; x < M.w; x += 40) gGrid.append(sv("line", { x1: x, y1: 4, x2: x, y2: M.h - 4 }, "frv-grid"));
    for (let y = 40; y < M.h; y += 40) gGrid.append(sv("line", { x1: 4, y1: y, x2: M.w - 4, y2: y }, "frv-grid"));
    const tipRect = sv("rect", { rx: 6, height: 20 });
    const tipText = stext({ x: 0, y: 0 }, "", "");
    gTip.append(tipRect, tipText);
    mSvg.append(gGrid, gCl, gDots, gRings, gRays, gQ, gTip);
    s3.card.append(mSvg);

    // Stage 4: context window meter
    const cSvg = sv("svg", { viewBox: "0 0 220 150", role: "img", "aria-label": "Context window token savings" }, "frv-svg");
    const arcD = "M 30 92 A 80 80 0 0 1 190 92";
    const gFg = sv("path", { d: arcD, pathLength: 100, "stroke-dasharray": "0 100" }, "frv-gauge-fg");
    const cBig = stext({ x: 110, y: 82, "text-anchor": "middle" }, "frv-big", "—");
    const cSub = stext({ x: 110, y: 98, "text-anchor": "middle" }, "frv-sub", "token savings vs whole files");
    const kBar = sv("rect", { x: 56, y: 110, width: 0, height: 8, rx: 4 }, "frv-mbar-k");
    const fBar = sv("rect", { x: 56, y: 126, width: 0, height: 8, rx: 4 }, "frv-mbar-f");
    const kLab = stext({ x: 8, y: 118 }, "frv-sub", "Top-K");
    const fLab = stext({ x: 8, y: 134 }, "frv-sub", "Files");
    const kVal = stext({ x: 214, y: 118, "text-anchor": "end" }, "frv-sub", "");
    const fVal = stext({ x: 214, y: 134, "text-anchor": "end" }, "frv-sub", "");
    const cWin = stext({ x: 110, y: 148, "text-anchor": "middle" }, "frv-lat", "");
    cSvg.append(sv("path", { d: arcD }, "frv-gauge-bg"), gFg, cBig, cSub,
      sv("rect", { x: 56, y: 110, width: 110, height: 8, rx: 4 }, "frv-mbar-bg"), sv("rect", { x: 56, y: 126, width: 110, height: 8, rx: 4 }, "frv-mbar-bg"),
      kBar, fBar, kLab, fLab, kVal, fVal, cWin);
    s4.card.append(cSvg);

    const note = el("p", "frv-note",
      "Live: every trace runs a real FTS5 top-K lookup on the local index (latency measured on this PC). Token figures are size-based estimates (≈ " +
        "chars/4); the vector strip is an illustrative 32-of-384-dim sketch. File contents are listed under Fleet → RAG & Stores.");
    root.append(head, controls, stages, note);
    container.replaceChildren(root);

    function later(fn, ms) { timers.push(setTimeout(() => { if (!destroyed) fn(); }, ms)); }
    function clearTimers() { timers.forEach(clearTimeout); timers = []; }

    function renderHead() {
      const [tone, label] = statusTone(status);
      badge.dataset.tone = tone;
      badge.textContent = label;
      facts.replaceChildren();
      const vec = data && Array.isArray(data.collections) ? data.collections.find((c) => c && c.name === "symbols") : null;
      [["files", data ? fmtInt(data.total_files) : "Unknown"], ["chunks", data ? fmtInt(data.total_chunks) : "Unknown"],
        ["vectors", vec ? fmtInt(vec.vectors) : "Unknown"], ["on disk", data ? fmtBytes(data.size_bytes) : "Unknown"]].forEach(([k, v]) => {
        const f = el("span", "frv-fact");
        f.append(el("b", "", v), document.createTextNode(" " + k));
        facts.append(f);
      });
      const dims = vec && isNum(vec.dimensions) ? vec.dimensions + "-d" : "dims Unknown";
      const model = vec && vec.model ? baseName(vec.model) : "model Unknown";
      s2.stat.textContent = dims;
      eSub.textContent = trunc(model, 30) + " · " + dims;
    }

    function showTip(x, y, text) {
      tipText.textContent = text;
      let w = text.length * 5.9 + 14;
      try { const m = tipText.getComputedTextLength(); if (m > 0) w = m + 14; } catch (_e) { /* not rendered yet */ }
      const tx = Math.max(4, Math.min(M.w - w - 4, x - w / 2));
      const ty = y - 30 < 4 ? y + 12 : y - 30;
      tipRect.setAttribute("x", tx); tipRect.setAttribute("y", ty); tipRect.setAttribute("width", w);
      tipText.setAttribute("x", tx + 7); tipText.setAttribute("y", ty + 14);
      gTip.setAttribute("visibility", "visible");
    }
    function hideTip() { gTip.setAttribute("visibility", "hidden"); }

    function buildMap() {
      gCl.replaceChildren(); gDots.replaceChildren(); clusters.clear(); dots.clear();
      clearHits();
      const srcs = data && Array.isArray(data.sources) ? data.sources.filter((s) => s && typeof s.name === "string") : [];
      if (!srcs.length) {
        gCl.append(stext({ x: M.w / 2, y: M.h / 2, "text-anchor": "middle" }, "frv-empty", data ? "Index has no readable sources" : "Index contents Unknown (server unreachable)"));
        return;
      }
      const top = srcs.slice(0, CFG.maxClusters);
      const rest = srcs.slice(CFG.maxClusters);
      const nodes = top.map((s, i) => ({ key: s.name, label: shortSrc(s.name), files: s.files || 0, chunks: s.chunks || 0, hue: CFG.hues[i % CFG.hues.length] }));
      if (rest.length) {
        nodes.push({ key: "__other", label: "other (" + rest.length + ")", files: rest.reduce((a, s) => a + (s.files || 0), 0), chunks: rest.reduce((a, s) => a + (s.chunks || 0),
          0), hue: CFG.hues[CFG.hues.length - 1], members: new Set(rest.map((s) => s.name)) });
      }
      const maxFiles = Math.max(1, ...nodes.map((n) => n.files));
      nodes.forEach((n, i) => {
        n.r = 24 + 46 * Math.sqrt(n.files / maxFiles);
        const ang = i * 2.39996 + 0.6;
        const dist = i === 0 ? 0 : 52 + i * 15;
        n.x = M.w / 2 + Math.cos(ang) * dist * 1.25;
        n.y = M.h / 2 + Math.sin(ang) * dist * 0.85;
      });
      for (let it = 0; it < CFG.relaxIters; it += 1) {
        for (let a = 0; a < nodes.length; a += 1) {
          for (let b = a + 1; b < nodes.length; b += 1) {
            const A = nodes[a], B = nodes[b];
            let dx = B.x - A.x, dy = B.y - A.y;
            const d = Math.hypot(dx, dy) || 0.01;
            const min = A.r + B.r + 6;
            if (d < min) { const push = (min - d) / 2; dx /= d; dy /= d; A.x -= dx * push; A.y -= dy * push; B.x += dx * push; B.y += dy * push; }
          }
        }
        nodes.forEach((n) => {
          n.x += (M.w / 2 - n.x) * 0.02; n.y += (M.h / 2 - n.y) * 0.02;
          n.x = Math.max(n.r + M.pad, Math.min(M.w - n.r - M.pad, n.x));
          n.y = Math.max(n.r + M.pad, Math.min(M.h - n.r - M.pad, n.y));
        });
      }
      nodes.forEach((n) => {
        const g = sv("g", { tabindex: 0, role: "button", "aria-label": n.label + ": " + fmtInt(n.files) + " files, " + fmtInt(n.chunks) + " chunks. Trace this source." }, "frv-cluster");
        g.style.color = n.hue;
        g.append(sv("circle", { cx: n.x.toFixed(1), cy: n.y.toFixed(1), r: n.r.toFixed(1), fill: n.hue, stroke: n.hue }));
        g.append(stext({ x: n.x.toFixed(1), y: (n.y - n.r + 13).toFixed(1), "text-anchor": "middle" }, "frv-cl-label", trunc(n.label, 18)));
        const focus = () => { mSvg.classList.add("focus-cluster"); dotsOf(n.key).forEach((d) => d.node.classList.add("in-focus")); showTip(n.x, n.y - n.r + 4, n.label + " · " +
          fmtInt(n.files) + " files · " + fmtInt(n.chunks) + " chunks"); };
        const blur = () => { mSvg.classList.remove("focus-cluster"); dotsOf(n.key).forEach((d) => d.node.classList.remove("in-focus")); hideTip(); };
        g.addEventListener("pointerenter", focus);
        g.addEventListener("pointerleave", blur);
        g.addEventListener("focus", focus);
        g.addEventListener("blur", blur);
        const trace = () => run(n.key === "__other" ? (rest[0] ? shortSrc(rest[0].name) : "other") : n.label.replace(/[^A-Za-z0-9_]+/g, " ").trim() || n.label);
        g.addEventListener("click", trace);
        g.addEventListener("keydown", (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); trace(); } });
        gCl.append(g);
        n.g = g;
        clusters.set(n.key, n);
      });
      const files = data && Array.isArray(data.files) ? data.files : [];
      files.slice(0, CFG.maxDots).forEach((f, i) => addDot(f.path, f.source, f.chunks, i));
    }
    function clusterFor(source) {
      if (clusters.has(source)) return clusters.get(source);
      const other = clusters.get("__other");
      return other || null;
    }
    function dotsOf(key) {
      const out = [];
      dots.forEach((d) => { if (d.cluster && d.cluster.key === key) out.push(d); });
      return out;
    }
    function addDot(path, source, chunks, idx) {
      if (!path || dots.has(path)) return dots.get(path) || null;
      const c = clusterFor(source);
      if (!c) return null;
      const ang = hash01(path, 7) * Math.PI * 2;
      const dist = Math.sqrt(hash01(path, 13)) * (c.r - 6);
      const x = c.x + Math.cos(ang) * dist, y = c.y + Math.sin(ang) * dist;
      const r = 1.3 + Math.min(2.6, Math.log10((chunks || 0) + 1) * 1.05);
      const node = sv("circle", { cx: x.toFixed(1), cy: y.toFixed(1), r: r.toFixed(2), fill: c.hue }, "frv-dot" + ((idx || 0) % CFG.twinkleEvery === 0 ? " tw" : ""));
      node.style.color = c.hue;
      node.style.animationDelay = (hash01(path, 3) * 3).toFixed(2) + "s";
      node.addEventListener("pointerenter", () => showTip(x, y, baseName(path) + (isNum(chunks) ? " · " + fmtInt(chunks) + " chunks" : "")));
      node.addEventListener("pointerleave", hideTip);
      gDots.append(node);
      const d = { path, x, y, r, node, cluster: c };
      dots.set(path, d);
      return d;
    }
    function clearHits() {
      gRings.replaceChildren(); gRays.replaceChildren(); gQ.replaceChildren();
      mSvg.classList.remove("has-hits");
      dots.forEach((d) => { d.node.classList.remove("is-hit"); d.node.setAttribute("r", d.r.toFixed(2)); });
      clusters.forEach((c) => c.g && c.g.classList.remove("is-active"));
    }

    function renderQuery(q, terms) {
      qText.textContent = "“" + trunc(q, 20) + "”";
      qSub.textContent = terms.length + (terms.length === 1 ? " term → FTS5 + vectors" : " terms → FTS5 + vectors");
      qTerms.replaceChildren();
      let x = 8, y = 70;
      terms.slice(0, 6).forEach((t) => {
        const label = trunc(t, 14);
        const w = label.length * 6.4 + 12;
        if (x + w > 214) { x = 8; y += 20; }
        if (y > 92) return;
        qTerms.append(sv("rect", { x, y, width: w, height: 16, rx: 8 }, "frv-term"), stext({ x: x + 6, y: y + 11.5 }, "frv-term-t", label));
        x += w + 5;
      });
    }
    function renderEmbed(q) {
      eBars.replaceChildren();
      const n = CFG.embedBars, step = 204 / n;
      for (let i = 0; i < n; i += 1) {
        const v = hash01(q.toLowerCase(), i + 1) * 2 - 1;
        const h = Math.max(2, Math.abs(v) * 42);
        const bar = sv("rect", { x: (8 + i * step + 1).toFixed(1), y: v >= 0 ? (52 - h).toFixed(1) : 52, width: (step - 2).toFixed(1), height: h.toFixed(1), rx: 1.5 }, "frv-bar " +
          (v >= 0 ? "pos" : "neg"));
        bar.style.animationDelay = (i * 14) + "ms";
        eBars.append(bar);
      }
    }
    function renderHits(res) {
      clearHits();
      const hits = res && Array.isArray(res.hits) ? res.hits : [];
      if (!res || !res.available) {
        gQ.append(stext({ x: M.w / 2, y: M.h - 14, "text-anchor": "middle" }, "frv-empty", res ? "Index unavailable for this query" : "Probe failed (server unreachable)"));
        s3.stat.textContent = "Unknown";
        return;
      }
      const placed = [];
      hits.forEach((h, i) => {
        const d = addDot(h.path, h.source, null, 1) || null;
        if (d) placed.push({ h, d, rank: i + 1 });
      });
      let qx = M.w / 2, qy = M.h / 2;
      if (placed.length) {
        let sw = 0; qx = 0; qy = 0;
        placed.forEach(({ h, d }) => { const w = isNum(h.score) ? h.score : 0.5; sw += w; qx += d.x * w; qy += d.y * w; });
        qx /= sw; qy /= sw;
        qx = Math.max(16, Math.min(M.w - 16, qx)); qy = Math.max(16, Math.min(M.h - 16, qy));
        mSvg.classList.add("has-hits");
      } else {
        gQ.append(stext({ x: M.w / 2, y: M.h - 14, "text-anchor": "middle" }, "frv-empty", "0 lexical matches for this query"));
      }
      [0, 0.8, 1.6].forEach((delay) => {
        const ring = sv("circle", { cx: qx.toFixed(1), cy: qy.toFixed(1), r: M.ringR }, "frv-ring");
        ring.style.animationDelay = delay + "s";
        gRings.append(ring);
      });
      placed.forEach(({ h, d, rank }, i) => {
        const s = isNum(h.score) ? h.score : 0.5;
        d.node.classList.add("is-hit");
        d.node.setAttribute("r", Math.max(d.r, 3.6).toFixed(2));
        if (d.cluster && d.cluster.g) d.cluster.g.classList.add("is-active");
        const ray = sv("line", { x1: qx.toFixed(1), y1: qy.toFixed(1), x2: d.x.toFixed(1), y2: d.y.toFixed(1), pathLength: 1, "stroke-width": (0.7 + s * 1.6).toFixed(2),
          "stroke-opacity": (0.35 + s * 0.6).toFixed(2) }, "frv-ray");
        ray.style.animationDelay = (i * 60) + "ms";
        const hitLine = sv("line", { x1: qx.toFixed(1), y1: qy.toFixed(1), x2: d.x.toFixed(1), y2: d.y.toFixed(1) }, "frv-ray-hit");
        const tip = "#" + rank + " · sim " + (isNum(h.score) ? h.score.toFixed(2) : "?") + " · ≈" + fmtInt(h.tokens_est) + " tok · " + trunc(baseName(h.path), 26);
        const on = () => { ray.classList.add("is-focus"); showTip(d.x, d.y, tip); };
        const off = () => { ray.classList.remove("is-focus"); hideTip(); };
        hitLine.addEventListener("pointerenter", on); hitLine.addEventListener("pointerleave", off);
        d.node.addEventListener("pointerenter", on); d.node.addEventListener("pointerleave", off);
        gRays.append(ray, hitLine);
        const badgeR = 6.5;
        gQ.append(sv("circle", { cx: (d.x + 7).toFixed(1), cy: (d.y - 7).toFixed(1), r: badgeR }, "frv-rank-bg"), stext({ x: (d.x + 7).toFixed(1), y: (d.y - 3.8).toFixed(1),
          "text-anchor": "middle" }, "frv-rank", rank));
      });
      gQ.append(sv("circle", { cx: qx.toFixed(1), cy: qy.toFixed(1), r: 6 }, "frv-qpt"));
      s3.stat.textContent = placed.length + " hits · " + (isNum(res.latency_ms) ? res.latency_ms.toFixed(1) + " ms" : "Unknown") + (res.cached ? " (cached)" : "");
    }
    function renderMeter(res) {
      const ok = res && res.available && isNum(res.savings_pct_est);
      const pct = ok ? Math.max(0, Math.min(100, res.savings_pct_est)) : 0;
      gFg.setAttribute("stroke-dasharray", pct.toFixed(1) + " 100");
      cBig.textContent = ok ? "−" + pct.toFixed(1) + "%" : "Unknown";
      const k = res && isNum(res.topk_tokens_est) ? res.topk_tokens_est : null;
      const f = res && isNum(res.full_file_tokens_est) ? res.full_file_tokens_est : null;
      const maxW = 110;
      fBar.setAttribute("width", f && f > 0 ? maxW : 0);
      kBar.setAttribute("width", f && f > 0 && k != null ? Math.max(2, (k / f) * maxW).toFixed(1) : 0);
      kVal.textContent = k != null ? "≈" + fmtInt(k) : "Unknown";
      fVal.textContent = f != null ? "≈" + fmtInt(f) : "Unknown";
      cWin.textContent = k != null ? "Top-K fills " + ((k / CFG.ctxWindowTokens) * 100).toFixed(2) + "% of a " + Math.round(CFG.ctxWindowTokens / 1000) + "k window" : "Context use Unknown";
      s4.stat.textContent = ok ? "≈ " + pct.toFixed(0) + "% saved" : "Unknown";
    }

    function run(query) {
      const q = String(query || "").slice(0, CFG.maxQueryChars).trim();
      if (!q || destroyed) return;
      lastQuery = q;
      const my = ++seq;
      clearTimers();
      presetBtns.forEach((b) => b.setAttribute("aria-pressed", String(b.textContent === q)));
      allStages.forEach((s) => s.card.classList.remove("is-hot", "is-done"));
      s1.card.classList.add("is-hot");
      const terms = (q.match(/[A-Za-z0-9_]{2,32}/g) || []).slice(0, 6);
      renderQuery(q, terms);
      s1.stat.textContent = "k=8 · " + terms.length + " terms";
      probe(q).then((res) => {
        if (destroyed || my !== seq) return;
        if (res && isNum(res.k)) s1.stat.textContent = "k=" + res.k + " · " + terms.length + " terms";
        later(() => { s1.card.classList.replace("is-hot", "is-done"); s2.card.classList.add("is-hot"); renderEmbed(q); }, 0);
        later(() => { s2.card.classList.replace("is-hot", "is-done"); s3.card.classList.add("is-hot"); renderHits(res); }, CFG.stageStepMs * 2);
        later(() => { s3.card.classList.replace("is-hot", "is-done"); s4.card.classList.add("is-hot"); renderMeter(res); }, CFG.stageStepMs * 4);
        later(() => { s4.card.classList.replace("is-hot", "is-done"); }, CFG.stageStepMs * 6);
      });
    }

    function applyData(d) {
      if (destroyed) return;
      data = d || null;
      renderHead();
      const sig = data ? String(data.updated_at) + "|" + String(data.total_files) + "|" + String(data.total_chunks) : "none";
      if (sig !== builtFor) {
        builtFor = sig;
        buildMap();
        run(lastQuery || CFG.presets[0]);
      }
    }
    contents.subs.add(applyData);
    renderHead();
    buildMap();
    getContents(false).then(applyData);

    return Object.freeze({
      update(next) {
        status = next && typeof next === "object" ? next : null;
        renderHead();
        getContents(false).then(applyData);
      },
      run,
      destroy() {
        destroyed = true;
        clearTimers();
        contents.subs.delete(applyData);
        if (root.parentElement) root.remove();
      }
    });
  }

