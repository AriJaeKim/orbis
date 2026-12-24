  // Share of processed tokens and of cost per type. A missing field stays null (shown "unknown"), never 0.
  function tokenTypeShares(scope) {
    const s = scope && typeof scope === "object" ? scope : {};
    const t = s.totals && typeof s.totals === "object" ? s.totals : {};
    const complete = t.cost_complete !== false;
    const cost = complete ? s.cost_by_type : s.priced_cost_by_type;
    const costs = cost && typeof cost === "object" ? cost : {};
    const costSum = [...TOKEN_TYPES.map(([, , key]) => costs[key]), costs.unsplit];
    const costTotal = costSum.every(measured) ? costSum.reduce((a, b) => a + b, 0) : null;
    const processed = measured(t.processed_tokens) && t.processed_tokens > 0 ? t.processed_tokens : null;
    const rows = TOKEN_TYPES.map(([label, tokenKey, costKey, color]) => {
      const n = t[tokenKey];
      const tokenPct = processed !== null && measured(n) && n <= processed ? n / processed * MAX_PERCENT : null;
      const costPct = costTotal ? costs[costKey] / costTotal * MAX_PERCENT : null;
      return { key: costKey, label, color, tokens: measured(n) ? n : null, tokenPct, costPct };
    });
    const input = rows[0];
    return { rows, costScope: costTotal ? (complete ? "full" : "partial") : "unknown",
      targetPct: UNCACHED_INPUT_TARGET_PCT,
      overTarget: [input.tokenPct, input.costPct].some(p => p !== null && p > UNCACHED_INPUT_TARGET_PCT) };
  }
  const sharePct = (p) => p === null ? "unknown" : p > 0 && p < 0.1 ? "<0.1%" : p.toFixed(1) + "%";
  function tokenMixPanel(scope) {
    const mix = tokenTypeShares(scope);
    const sec = htmlEl("div", "tok-subsec fwte-mix" + (mix.overTarget ? " is-over-target" : ""));
    sec.dataset.fwteMix = "1";
    sec.append(htmlEl("div", "tok-section-title", "Token mix by type"));
    const head = htmlEl("div", "fwte-mix-row fwte-mix-head");
    head.append(htmlEl("span", "", "Type"), htmlEl("span", "", "Share of tokens"),
      htmlEl("span", "", "Share of cost" + (mix.costScope === "partial" ? " (priced subset)" : "")));
    sec.append(head);
    for (const row of mix.rows) {
      const over = row.key === "input" && mix.overTarget;
      const line = htmlEl("div", "fwte-mix-row" + (over ? " is-over-target" : ""));
      line.dataset.type = row.key;
      const name = htmlEl("span", "fwte-mix-name");
      const dot = htmlEl("span", "tok-split-dot");
      dot.style.background = row.color;
      name.append(dot, htmlEl("span", "", row.label));
      line.append(name, htmlEl("span", "mono", sharePct(row.tokenPct)), htmlEl("span", "mono", sharePct(row.costPct)));
      sec.append(line);
    }
    const input = mix.rows[0];
    const note = input.tokenPct === null && input.costPct === null
      ? "Uncached input share is unknown. Target: " + mix.targetPct + "% or less."
      : mix.overTarget
        ? "Uncached input is above the " + mix.targetPct + "% target (" + sharePct(input.tokenPct) + " of tokens, " +
          sharePct(input.costPct) + " of cost)."
        : "Uncached input is within the " + mix.targetPct + "% target.";
    sec.append(htmlEl("div", "fwte-mix-note" + (mix.overTarget ? " is-over-target" : ""), note));
    return sec;
  }
  /* ---------- assembled chart set ---------- */
  function buildCharts(data, rangeKey) {
    const root = htmlEl("div", "fwte-root");
    root.dataset.fwteCharts = "1";
    if (!data || typeof data !== "object" || data.available === false) {
      root.append(emptyState("unavailable"));
      return root;
    }
    const scope = resolveScope(data, pickRange(data, rangeKey));
    root.append(trendChart(scope));
    root.append(donutChart(scope), comparisonChart(scope));
    return root;
  }
  /* ---------- shared live store: one daemon read (owned by the panel) feeds every mount ---------- */
  let state = { status: "idle", data: null, message: "" };
  let refresher = null;
  const subs = new Set();
  function publish(next) {
    const s = next && typeof next === "object" ? next : {};
    state = { status: s.status || "idle", data: s.status === "ready" ? s.data || null : null, message: typeof s.message === "string" ? s.message : "" };
    for (const fn of Array.from(subs)) { try { fn(state); } catch (_) { /* a broken mount must not block the others */ } }
  }
  function subscribe(fn) { subs.add(fn); return () => subs.delete(fn); }
  function setRefresher(fn) { refresher = typeof fn === "function" ? fn : null; }
  function requestRefresh() { if (refresher) refresher(); return !!refresher; }
  /* A mount owns its own range controls and re-renders whenever the shared state changes. */
  function mount(container, opts) {
    const o = opts && typeof opts === "object" ? opts : {};
    let range = o.range || DEFAULT_RANGE;
    const render = () => {
      const kids = [];
      const data = state.status === "ready" ? state.data : null;
      const have = availableRanges(data);
      const bar = htmlEl("div", "fwte-toolbar");
      const tabs = htmlEl("div", "fwte-range");
      tabs.setAttribute("role", "group");
      tabs.setAttribute("aria-label", "Token economics range");
      if (have.length > 1) {
        range = pickRange(data, range);
        for (const rk of have) {
          const b = htmlEl("button", "fwte-btn" + (rk === range ? " is-active" : ""), rk === "all" ? "All" : rk);
          b.type = "button";
          b.dataset.range = rk;
          b.setAttribute("aria-pressed", String(rk === range));
          b.addEventListener("click", () => { range = rk; render(); });
          tabs.append(b);
        }
      }
      bar.append(tabs);
      const right = htmlEl("span", "fwte-meta");
      if (data && data.window && data.window.since_day && data.window.until_day) right.textContent = data.window.since_day + " → " + data.window.until_day;
      const refresh = htmlEl("button", "fwte-btn", "Refresh");
      refresh.type = "button";
      refresh.dataset.fwteRefresh = "1";
      refresh.disabled = state.status === "off" || state.status === "loading";
      refresh.addEventListener("click", requestRefresh);
      const side = htmlEl("span", "fwte-range");
      side.append(right, refresh);
      bar.append(side);
      kids.push(bar);
      if (state.status === "ready" && data) kids.push(buildCharts(data, range));
      else kids.push(emptyState(state.status, state.message));
      const wrap = htmlEl("div", "fwte-root");
      wrap.append(...kids);
      container.replaceChildren(wrap);
    };
    const off = subscribe(render);
    render();
    return { render, setRange: (r) => { range = r; render(); }, getRange: () => range, destroy: () => { off(); container.replaceChildren(); } };
  }
  /* ---------- Orbis page Visualizer: 3D Orbit | Token Economics ---------- */
  function bindOrbisView() {
    const sw = document.getElementById("orbViewSwitch"), wrap = document.getElementById("orb-stage-wrap");
    const shell = document.getElementById("orbStageShell"), host = document.getElementById("orbTokEconMount");
    const tabOrbit = document.getElementById("orb-view-orbit"), tabEcon = document.getElementById("orb-view-tokecon");
    if (!sw || !wrap || !host || !tabOrbit || !tabEcon) return null;
    let ctl = null, view = "orbit", flowWas = false;
    function setView(next) {
      const on = next === "tokecon";
      if (on === (view === "tokecon")) return view;
      view = on ? "tokecon" : "orbit";
      if (on) {
        flowWas = wrap.classList.contains("is-flowchart");
        if (flowWas) wrap.classList.remove("is-flowchart");
      } else if (flowWas) { wrap.classList.add("is-flowchart"); flowWas = false; }
      wrap.classList.toggle("is-tokecon", on);
      if (shell) shell.dataset.orbView = view;
      host.hidden = !on;
      for (const [btn, key] of [[tabOrbit, "orbit"], [tabEcon, "tokecon"]]) {
        const sel = key === view;
        btn.classList.toggle("is-active", sel);
        btn.setAttribute("aria-selected", String(sel));
        btn.tabIndex = sel ? 0 : -1;
      }
      if (on) { if (!ctl) ctl = mount(host, { range: DEFAULT_RANGE }); else ctl.render(); }
      /* Let the 3D stage re-measure itself after the stage height changes back. */
      try { window.dispatchEvent(new Event("resize")); } catch (_) { /* non-browser host */ }
      return view;
    }
    tabOrbit.addEventListener("click", () => setView("orbit"));
    tabEcon.addEventListener("click", () => setView("tokecon"));
    sw.addEventListener("keydown", (ev) => {
      if (ev.key !== "ArrowLeft" && ev.key !== "ArrowRight") return;
      const next = view === "orbit" ? "tokecon" : "orbit";
      setView(next);
      (next === "orbit" ? tabOrbit : tabEcon).focus();
    });
    return { setView, getView: () => view, getMount: () => ctl };
  }
  const api = {
    SVG_NS, GEOM, THRESH, COLORS, COST_TYPES, MESSAGES, CACHE_HIT_OPTIMAL_GOAL_PCT,
    resolveCacheHitGoalPct, buildCharts, trendChart, donutChart, comparisonChart,
    gaugeChart, emptyState, resolveScope, availableRanges, costOf, publish, subscribe,
    UNCACHED_INPUT_TARGET_PCT, tokenTypeShares, tokenMixPanel,
    getState: () => state, setRefresher, requestRefresh, mount, bindOrbisView,
    orbisView: null
  };
  window.FwTokenEconCharts = api;
  const boot = () => { try { api.orbisView = bindOrbisView(); } catch (err) { console.warn("[FW] token economics orbis view failed", err); } };
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", boot, { once: true }); else boot();
})();
