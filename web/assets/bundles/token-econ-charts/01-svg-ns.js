(() => {
  "use strict";
  /* Reusable, dependency-free SVG chart module for /v1/token-economics.
   * Honest data only: unknown cost is never drawn as $0, partial pricing is badged, and with no daemon payload
   * the charts show an empty state (nothing is ever synthesized). One shared store feeds every mount, so the
   * Token Economics panel and the Orbis visualizer never fetch twice. */
  const SVG_NS = "http://www.w3.org/2000/svg";
  const MAX_PERCENT = 100;
  const CACHE_HIT_OPTIMAL_GOAL_PCT = 90;
  const CACHE_HIT_GOAL_PREF_KEY = "fw_cache_hit_goal_pct";
  const CACHE_HIT_GOAL_MIN_PCT = 1;
  const RANGE_KEYS = ["7d", "30d", "all"];
  const DEFAULT_RANGE = "all";
  const GEOM = Object.freeze({
    trend: Object.freeze({ w: 640, h: 230, padL: 54, padR: 54, padT: 14, padB: 28, barFill: 0.72, barMinPx: 1.5, yTicks: 4, xLabelsMax: 5, lineWidth: 2, markerR: 3.2, unpricedMarkHalf: 3 }),
    donut: Object.freeze({ size: 200, outerR: 88, innerR: 56, sliceGapRad: 0.015, maxGapShare: 0.4 }),
    bars: Object.freeze({ w: 520, rowH: 26, headH: 22, labelW: 150, valueW: 184, barH: 12, topN: 6, labelMaxChars: 22, badgeH: 15, badgeW: 56 }),
    gauge: Object.freeze({
      w: 248, h: 142, r: 70, stroke: 13, padTop: 22, cy: 104, tickIn: 3, tickOut: 4,
      dotR: 2.8, subGap: 26, lblGap: 9, lblLift: 11, lblMinY: 28, edgePct: 15, midCos: 0.25
    })
  });
  const THRESH = Object.freeze({ cacheGood: 80, cacheOk: 50, fullCircleEps: 1e-6, minBarShare: 0.004 });
  const COLORS = Object.freeze({
    input: "#38bdf8", cacheRead: "#34d399", cacheWrite: "#f59e0b", output: "#a78bfa", unsplit: "#94a3b8",
    cost: "#f59e0b", good: "#34d399", ok: "#f59e0b", bad: "#f87171"
  });
  const COST_TYPES = Object.freeze([
    ["Input", "input", COLORS.input],
    ["Cache read", "cache_read", COLORS.cacheRead],
    ["Cache write", "cache_write", COLORS.cacheWrite],
    ["Output", "output", COLORS.output],
    ["Unsplit", "unsplit", COLORS.unsplit]
  ]);
  const MESSAGES = Object.freeze({
    idle: ["Token economics not loaded", "Waiting for the Token & Cache Economics panel to read local telemetry."],
    off: ["Token & Cache Economics is off", "Turn on the Token & Cache Economics switch on the Overview tab to read your local telemetry. Nothing is fetched or estimated until you do."],
    loading: ["Reading local telemetry…", "Waiting for the daemon's /v1/token-economics summary."],
    unavailable: ["Telemetry unavailable", "The daemon has no readable token summary. Charts stay empty instead of showing invented numbers."],
    error: ["Cannot read daemon telemetry", "Check your connection and refresh. No data is shown until the daemon answers."]
  });
  const USD = new Intl.NumberFormat("en-US", { style: "currency", currency: "USD" });
  const measured = (n) => typeof n === "number" && Number.isFinite(n) && n >= 0;
  const money = (n) => (measured(n) ? USD.format(n) : "—");
  const pct = (n) => (measured(n) && n <= MAX_PERCENT ? (Number.isInteger(n) ? String(n) : n.toFixed(1)) + "%" : "—");
  const compact = (n) => {
    if (!measured(n)) return "—";
    if (n >= 1e9) return (n / 1e9).toFixed(2) + "B";
    if (n >= 1e6) return (n / 1e6).toFixed(1) + "M";
    if (n >= 1e3) return (n / 1e3).toFixed(1) + "K";
    return String(Math.round(n));
  };
  const num = (n) => String(Math.round(n * 100) / 100);
  const clip = (s, max) => { const t = String(s == null ? "" : s); return t.length > max ? t.slice(0, max - 1) + "…" : t; };
  /* ---------- tiny DOM helpers (SVG + HTML) ---------- */
  function svgEl(tag, attrs, kids) {
    const n = document.createElementNS(SVG_NS, tag);
    if (attrs) for (const k of Object.keys(attrs)) if (attrs[k] != null) n.setAttribute(k, String(attrs[k]));
    if (kids) for (const kid of kids) if (kid) n.append(kid);
    return n;
  }
  function svgText(text, attrs) { const n = svgEl("text", attrs); n.textContent = text; return n; }
  function svgTitle(text) { const n = svgEl("title"); n.textContent = text; return n; }
  function htmlEl(tag, className, text) {
    const n = document.createElement(tag);
    if (className) n.className = className;
    if (text !== undefined) n.textContent = text;
    return n;
  }
  function svgRoot(w, h, label) {
    return svgEl("svg", { class: "fwte-svg", viewBox: "0 0 " + w + " " + h, role: "img", "aria-label": label, preserveAspectRatio: "xMidYMid meet" });
  }
  /* ---------- honest data model ---------- */
  function resolveScope(data, rangeKey) {
    const d = data && typeof data === "object" ? data : {};
    const r = d.by_range && typeof d.by_range === "object" ? d.by_range[rangeKey] : null;
    if (r && r.totals && typeof r.totals === "object") {
      return {
        totals: r.totals, cost_by_type: r.cost_by_type || null, priced_cost_by_type: r.priced_cost_by_type || null,
        by_provider: Array.isArray(r.by_provider) ? r.by_provider : [], by_model: Array.isArray(r.by_model) ? r.by_model : [],
        daily: Array.isArray(r.daily) ? r.daily : []
      };
    }
    return {
      totals: d, cost_by_type: d.cost_by_type || null, priced_cost_by_type: d.priced_cost_by_type || null,
      by_provider: Array.isArray(d.by_provider) ? d.by_provider : [], by_model: Array.isArray(d.by_model) ? d.by_model : [],
      daily: Array.isArray(d.daily) ? d.daily : []
    };
  }
  function availableRanges(data) {
    const br = data && data.by_range && typeof data.by_range === "object" ? data.by_range : null;
    return br ? RANGE_KEYS.filter((k) => br[k] && br[k].totals) : [];
  }
  function pickRange(data, wanted) {
    const have = availableRanges(data);
    if (!have.length) return DEFAULT_RANGE;
    return have.includes(wanted) ? wanted : (have.includes(DEFAULT_RANGE) ? DEFAULT_RANGE : have[have.length - 1]);
  }
  /* Cost of one row: "full" (complete & measured), "partial" (priced subset only) or "unknown" (never $0). */
  function costOf(row) {
    const t = row && typeof row === "object" ? row : {};
    if (t.cost_complete !== false && measured(t.total_cost_usd)) return { kind: "full", usd: t.total_cost_usd };
    if (t.cost_complete === false && measured(t.priced_cost_usd)) return { kind: "partial", usd: t.priced_cost_usd };
    return { kind: "unknown", usd: null };
  }
  function costText(c) {
    return c.kind === "full" ? money(c.usd) : c.kind === "partial" ? money(c.usd) + " (priced subset)" : "unpriced (cost unknown)";
  }
  function niceCeil(max) {
    if (!(max > 0)) return 1;
    const exp = Math.pow(10, Math.floor(Math.log10(max)));
    const f = max / exp;
    return (f <= 1 ? 1 : f <= 2 ? 2 : f <= 5 ? 5 : 10) * exp;
  }
  const cacheColor = (p) => (!measured(p) ? COLORS.unsplit : p >= THRESH.cacheGood ? COLORS.good : p >= THRESH.cacheOk ? COLORS.ok : COLORS.bad);
  function emptyState(kind, detail) {
    const m = MESSAGES[kind] || MESSAGES.idle;
    const box = htmlEl("div", "fwte-empty");
    box.setAttribute("role", "status");
    box.dataset.state = kind;
    box.append(htmlEl("strong", "", m[0]), document.createTextNode(detail || m[1]));
    return box;
  }
  function card(title, badge) {
    const root = htmlEl("section", "fwte-card");
    const head = htmlEl("div", "fwte-card-head");
    head.append(htmlEl("span", "fwte-title", title));
    if (badge) head.append(htmlEl("span", "fwte-badge", badge));
    root.append(head);
    return root;
  }
  function legend(items) {
    const row = htmlEl("div", "fwte-legend");
    for (const [label, color, shape] of items) {
      const it = htmlEl("span", "fwte-legend-item");
      const sw = htmlEl("span", "fwte-swatch");
      sw.style.background = shape === "ring" ? "transparent" : color;
      if (shape === "ring") { sw.style.border = "2px solid " + color; sw.style.borderRadius = "50%"; }
      if (shape === "line") { sw.style.height = "3px"; }
      if (shape === "gap") { sw.style.background = "transparent"; sw.style.border = "1px dashed " + color; }
      it.append(sw, document.createTextNode(label));
      row.append(it);
    }
    return row;
  }
  function unpricedBadgeText(t) {
    if (t.cost_complete !== false) return "";
    return measured(t.unpriced_pct) ? "partial pricing · " + (t.unpriced_pct < 0.01 ? "<0.01" : t.unpriced_pct.toFixed(t.unpriced_pct < 10 ? 2 : 1)) + "% unpriced" : "partial pricing";
  }
  /* Calendar days the daemon did not report stay as explicit gaps: unknown, never zero. */
  function fillDayGaps(daily) {
    const dayMs = 86400000, maxSpanDays = 3660;
    const byDay = new Map();
    for (const d of daily) {
      if (d && typeof d.day === "string") byDay.set(d.day, d);
    }
    const keys = [...byDay.keys()].sort();
    const at = (key) => (/^\d{4}-\d{2}-\d{2}$/.test(key) ? Date.parse(key + "T00:00:00Z") : NaN);
    const first = at(keys[0] || ""), last = at(keys[keys.length - 1] || "");
    if (!keys.every((k) => Number.isFinite(at(k))) || !((last - first) / dayMs < maxSpanDays)) return keys.map((k) => byDay.get(k));
    const out = [];
    for (let t = first; t <= last; t += dayMs) {
      const key = new Date(t).toISOString().slice(0, 10);
      out.push(byDay.get(key) || { day: key, gap: true });
    }
    return out;
  }
  window.fwTokenEconFillDayGaps = fillDayGaps;
  /* ---------- (a) Daily tokens & cost trend ---------- */
  function trendChart(scope) {
    const G = GEOM.trend;
    const days = fillDayGaps(scope.daily);
    const gaps = days.filter((d) => d.gap).length;
    const c = card("Daily tokens & cost" + (days.length ? " · " + days.length + " days" + (gaps ? " (" + gaps + " not reported)" : "") : ""), unpricedBadgeText(scope.totals || {}));
    if (!scope.daily.length) { c.append(htmlEl("div", "fwte-empty-inline", "No daily rows reported for this range.")); return c; }
    if (!days.length) { c.append(htmlEl("div", "fwte-empty-inline", "No daily rows reported for this range.")); return c; }
    const plotW = G.w - G.padL - G.padR, plotH = G.h - G.padT - G.padB, base = G.padT + plotH;
    const slot = plotW / days.length, barW = Math.max(G.barMinPx, slot * G.barFill);
    const maxTok = niceCeil(Math.max(...days.map((d) => (measured(d.processed_tokens) ? d.processed_tokens : 0)), 0));
    const costs = days.map((d) => (d.gap ? { kind: "gap", usd: null } : costOf(d)));
    const maxCost = niceCeil(Math.max(...costs.map((k) => (k.usd == null ? 0 : k.usd)), 0));
    const anyCost = costs.some((k) => k.usd != null);
    const svg = svgRoot(G.w, G.h, "Daily processed tokens (bars) and USD cost (line) across " + days.length + " days");
    for (let i = 0; i <= G.yTicks; i++) {
      const y = base - (plotH * i) / G.yTicks;
      svg.append(svgEl("line", { class: i === 0 ? "fwte-axis" : "fwte-grid", x1: G.padL, x2: G.w - G.padR, y1: num(y), y2: num(y) }));
      svg.append(svgText(compact((maxTok * i) / G.yTicks), { class: "fwte-text", x: G.padL - 6, y: num(y + 3), "text-anchor": "end" }));
      if (anyCost) svg.append(svgText(money((maxCost * i) / G.yTicks), { class: "fwte-text", x: G.w - G.padR + 6, y: num(y + 3), "text-anchor": "start" }));
    }
    const pts = [];
    days.forEach((d, i) => {
      const x = G.padL + slot * i, cx = x + slot / 2;
      const tok = measured(d.processed_tokens) ? d.processed_tokens : null;
      const h = tok == null ? 0 : Math.max(tok > 0 ? 1 : 0, (tok / maxTok) * plotH);
      const col = svgEl("g", { class: "fwte-col", "data-day": d.day });
      if (d.gap) {
        const gapCol = svgEl("g", { class: "fwte-col fwte-col-gap", "data-day": d.day });
        const gapTip = d.day + " · not reported";
        gapCol.setAttribute("aria-label", gapTip);
        gapCol.append(svgTitle(gapTip));
        gapCol.append(svgEl("rect", { class: "fwte-hit", x: num(x), y: G.padT, width: num(slot), height: num(plotH) }));
        svg.append(gapCol);
        pts.push(null);
        return;
      }
      const tip = d.day + " · " + (tok == null ? "tokens unknown" : compact(tok) + " tok") + " · cache hit " + pct(d.cache_hit_pct) + " · " + costText(costs[i]);
      col.setAttribute("aria-label", tip);
      col.append(svgTitle(tip));
      col.append(svgEl("rect", { class: "fwte-hit", x: num(x), y: G.padT, width: num(slot), height: num(plotH) }));
      if (h > 0) col.append(svgEl("rect", { class: "fwte-bar", x: num(cx - barW / 2), y: num(base - h), width: num(barW), height: num(h) }));
      svg.append(col);
      const k = costs[i];
      if (k.kind === "unknown") {
        const m = G.unpricedMarkHalf;
        svg.append(svgEl("path", { class: "fwte-unpriced-mark", d: "M" + num(cx - m) + " " + num(base - 2 * m - 2) + " L" + num(cx + m) + " " + num(base - 2) + " M" + num(cx + m) +
          " " + num(base - 2 * m - 2) + " L" + num(cx - m) + " " + num(base - 2) }));
        pts.push(null);
      } else {
        pts.push({ x: cx, y: base - (k.usd / maxCost) * plotH, partial: k.kind === "partial" });
      }
    });
    /* Cost line breaks at unknown days instead of dropping to $0. */
    let seg = [];
    const flush = () => { if (seg.length > 1) svg.append(svgEl("path", { class: "fwte-line", stroke: COLORS.cost, d: seg.map((p, i) => (i ? "L" : "M") + num(p.x) + " " + num(
      p.y)).join(" ") })); seg = []; };
    for (const p of pts) { if (p) seg.push(p); else flush(); }
    flush();
    for (const p of pts) {
      if (!p) continue;
      svg.append(svgEl("circle", p.partial
        ? { class: "fwte-dot-partial", cx: num(p.x), cy: num(p.y), r: GEOM.trend.markerR, stroke: COLORS.cost }
        : { cx: num(p.x), cy: num(p.y), r: GEOM.trend.markerR, fill: COLORS.cost }));
    }
    const labelIdx = new Set();
    const n = Math.min(G.xLabelsMax, days.length);
    for (let i = 0; i < n; i++) labelIdx.add(n === 1 ? 0 : Math.round((i * (days.length - 1)) / (n - 1)));
    for (const i of labelIdx) {
      const anchor = i === 0 ? "start" : i === days.length - 1 ? "end" : "middle";
      svg.append(svgText(days[i].day.slice(5), { class: "fwte-text", x: num(G.padL + slot * i + (anchor === "start" ? 0 : anchor === "end" ? slot : slot / 2)), y: G.h - 8, "text-anchor": anchor }));
    }
    c.append(svg);
    const items = [["Tokens (left axis)", "var(--accent, #38bdf8)", "box"]];
    if (anyCost) items.push(["Cost USD (right axis)", COLORS.cost, "line"]);
    if (costs.some((k) => k.kind === "partial")) items.push(["Priced subset only", COLORS.cost, "ring"]);
    if (gaps) items.push(["Blank column: day not reported", "var(--ink-2, #94a3b8)", "gap"]);
    if (costs.some((k) => k.kind === "unknown")) items.push(["× Unpriced day (no cost plotted)", "var(--ink-2, #94a3b8)", "box"]);
    c.append(legend(items));
    return c;
  }
  /* ---------- (b) Cost breakdown donut + legend ---------- */
  function polar(cx, cy, r, a) { return [cx + r * Math.cos(a), cy + r * Math.sin(a)]; }
  function slicePath(cx, cy, rO, rI, a0, a1) {
    const p = (r, a) => polar(cx, cy, r, a).map(num).join(" ");
    if (a1 - a0 >= Math.PI * 2 - THRESH.fullCircleEps) {
      const ring = (r) => "M" + p(r, a0) + " A" + r + " " + r + " 0 1 1 " + p(r, a0 + Math.PI) + " A" + r + " " + r + " 0 1 1 " + p(r, a0) + " Z";
      return ring(rO) + " " + ring(rI);
    }
    const large = a1 - a0 > Math.PI ? 1 : 0;
    return "M" + p(rO, a0) + " A" + rO + " " + rO + " 0 " + large + " 1 " + p(rO, a1) + " L" + p(rI, a1) + " A" + rI + " " + rI + " 0 " + large + " 0 " + p(rI, a0) + " Z";
  }
  function donutChart(scope) {
    const t = scope.totals || {};
    const complete = t.cost_complete !== false;
    const split = complete ? (scope.cost_by_type || scope.priced_cost_by_type) : (scope.priced_cost_by_type || scope.cost_by_type);
    const c = card("Cost by token type" + (complete ? "" : " (priced subset)"), unpricedBadgeText(t));
    const parts = split && typeof split === "object" ? COST_TYPES.map(([label, key, color]) => ({ label, color, v: split[key] })) : [];
    const sum = parts.reduce((a, p) => a + (measured(p.v) ? p.v : 0), 0);
    if (!(sum > 0)) { c.append(htmlEl("div", "fwte-empty-inline", "No cost split reported for this range (cost is unknown, not $0).")); return c; }
    const share = (v) => !measured(v) ? "—" : v > 0 && v / sum < 0.001 ? "<0.1%" : (v / sum * 100).toFixed(1) + "%";
    const G = GEOM.donut, mid = G.size / 2;
    const svg = svgRoot(G.size, G.size, "Cost by token type donut" + (complete ? "" : " (priced subset only)"));
    const slices = parts.filter((p) => measured(p.v) && p.v > 0);
    const gap = slices.length > 1 ? G.sliceGapRad : 0;
    let a = -Math.PI / 2;
    for (const p of slices) {
      const sweep = (p.v / sum) * Math.PI * 2;
      const g = Math.min(gap, sweep * G.maxGapShare);
      const path = svgEl("path", { d: slicePath(mid, mid, G.outerR, G.innerR, a + g / 2, a + sweep - g / 2), fill: p.color, "fill-rule": "evenodd", "data-type": p.label });
      path.append(svgTitle(p.label + ": " + money(p.v) + " · " + share(p.v) + (complete ? "" : " of priced subset")));
      svg.append(path);
      a += sweep;
    }
    svg.append(svgText(money(sum), { class: "fwte-text-big", x: mid, y: mid + 2, "text-anchor": "middle" }));
    svg.append(svgText(complete ? "total" : "priced subset", { class: "fwte-text", x: mid, y: mid + 18, "text-anchor": "middle" }));
    const wrap = htmlEl("div", "fwte-donut-wrap");
    wrap.append(svg);
    const ul = htmlEl("ul", "fwte-donut-legend");
    for (const p of parts) {
      const li = htmlEl("li");
      const sw = htmlEl("span", "fwte-swatch");
      sw.style.background = p.color;
      li.append(sw, htmlEl("span", "", p.label), htmlEl("span", "fwte-num", money(p.v)), htmlEl("span", "fwte-dim", share(p.v)));
      ul.append(li);
    }
    wrap.append(ul);
    c.append(wrap);
    const tips = htmlEl("ul", "tok-split-guide");
    for (const tip of [
      "Cache reuse — keep instructions and tool definitions in the same order.",
      "Uncached input — trim logs and put changing context last.",
      "Output — request a diff or a short answer."
    ]) tips.append(htmlEl("li", "", tip));
    c.append(tips);
    if (!complete && measured(t.unpriced_tokens) && t.unpriced_tokens > 0) {
      c.append(htmlEl("div", "fwte-empty-inline", "Excludes " + compact(t.unpriced_tokens) + " tokens from unpriced models (never treated as $0)."));
    }
    return c;
  }
  /* ---------- (c) Provider & model comparison bars + cache hit gauge ---------- */
  function resolveCacheHitGoalPct(totals) {
    const ok = (v) => measured(v) && v >= CACHE_HIT_GOAL_MIN_PCT && v <= MAX_PERCENT;
    if (totals && ok(totals.cache_hit_goal_pct)) return totals.cache_hit_goal_pct;
    try {
      const raw = window.localStorage?.getItem(CACHE_HIT_GOAL_PREF_KEY);
      const val = raw != null && raw.trim() !== "" ? Number(raw) : NaN;
      if (ok(val)) return val;
    } catch (_) { /* storage unavailable */ }
    return CACHE_HIT_OPTIMAL_GOAL_PCT;
  }
  function gaugeChart(scope) {
    const t = scope.totals || {}, G = GEOM.gauge, cx = G.w / 2, cy = G.cy;
    const goalPct = resolveCacheHitGoalPct(t), goalTxt = "Goal " + pct(goalPct);
    const known = measured(t.cache_hit_pct) && t.cache_hit_pct <= MAX_PERCENT;
    const c = htmlEl("div", "fwte-gauge");
    c.append(htmlEl("span", "fwte-title", "Cache hit rate"));
    const aria = "Cache hit gauge: " + pct(t.cache_hit_pct) + " (" + goalTxt + ")";
    const svg = svgRoot(G.w, G.h, aria);
    const left = [cx - G.r, cy], right = [cx + G.r, cy];
    const arc = (to) => "M" + left.map(num).join(" ")
      + " A" + G.r + " " + G.r + " 0 0 1 " + to.map(num).join(" ");
    const cap = { "stroke-width": G.stroke, "stroke-linecap": "round" };
    svg.append(svgEl("path", { ...cap, class: "fwte-track", d: arc(right) }));
    if (known && t.cache_hit_pct > 0) {
      const th = Math.PI * (1 - t.cache_hit_pct / MAX_PERCENT);
      const end = [cx + G.r * Math.cos(th), cy - G.r * Math.sin(th)];
      svg.append(svgEl("path", {
        ...cap, fill: "none", stroke: cacheColor(t.cache_hit_pct), d: arc(end)
      }));
    }
    const gTh = Math.PI * (1 - goalPct / MAX_PERCENT);
    const cos = Math.cos(gTh), sin = Math.sin(gTh);
    const rIn = G.r - G.stroke / 2 - G.tickIn, rOut = G.r + G.stroke / 2 + G.tickOut;
    const tx = cx + rOut * cos, ty = cy - rOut * sin;
    const goal = svgEl("g", { class: "fwte-goal", "data-goal-pct": num(goalPct) });
    goal.append(svgTitle("Optimal cache-hit target: " + pct(goalPct)));
    goal.append(svgEl("line", {
      class: "fwte-goal-tick", x1: num(cx + rIn * cos),
      y1: num(cy - rIn * sin), x2: num(tx), y2: num(ty)
    }));
    goal.append(svgEl("circle", {
      class: "fwte-goal-dot", cx: num(tx), cy: num(ty), r: G.dotR
    }));
    let anchor = "middle", lx = cx + (rOut + G.lblGap) * cos;
    let ly = cy - (rOut + G.lblGap) * sin;
    if (Math.abs(cos) > G.midCos) {
      const rightSide = cos > 0;
      const edge = rightSide ? goalPct >= MAX_PERCENT - G.edgePct : goalPct <= G.edgePct;
      anchor = rightSide === edge ? "end" : "start";
      lx = edge ? (rightSide ? G.w - 2 : 2) : (rightSide ? tx + 5 : tx - 5);
      ly = edge ? Math.min(ty - G.lblLift, cy - G.lblMinY) : ty - 3;
    }
    goal.append(svgText(goalTxt, {
      class: "fwte-goal-lbl", x: num(lx), y: num(ly), "text-anchor": anchor
    }));
    svg.append(goal);
    svg.append(svgText(pct(t.cache_hit_pct), {
      class: "fwte-text-big", x: cx, y: cy - 10, "text-anchor": "middle"
    }));
    const sub = known ? "of input served from cache" : "unknown (not 0%)";
    svg.append(svgText(sub, {
      class: "fwte-gauge-sub", x: cx, y: cy + G.subGap, "text-anchor": "middle"
    }));
    c.append(svg);
    if (known) {
      const hit = t.cache_hit_pct >= goalPct;
      const cue = hit ? "On target · " + goalTxt : "Below " + pct(goalPct) + " goal";
      c.append(htmlEl("span", "fwte-goal-cue " + (hit ? "is-ok" : "is-low"), cue));
    }
    return c;
  }
  function compareBars(title, rows, labelFn, totalTokens) {
    const G = GEOM.bars;
    const sorted = rows.filter((r) => r && r.totals).slice().sort((a, b) => (measured(b.totals.processed_tokens) ? b.totals.processed_tokens : 0) - (measured(
      a.totals.processed_tokens) ? a.totals.processed_tokens : 0));
    const top = sorted.slice(0, G.topN);
    const g = svgEl("g");
    if (!top.length) return { g, h: 0 };
    const maxTok = Math.max(...top.map((r) => (measured(r.totals.processed_tokens) ? r.totals.processed_tokens : 0)), 1);
    const barX = G.labelW, barMax = G.w - G.labelW - G.valueW;
    g.append(svgText(title + (sorted.length > top.length ? " · top " + top.length + " of " + sorted.length : ""), { class: "fwte-text-strong", x: 0, y: 12 }));
    top.forEach((r, i) => {
      const y = G.headH + i * G.rowH, tt = r.totals, k = costOf(tt);
      const label = labelFn(r), tok = measured(tt.processed_tokens) ? tt.processed_tokens : null;
      const w = tok == null ? 0 : Math.max(tok > 0 ? 2 : 0, (tok / maxTok) * barMax);
      const share = tok != null && measured(totalTokens) && totalTokens > 0 ? (tok / totalTokens * 100).toFixed(1) + "%" : "—";
      const row = svgEl("g", { class: "fwte-row" });
      row.append(svgTitle(label + " · " + (tok == null ? "tokens unknown" : compact(tok) + " tok (" + share + ")") + " · cache hit " + pct(tt.cache_hit_pct) + " · " + costText(k) +
        (k.kind !== "full" && measured(tt.unpriced_tokens) ? " · " + compact(tt.unpriced_tokens) + " unpriced tokens" : "")));
      row.append(svgText(clip(label, G.labelMaxChars), { class: "fwte-text-strong", x: 0, y: y + G.barH }));
      row.append(svgEl("rect", { class: "fwte-hbar-track", x: barX, y: y + 2, width: barMax, height: G.barH, rx: 3 }));
      if (w > 0) row.append(svgEl("rect", { class: "fwte-hbar", x: barX, y: y + 2, width: num(w), height: G.barH, rx: 3 }));
      const vx = barX + barMax + 8;
      row.append(svgText(compact(tok) + " · " + pct(tt.cache_hit_pct), { class: "fwte-text", x: vx, y: y + G.barH }));
      const cx = G.w;
      if (k.kind === "unknown") {
        row.append(svgEl("rect", { class: "fwte-badge-rect", x: cx - G.badgeW, y: y + 1, width: G.badgeW, height: G.badgeH, rx: 7 }));
        row.append(svgText("unpriced", { class: "fwte-text", x: cx - G.badgeW / 2, y: y + 12, "text-anchor": "middle" }));
      } else {
        row.append(svgText(money(k.usd) + (k.kind === "partial" ? "*" : ""), { class: "fwte-text-strong", x: cx, y: y + G.barH, "text-anchor": "end" }));
      }
      g.append(row);
    });
    return { g, h: G.headH + top.length * G.rowH };
  }
  function comparisonChart(scope) {
    const G = GEOM.bars, t = scope.totals || {};
    const c = card("Provider & model comparison");
    const total = measured(t.processed_tokens) && t.processed_tokens > 0 ? t.processed_tokens : null;
    const prov = compareBars("By provider", scope.by_provider, (r) => r.provider || "unknown", total);
    const model = compareBars("By model", scope.by_model, (r) => (r.provider ? r.provider + " / " : "") + (r.model || "unknown"), total);
    const body = htmlEl("div", "fwte-compare");
    const bars = htmlEl("div", "fwte-compare-bars");
    if (!prov.h && !model.h) {
      bars.append(htmlEl("div", "fwte-empty-inline", "No provider or model rows reported for this range."));
    } else {
      const gap = 14, totalH = prov.h + (prov.h && model.h ? gap : 0) + model.h;
      const svg = svgRoot(G.w, totalH, "Provider and model comparison by processed tokens, with cache hit and USD cost");
      if (prov.h) svg.append(prov.g);
      if (model.h) { model.g.setAttribute("transform", "translate(0 " + (prov.h + (prov.h ? gap : 0)) + ")"); svg.append(model.g); }
      bars.append(svg);
      const hasPartial = [...scope.by_provider, ...scope.by_model].some((r) => r && r.totals && costOf(r.totals).kind === "partial");
      bars.append(legend([["Bar = processed tokens", "var(--accent, #38bdf8)", "box"], ["Right: cache hit · cost" + (hasPartial ? " (* priced subset)" : ""), "var(--ink-2, #94a3b8)", "box"]]));
    }
    body.append(bars, gaugeChart(scope));
    c.append(body);
    return c;
  }
  /* ---------- token mix by type ---------- */
  const UNCACHED_INPUT_TARGET_PCT = 20;
  const TOKEN_TYPES = Object.freeze([
    ["Uncached input", "uncached_input_tokens", "input", COLORS.input],
    ["Cache read", "cached_input_tokens", "cache_read", COLORS.cacheRead],
    ["Cache write", "cache_write_tokens", "cache_write", COLORS.cacheWrite],
    ["Output", "output_tokens", "output", COLORS.output]
  ]);
