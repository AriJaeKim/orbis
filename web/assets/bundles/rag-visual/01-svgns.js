/* RAG Visual + Fleet. Render with safe DOM methods and keep unknown values distinct from zero. */
(() => {
  "use strict";
  const SVGNS = "http://www.w3.org/2000/svg";
  const STYLE_ID = "fw-rag-visual-styles";
  const CFG = Object.freeze({
    contentsUrl: "/v1/rag/contents",
    syncUrl: "/v1/rag/sync",
    autoSyncChoices: Object.freeze([[0, "Auto-sync: Off"], [60, "Every 1m"], [300, "Every 5m"], [900, "Every 15m"], [3600, "Every 1h"]]),
    msPerSecond: 1000,
    rebuildPollMs: 1000,
    rebuildWaitMs: 75000,
    contentsTtlMs: 30000,
    contentsTimeoutMs: 10000,
    maxQueryChars: 80,
    playgroundQueryChars: 512,
    sourcePathChars: 512,
    maxClusters: 8,
    maxDots: 320,
    twinkleEvery: 4,
    embedBars: 32,
    stageStepMs: 260,
    relaxIters: 80,
    ctxWindowTokens: 200000,
    staleHours: 24,
    fleetPageSize: 150,
    sourceBarsMax: 12,
    presets: ["gate queue", "collab post", "usage meter", "toggle switch", "rag index"],
    hues: ["#38bdf8", "#34d399", "#a78bfa", "#fbbf24", "#f472b6", "#22d3ee", "#fb923c", "#a3e635", "#94a3b8"],
    map: { w: 560, h: 380, pad: 16, ringR: 64 }
  });

  const el = (tag, cls, text) => typeof window !== "undefined" && typeof window.fwElClassText === "function"
    ? window.fwElClassText(tag, cls, text)
    : Object.assign(document.createElement(tag), cls ? { className: cls } : null, text != null ? { textContent: String(text) } : null);
  function sv(tag, attrs, cls) {
    const n = document.createElementNS(SVGNS, tag);
    if (attrs) Object.keys(attrs).forEach((k) => n.setAttribute(k, String(attrs[k])));
    if (cls) n.setAttribute("class", cls);
    return n;
  }
  function stext(attrs, cls, text) { const t = sv("text", attrs, cls); t.textContent = text; return t; }
  const isNum = (v) => typeof v === "number" && isFinite(v);
  const fmtInt = (v) => (isNum(v) ? Math.round(v).toLocaleString() : "Unknown");
  function fmtBytes(v) {
    if (!isNum(v)) return "Unknown";
    const u = ["B", "KB", "MB", "GB"];
    let i = 0, x = v;
    while (x >= 1024 && i < u.length - 1) { x /= 1024; i += 1; }
    return x.toLocaleString(undefined, { maximumFractionDigits: i ? 1 : 0 }) + " " + u[i];
  }
  function fmtAge(iso) {
    const t = Date.parse(iso || "");
    if (!isFinite(t)) return "Unknown";
    const s = Math.max(0, (Date.now() - t) / 1000);
    if (s < 90) return Math.round(s) + "s ago";
    if (s < 5400) return Math.round(s / 60) + "m ago";
    if (s < 172800) return Math.round(s / 3600) + "h ago";
    return Math.round(s / 86400) + "d ago";
  }
  function hash01(s, salt) {
    let h = 2166136261 ^ (salt || 0);
    const str = String(s);
    for (let i = 0; i < str.length; i += 1) { h ^= str.charCodeAt(i); h = Math.imul(h, 16777619); }
    h ^= h >>> 13; h = Math.imul(h, 0x5bd1e995); h ^= h >>> 15;
    return (h >>> 0) / 4294967296;
  }
  const baseName = (p) => String(p || "").split("/").pop();
  const shortSrc = (name) => { const s = String(name || ""); const i = s.indexOf("/"); return i >= 0 ? s.slice(i + 1) : s; };
  const trunc = (s, n) => { const t = String(s || ""); return t.length > n ? t.slice(0, n - 1) + "…" : t; };

  /* ── Shared contents fetch (one in flight, short TTL) ── */
  const contents = { at: 0, checkedAt: 0, error: "", data: null, promise: null, subs: new Set() };
  let liveRag = (window.__fwLastLiveRag && typeof window.__fwLastLiveRag === "object") ? window.__fwLastLiveRag : null;
  const liveRagSubs = new Set();
  function setLiveRag(next) {
    liveRag = next && typeof next === "object" ? next : null;
    window.__fwLastLiveRag = liveRag;
    liveRagSubs.forEach((fn) => { try { fn(liveRag); } catch (err) { console.warn("[FW] live rag sub failed", err); } });
  }
  function normalizeLanguages(raw) {
    if (Array.isArray(raw)) {
      return raw.filter(Boolean).map((l) => ({
        name: String(l.name || l.language || "?"),
        count: isNum(l.files) ? l.files : (isNum(l.count) ? l.count : null)
      }));
    }
    if (raw && typeof raw === "object") {
      return Object.keys(raw)
        .filter((k) => isNum(raw[k]))
        .sort((a, b) => raw[b] - raw[a])
        .map((k) => ({ name: k, count: raw[k] }));
    }
    return [];
  }
  function resolveCollections(src, lr) {
    if (src && Array.isArray(src.collections) && src.collections.length) return src.collections;
    if (src && Array.isArray(src.vector_collections) && src.vector_collections.length) return src.vector_collections;
    if (lr && Array.isArray(lr.vector_collections) && lr.vector_collections.length) return lr.vector_collections;
    return [];
  }
  function getContents(force) {
    if (!force && contents.data && Date.now() - contents.at < CFG.contentsTtlMs) return Promise.resolve(contents.data);
    if (contents.promise) return contents.promise;
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), CFG.contentsTimeoutMs);
    contents.promise = fetch(CFG.contentsUrl + (force ? "?refresh=1" : ""), { cache: "no-store", signal: controller.signal })
      .then((r) => (r.ok ? r.json() : null))
      .then((d) => {
        if (!d || typeof d.available !== "boolean") throw new Error("Invalid RAG status");
        contents.data = d;
        contents.at = Date.now();
        contents.error = "";
      })
      .catch(() => {
        contents.error = controller.signal.aborted ? "Status check timed out" : "Status check failed";
      })
      .finally(() => {
        if (timer && typeof clearTimeout === "function") clearTimeout(timer);
        contents.promise = null;
        contents.checkedAt = Date.now();
        contents.subs.forEach((fn) => { try { fn(contents.data); } catch (err) { console.warn("[FW] rag contents sub failed", err); } });
      })
      .then(() => contents.data);
    return contents.promise;
  }
  async function probe(query) {
    try {
      const { V1_ROUTES } = await import("/assets/generated/v1-routes.js");
      const q = encodeURIComponent(String(query).slice(0, CFG.maxQueryChars));
      const response = await fetch(V1_ROUTES.getRagProbe + "?q=" + q, { cache: "no-store" });
      return response.ok ? await response.json() : null;
    } catch { return null; }
  }

  function ensureStyles() {
    if (document.getElementById(STYLE_ID)) return;
    const st = document.createElement("style");
    st.id = STYLE_ID;
    st.textContent = [
      ".fwx-viz-pane[data-pane='rag'].fw5-rag-on { overflow-y: auto; min-height: 500px; padding: 14px; }",
      ".frv, .frc { --frv-acc: var(--accent, #38bdf8); --frv-ok: #34d399; --frv-vio: #a78bfa; --frv-amb: #fbbf24; --frv-bad: #fb7185; --frv-ink: " +
        "#f1f5f9; --frv-mut: #94a3b8; --frv-line: rgba(148,163,184,.22); --frv-glass: rgba(15,23,42,.62); color: var(--frv-ink); font-size: 13.5px; }",
      ".frv { container-type: inline-size; display: flex; flex-direction: column; gap: 14px; min-width: 0; width: 100%; }",
      "@media (min-width: 900px) { .fwx-viz-pane[data-pane='rag'].fw5-rag-on { min-height: 520px; padding: 18px; } .frv { min-height: 490px; } " +
        ".frv-stages { flex: 1 1 auto; min-height: 390px; } .frv-stage { min-height: 360px; padding: 14px; gap: 10px; } .frv-stage-map { min-height: 390px; } .frv-map { min-height: 340px; } }",
      ".frv-head, .frc-head { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }",
      ".frv-title, .frc-title { font-weight: 700; font-size: 15px; letter-spacing: .01em; margin: 0; }",
      ".frv-badge, .frc-badge { display: inline-flex; align-items: center; gap: 6px; min-height: 24px; padding: 2px 10px; border-radius: 999px; " +
        "font-size: 11px; font-weight: 700; letter-spacing: .06em; text-transform: uppercase; border: 1px solid var(--frv-line); color: var(--frv-mut); background: rgba(148,163,184,.1); }",
      ".frv-badge::before, .frc-badge::before { content: ''; width: 7px; height: 7px; border-radius: 50%; background: currentColor; box-shadow: 0 0 8px currentColor; }",
      ".frv-badge[data-tone='ok'], .frc-badge[data-tone='ok'] { color: var(--frv-ok); border-color: rgba(52,211,153,.4); background: rgba(16,185,129,.13); }",
      ".frv-badge[data-tone='acc'], .frc-badge[data-tone='acc'] { color: var(--frv-acc); border-color: rgba(56,189,248,.4); background: rgba(56,189,248,.12); }",
      ".frv-badge[data-tone='amb'], .frc-badge[data-tone='amb'] { color: var(--frv-amb); border-color: rgba(251,191,36,.4); background: rgba(245,158,11,.13); }",
      ".frv-badge[data-tone='bad'], .frc-badge[data-tone='bad'] { color: var(--frv-bad); border-color: rgba(251,113,133,.4); background: rgba(244,63,94,.13); }",
      ".frv-facts { display: flex; gap: 6px; flex-wrap: wrap; margin-left: auto; }",
      ".frv-fact { font-size: 11.5px; color: var(--frv-mut); padding: 3px 8px; border-radius: 8px; border: 1px solid var(--frv-line); background: " +
        "var(--frv-glass); font-variant-numeric: tabular-nums; }",
      ".frv-fact b { color: var(--frv-ink); font-weight: 650; }",
      ".frv-controls { display: flex; gap: 8px; flex-wrap: wrap; align-items: center; }",
      ".frv-presets { display: flex; gap: 6px; flex-wrap: wrap; }",
      ".frv-chip, .frv-go, .frc-btn { min-height: 40px; padding: 0 14px; border-radius: 12px; border: 1px solid var(--frv-line); background: " +
        "var(--frv-glass); color: var(--frv-ink); font: inherit; font-size: 12.5px; cursor: pointer; transition: border-color .15s, background .15s; }",
      ".frv-chip:hover, .frv-go:hover, .frc-btn:hover { border-color: rgba(56,189,248,.55); }",
      ".frv-chip[aria-pressed='true'] { border-color: var(--frv-acc); background: rgba(56,189,248,.16); box-shadow: 0 0 0 2px rgba(56,189,248,.14), 0 0 18px rgba(56,189,248,.18); }",
      ".frv-chip:focus-visible, .frv-go:focus-visible, .frc-btn:focus-visible, .frv-input:focus-visible, .frc-input:focus-visible, " +
        ".frc-select:focus-visible, .frc-src:focus-visible { outline: 2px solid var(--frv-acc); outline-offset: 2px; }",
      ".frv-form { display: flex; gap: 6px; flex: 1 1 220px; min-width: 0; }",
      ".frv-input, .frc-input, .frc-select { min-height: 40px; min-width: 0; flex: 1 1 auto; padding: 0 12px; border-radius: 12px; border: 1px solid " +
        "var(--frv-line); background: rgba(2,6,23,.55); color: var(--frv-ink); font: inherit; font-size: 13px; }",
      ".frv-go { background: rgba(56,189,248,.16); border-color: rgba(56,189,248,.45); font-weight: 650; }",
      ".frv-stages { display: grid; grid-template-columns: minmax(0,1fr); gap: 12px; }",
      "@container (min-width: 540px) { .frv-stages { grid-template-columns: repeat(2, minmax(0,1fr)); } .frv-stage-map, .frv-stage-ctx { grid-column: 1 / -1; } }",
      "@container (min-width: 960px) { .frv-stages { grid-template-columns: minmax(0,1fr) minmax(0,1fr) minmax(0,2.6fr) minmax(0,1.15fr); gap: 14px; " +
        "} .frv-stage-map, .frv-stage-ctx { grid-column: auto; } }",
      ".frv-stage { position: relative; min-width: 0; display: flex; flex-direction: column; gap: 8px; padding: 12px; border-radius: 14px; border: " +
        "1px solid var(--frv-line); background: linear-gradient(160deg, rgba(30,41,59,.55), rgba(2,6,23,.6)); backdrop-filter: blur(8px); " +
          "-webkit-backdrop-filter: blur(8px); transition: border-color .25s; }",
      ".frv-stage.is-hot { border-color: rgba(56,189,248,.7); box-shadow: 0 0 0 1px rgba(56,189,248,.25), 0 0 26px rgba(56,189,248,.2); }",
      ".frv-stage.is-done { border-color: rgba(52,211,153,.4); }",
      ".frv-stage-head { display: flex; align-items: center; gap: 8px; min-width: 0; }",
      ".frv-num { flex: 0 0 auto; width: 26px; height: 26px; border-radius: 50%; display: grid; place-items: center; font-size: 12px; font-weight: 800; color: #0b1220; background: var(--frv-acc); }",
      ".frv-stage.is-done .frv-num { background: var(--frv-ok); }",
      ".frv-stage-name { font-weight: 700; font-size: 14px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }",
      ".frv-stage-stat { margin-left: auto; font-size: 11.5px; color: var(--frv-mut); font-variant-numeric: tabular-nums; white-space: nowrap; }",
      ".frv-svg { display: block; width: 100%; height: auto; flex: 1 1 auto; overflow: visible; user-select: none; -webkit-user-select: none; }",
      ".frv-stage + .frv-stage::before { content: ''; position: absolute; left: 50%; top: -12px; width: 2px; height: 12px; transform: " +
        "translateX(-50%); background: linear-gradient(var(--frv-acc), transparent); opacity: .7; }",
      "@container (min-width: 540px) { .frv-stage + .frv-stage::before { display: none; } }",
      "@container (min-width: 960px) { .frv-stage + .frv-stage::before { display: block; left: -12px; top: 50%; width: 12px; height: 2px; transform: " +
        "translateY(-50%); background: linear-gradient(90deg, transparent, var(--frv-acc)); } }",
      ".frv-note { font-size: 11px; color: var(--frv-mut); line-height: 1.45; margin: 0; }",
      ".frv-orb { fill: rgba(56,189,248,.16); stroke: var(--frv-acc); stroke-width: 1.5; filter: drop-shadow(0 0 6px rgba(56,189,248,.65)); }",
      ".frv-orb-glass { fill: none; stroke: var(--frv-ink); stroke-width: 2.2; stroke-linecap: round; }",
      ".frv-qtext { fill: var(--frv-ink); font-size: 13px; font-weight: 650; }",
      ".frv-term { fill: rgba(56,189,248,.14); stroke: rgba(56,189,248,.5); }",
      ".frv-term-t { fill: #bae6fd; font-size: 10.5px; font-family: ui-monospace, SFMono-Regular, Consolas, monospace; }",
      ".frv-sub { fill: var(--frv-mut); font-size: 10px; }",
      ".frv-bar { transform-box: fill-box; animation: frv-grow .5s cubic-bezier(.2,.9,.3,1.2) both; }",
      ".frv-bar.pos { fill: var(--frv-acc); transform-origin: 50% 100%; }",
      ".frv-bar.neg { fill: var(--frv-vio); transform-origin: 50% 0%; }",
      "@keyframes frv-grow { from { transform: scaleY(0); opacity: .2; } }",
      ".frv-axis { stroke: rgba(148,163,184,.35); stroke-width: 1; }",
      ".frv-map-bg { fill: rgba(2,6,23,.45); stroke: var(--frv-line); }",
      ".frv-grid { stroke: rgba(148,163,184,.07); stroke-width: 1; }",
      ".frv-cluster { cursor: pointer; outline: none; }",
      ".frv-cluster circle { fill-opacity: .08; stroke-opacity: .35; stroke-width: 1.2; transition: fill-opacity .2s, stroke-opacity .2s; }",
      ".frv-cluster:hover circle, .frv-cluster:focus-visible circle, .frv-cluster.is-active circle { fill-opacity: .17; stroke-opacity: .9; }",
      ".frv-cluster:focus-visible circle { stroke-width: 2.4; }",
      ".frv-cl-label { font-size: 12.5px; font-weight: 700; fill: var(--frv-ink); paint-order: stroke; stroke: rgba(2,6,23,.85); stroke-width: 3.5px; pointer-events: none; }",
      ".frv-dot { opacity: .55; transition: opacity .25s; }",
      ".frv-dot.tw { animation: frv-tw 3.2s ease-in-out infinite; }",
      "@keyframes frv-tw { 50% { opacity: .95; } }",
      ".frv-map.has-hits .frv-dot { opacity: .22; }",
      ".frv-map.has-hits .frv-dot.is-hit { opacity: 1; filter: drop-shadow(0 0 5px currentColor); animation: none; }",
      ".frv-map.focus-cluster .frv-dot { opacity: .12; }",
      ".frv-map.focus-cluster .frv-dot.in-focus { opacity: .95; }",
      ".frv-ray { stroke: var(--frv-acc); stroke-linecap: round; stroke-dasharray: 1; stroke-dashoffset: 1; animation: frv-draw .55s ease-out forwards; cursor: pointer; }",
      ".frv-ray.is-focus { stroke: #e0f2fe; filter: drop-shadow(0 0 4px var(--frv-acc)); }",
      ".frv-ray-hit { stroke: transparent; stroke-width: 12; cursor: pointer; }",
      "@keyframes frv-draw { to { stroke-dashoffset: 0; } }",
      ".frv-ring { fill: none; stroke: var(--frv-acc); stroke-width: 1.2; transform-box: fill-box; transform-origin: center; animation: frv-ring 2.4s ease-out infinite; }",
      "@keyframes frv-ring { from { transform: scale(.15); opacity: .9; } to { transform: scale(1); opacity: 0; } }",
      ".frv-qpt { fill: #e0f2fe; stroke: var(--frv-acc); stroke-width: 2; filter: drop-shadow(0 0 8px var(--frv-acc)); }",
      ".frv-rank { font-size: 9.5px; font-weight: 800; fill: #0b1220; pointer-events: none; }",
      ".frv-rank-bg { fill: var(--frv-ok); }",
      ".frv-tip rect { fill: rgba(2,6,23,.92); stroke: rgba(56,189,248,.55); }",
      ".frv-tip text { fill: var(--frv-ink); font-size: 10.5px; }",
      ".frv-empty { fill: var(--frv-mut); font-size: 12px; }",
      ".frv-gauge-bg { fill: none; stroke: rgba(148,163,184,.16); stroke-width: 14; stroke-linecap: round; }",
      ".frv-gauge-fg { fill: none; stroke: var(--frv-ok); stroke-width: 14; stroke-linecap: round; transition: stroke-dasharray .8s cubic-bezier(.2," +
        ".8,.2,1); filter: drop-shadow(0 0 6px rgba(52,211,153,.55)); }",
      ".frv-big { fill: var(--frv-ink); font-size: 24px; font-weight: 800; font-variant-numeric: tabular-nums; }",
      ".frv-mbar-bg { fill: rgba(148,163,184,.14); }",
      ".frv-mbar-k { fill: var(--frv-ok); transition: none; }",
      ".frv-mbar-f { fill: rgba(167,139,250,.75); }",
      ".frv-lat { fill: var(--frv-acc); font-size: 11px; font-weight: 700; }",
      ".frc { display: flex; flex-direction: column; gap: 12px; padding: 14px; border-radius: 16px; border: 1px solid var(--frv-line); background: " +
        "linear-gradient(165deg, rgba(30,41,59,.5), rgba(2,6,23,.55)); backdrop-filter: blur(10px); -webkit-backdrop-filter: blur(10px); }",
      ".frc-head .frc-btn { margin-left: auto; }",
      ".panel > .frc-host > .frc, .panel > #fleetRagContents > .frc { padding: 0; border: 0; border-radius: 0; background: none; backdrop-filter: none; -webkit-backdrop-filter: none; }",
      "#fleetRagPanel + .frc-stores { margin-top: 12px; }",
      ".frc-sub { margin: -6px 0 0; font-size: 11.5px; color: var(--frv-mut); overflow-wrap: anywhere; }",
      ".frc-kpis { display: grid; grid-template-columns: repeat(auto-fit, minmax(128px, 1fr)); gap: 8px; }",
      ".frc-kpi { min-width: 0; padding: 10px 12px; border-radius: 12px; border: 1px solid var(--frv-line); background: var(--frv-glass); }",
      ".frc-kpi-k { display: block; font-size: 10.5px; letter-spacing: .07em; text-transform: uppercase; color: var(--frv-mut); }",
      ".frc-kpi-v { display: block; margin-top: 2px; font-size: 18px; font-weight: 750; font-variant-numeric: tabular-nums; overflow-wrap: anywhere; }",
      ".frc-kpi-s { display: block; margin-top: 2px; font-size: 11px; color: var(--frv-mut); overflow-wrap: anywhere; }",
      ".frc-h { margin: 2px 0 0; font-size: 12px; font-weight: 700; letter-spacing: .07em; text-transform: uppercase; color: var(--frv-mut); }",
      ".frc-srcs { display: flex; flex-direction: column; gap: 4px; }",
      ".frc-src { display: grid; grid-template-columns: minmax(0, 9.5rem) minmax(0,1fr) auto; align-items: center; gap: 10px; min-height: 40px; " +
        "padding: 4px 10px; border-radius: 10px; border: 1px solid transparent; background: transparent; color: inherit; font: inherit; text-align: left; cursor: pointer; }",
      ".frc-src:hover { background: rgba(56,189,248,.07); }",
      ".frc-src[aria-pressed='true'] { border-color: rgba(56,189,248,.5); background: rgba(56,189,248,.1); }",
      ".frc-src-name { font-family: ui-monospace, SFMono-Regular, Consolas, monospace; font-size: 12px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }",
      ".frc-src-track { height: 10px; border-radius: 999px; background: rgba(148,163,184,.12); overflow: hidden; }",
      ".frc-src-fill { height: 100%; border-radius: inherit; background: linear-gradient(90deg, var(--frv-acc), var(--frv-ok)); box-shadow: 0 0 10px rgba(56,189,248,.35); }",
      ".frc-src-meta { font-size: 11px; color: var(--frv-mut); font-variant-numeric: tabular-nums; white-space: nowrap; }",
      "@media (max-width: 480px) { .frc-src { grid-template-columns: minmax(0,1fr) auto; } .frc-src-track { grid-column: 1 / -1; grid-row: 2; } }",
      ".frc-cols { display: flex; flex-direction: column; gap: 4px; }",
      ".frc-col { display: flex; align-items: center; gap: 10px; flex-wrap: wrap; min-height: 40px; padding: 4px 10px; border-radius: 10px; " +
        "background: var(--frv-glass); border: 1px solid var(--frv-line); font-size: 12px; }",
      ".frc-col b { font-family: ui-monospace, SFMono-Regular, Consolas, monospace; }",
      ".frc-col span { overflow-wrap: anywhere; color: var(--frv-mut); font-variant-numeric: tabular-nums; }",
      ".frc-admin { min-width: 0; margin-top: 8px; padding: 12px; border: 1px solid var(--frv-line); border-radius: 12px; }",
      ".frc-admin > * + * { margin-top: 8px; }",
      ".frc-admin :is(button, input, summary) { min-height: 44px; box-sizing: border-box; }",
      ".frc-admin summary { cursor: pointer; align-content: center; }",
      ".frc-admin .frc-input { min-width: 0; }",
      ".frc-admin .frc-col { overflow-wrap: anywhere; }",
      ".frc-paths { display: grid; gap: 4px; padding: 0; }",
      ".frc-paths li { justify-content: space-between; list-style: none; }",
      ".frc-query-hit { display: grid; gap: 4px; padding: 8px 10px; }",
      ".frc-query-snippet { white-space: pre-wrap; }",
      ".frc-tools { display: flex; gap: 8px; flex-wrap: wrap; }",
      ".frc-tools .frc-input { flex: 2 1 200px; }",
      ".frc-tools .frc-select { flex: 1 1 140px; }",
      ".frc-count { font-size: 11.5px; color: var(--frv-mut); }",
      ".frc-head .frc-autosync { flex: 0 0 auto; }",
      "@media (pointer: coarse), (max-width: 720px) { .frc-head .frc-autosync { min-height: 44px; } }",
      ".frc-list { display: flex; flex-direction: column; border: 1px solid var(--frv-line); border-radius: 12px; overflow: hidden; max-height: 480px; overflow-y: auto; }",
      ".frc-file { display: flex; align-items: center; gap: 10px; min-height: 40px; padding: 4px 12px; border-bottom: 1px solid rgba(148,163,184,.08); }",
      ".frc-file:last-child { border-bottom: 0; }",
      ".frc-file:nth-child(odd) { background: rgba(15,23,42,.35); }",
      ".frc-file-path { flex: 1 1 auto; min-width: 0; font-family: ui-monospace, SFMono-Regular, Consolas, monospace; font-size: 12px; white-space: " +
        "nowrap; overflow: hidden; text-overflow: ellipsis; direction: rtl; text-align: left; }",
      ".frc-pill { flex: 0 0 auto; font-size: 10.5px; padding: 2px 8px; border-radius: 999px; border: 1px solid var(--frv-line); color: var(--frv-mut); font-variant-numeric: tabular-nums; }",
      ".frc-pill.ck { color: #6ee7b7; border-color: rgba(52,211,153,.3); background: rgba(16,185,129,.1); }",
      ".frc-empty { padding: 14px; color: var(--frv-mut); font-size: 12.5px; }",
      ".frc-stores { display: flex; flex-direction: column; gap: 8px; }",
      "@media (prefers-reduced-motion: reduce) { .frv *, .frc * { animation: none !important; transition: none !important; } .frv-ray { stroke-dashoffset: 0; } }"
    ].join("\n");
    document.head.appendChild(st);
  }

  function makeStage(n, name, extraCls) {
    const card = el("div", "frv-stage" + (extraCls ? " " + extraCls : ""));
    const head = el("div", "frv-stage-head");
    const stat = el("span", "frv-stage-stat", "—");
    head.append(el("span", "frv-num", n), el("span", "frv-stage-name", name), stat);
    card.append(head);
    return { card, stat };
  }

  function statusTone(rag) {
    const s = rag && typeof rag.status === "string" ? rag.status : null;
    if (s === "online") return ["ok", "Online"];
    if (s === "idle") return ["acc", "Ready · in-process"];
    if (s === "degraded") return ["amb", "Degraded"];
    if (s === "offline") return ["bad", "Offline"];
    return ["", "Unknown"];
  }

