/* ═══ UX WAVE 4 — Miro flowchart · Safety rules/hooks/routing · pacing · install scripts · scheduled tasks ═══ */
(function () {
  "use strict";
  const FWX_W4_DEMO = false;
  if (window.__fwW4) return;
  window.__fwW4 = true;
  const W4 = window.FW_WAVE4_CONTROLS;
  if (W4 && typeof W4.configure === "function") W4.configure({ demo: FWX_W4_DEMO });
  const $ = (id) => document.getElementById(id);
  const CFG = {
    zoomMin: 0.20, zoomMax: 2.00, zoomStep: 1.2, wheelK: 0.002, dragPx: 3, fitPad: 48, fitMax: 1.25,
    gridPx: 24, canvasW: 1500, flashMs: 3500, schedMax: 50
  };
  const el = (tag, cls, text) => typeof window !== "undefined" && typeof window.fwElClassText === "function"
    ? window.fwElClassText(tag, cls, text)
    : Object.assign(document.createElement(tag), cls ? { className: cls } : null, text != null ? { textContent: String(text) } : null);
  function safe(fn, label) { try { return fn(); } catch (err) { console.warn("[FW W4] " + label, err); return null; } }

  /* ═════════ 1. MIRO-STYLE INFINITE PAN / ZOOM FLOWCHART ═════════ */
  function initMiro() {
    const wrap = $("orb-stage-wrap"), mount = $("orbFlowchartMount");
    if (!wrap || !mount || mount.dataset.w4Miro) return;
    mount.dataset.w4Miro = "1";
    mount.classList.add("fw4-miro");
    if (window.fwUxW2 && window.fwUxW2.flowZoom && typeof window.fwUxW2.flowZoom.set === "function") safe(() => window.fwUxW2.flowZoom.set(1), "w2 zoom reset");
    let x = 24, y = 24, s = 1, raf = 0, dragged = false, suppress = false, fitted = false;
    const ptrs = new Map();
    const INTERACTIVE = 'a, button, input, select, textarea, label, summary, [role="button"], [role="link"], [contenteditable]:not([contenteditable="false"]), .orbis-flow__drawer, .fw4-miro-bar';
    const clamp = (v) => Math.min(CFG.zoomMax, Math.max(CFG.zoomMin, v));
    const grid = () => mount.querySelector(".orbis-flow__grid");
    let pctEl = null;
    function render() {
      raf = 0;
      mount.style.setProperty("--w4x", x + "px");
      mount.style.setProperty("--w4y", y + "px");
      mount.style.setProperty("--w4s", String(s));
      const sp = CFG.gridPx * s;
      mount.style.setProperty("--w4gs", sp + "px");
      mount.style.setProperty("--w4gx", (x % sp) + "px");
      mount.style.setProperty("--w4gy", (y % sp) + "px");
      if (pctEl) pctEl.textContent = Math.round(s * 100) + "%";
    }
    const schedule = () => { if (!raf) raf = requestAnimationFrame(render); };
    function pt(ev) { const r = mount.getBoundingClientRect(); return { x: ev.clientX - r.left - mount.clientLeft, y: ev.clientY - r.top - mount.clientTop }; }
    function zoomAt(next, from, to) {
      next = clamp(next);
      const k = next / s;
      x = to.x - (from.x - x) * k;
      y = to.y - (from.y - y) * k;
      s = next;
      schedule();
    }
    function zoomBy(f) { const c = { x: mount.clientWidth / 2, y: mount.clientHeight / 2 }; zoomAt(s * f, c, c); }
    function fitAll() {
      const g = grid();
      if (!g || mount.hidden) return false;
      const w = g.offsetWidth, h = g.offsetHeight;
      const aw = mount.clientWidth - CFG.fitPad, ah = mount.clientHeight - CFG.fitPad;
      if (!w || !h || aw <= 0 || ah <= 0) return false;
      s = Math.min(CFG.fitMax, clamp(Math.min(aw / w, ah / h)));
      x = (mount.clientWidth - w * s) / 2;
      y = (mount.clientHeight - h * s) / 2;
      schedule();
      return true;
    }
    function fitWidth() {
      const g = grid();
      if (!g || mount.hidden) return false;
      const w = g.offsetWidth, aw = mount.clientWidth - CFG.fitPad;
      if (!w || aw <= 0 || !mount.clientHeight) return false;
      s = Math.min(CFG.fitMax, clamp(aw / w));
      x = (mount.clientWidth - w * s) / 2;
      y = CFG.fitPad / 2;
      schedule();
      return true;
    }
    function reset() { x = 24; y = 24; s = 1; schedule(); }
    mount.addEventListener("wheel", (ev) => {
      if (ev.target.closest && ev.target.closest(".orbis-flow__drawer")) return;
      ev.preventDefault();
      ev.stopPropagation();
      const u = ev.deltaMode === 1 ? 16 : ev.deltaMode === 2 ? mount.clientHeight : 1;
      const a = pt(ev);
      zoomAt(s * Math.exp(-ev.deltaY * u * CFG.wheelK), a, a);
    }, { passive: false, capture: true });
    mount.addEventListener("pointerdown", (ev) => {
      if ((ev.pointerType === "mouse" && ev.button !== 0) || (ev.target.closest && ev.target.closest(INTERACTIVE)) || ptrs.size >= 2) return;
      if (!ptrs.size) { dragged = false; suppress = false; }
      ptrs.set(ev.pointerId, pt(ev));
      safe(() => mount.setPointerCapture(ev.pointerId), "capture");
      mount.classList.add("is-grabbing");
    });
    mount.addEventListener("pointermove", (ev) => {
      if (!ptrs.has(ev.pointerId)) return;
      const prev = ptrs.get(ev.pointerId), cur = pt(ev);
      if (ptrs.size === 2) {
        let other = null;
        ptrs.forEach((p, id) => { if (id !== ev.pointerId) other = p; });
        const d0 = Math.hypot(prev.x - other.x, prev.y - other.y);
        const f = d0 > 0 ? Math.hypot(cur.x - other.x, cur.y - other.y) / d0 : 1;
        zoomAt(s * f, { x: (prev.x + other.x) / 2, y: (prev.y + other.y) / 2 }, { x: (cur.x + other.x) / 2, y: (cur.y + other.y) / 2 });
        dragged = true;
      } else {
        const dx = cur.x - prev.x, dy = cur.y - prev.y;
        if (!dragged && Math.hypot(dx, dy) < CFG.dragPx) return;
        dragged = true;
        x += dx; y += dy;
        schedule();
      }
      ptrs.set(ev.pointerId, cur);
    });
    const end = (ev) => {
      if (!ptrs.delete(ev.pointerId) || ptrs.size) return;
      mount.classList.remove("is-grabbing");
      suppress = dragged;
    };
    ["pointerup", "pointercancel", "lostpointercapture"].forEach((t) => mount.addEventListener(t, end));
    mount.addEventListener("click", (ev) => {
      if (!suppress) return;
      suppress = false;
      ev.preventDefault();
      ev.stopPropagation();
    }, true);
    mount.addEventListener("dblclick", (ev) => {
      if (ev.target.closest && ev.target.closest(INTERACTIVE)) return;
      ev.preventDefault();
      fitAll();
    });
    mount.addEventListener("dragstart", (ev) => { if (!(ev.target.closest && ev.target.closest(INTERACTIVE))) ev.preventDefault(); });

    /* Toolbar: replace the W2 zoom bar (its handlers resized the grid) with Miro controls */
    const old = wrap.querySelector(".fwx-flow-zoom");
    const bar = el("div", "fwx-flow-zoom fw4-miro-bar");
    bar.setAttribute("role", "toolbar");
    bar.setAttribute("aria-label", "Flowchart pan and zoom");
    const bOut = el("button", "fwx-zoom-out", "−"); bOut.type = "button"; bOut.setAttribute("aria-label", "Zoom out");
    pctEl = el("button", "fwx-zoom-pct", "100%"); pctEl.type = "button"; pctEl.id = "fwW4FlowZoomPct"; pctEl.title = "Reset to 100%";
    const bIn = el("button", "fwx-zoom-in", "+"); bIn.type = "button"; bIn.setAttribute("aria-label", "Zoom in");
    const bFit = el("button", "fwx-zoom-fit", "Fit All"); bFit.type = "button"; bFit.id = "fwW4FlowFit"; bFit.title = "Fit every stage (or double-click the canvas)";
    bOut.addEventListener("click", () => zoomBy(1 / CFG.zoomStep));
    bIn.addEventListener("click", () => zoomBy(CFG.zoomStep));
    pctEl.addEventListener("click", reset);
    bFit.addEventListener("click", fitAll);
    bar.append(bOut, pctEl, bIn, bFit);
    if (old) old.replaceWith(bar); else wrap.appendChild(bar);
    const hint = el("div", "fw4-miro-hint", "Drag to pan · scroll / pinch to zoom · double-click to fit");
    hint.setAttribute("aria-hidden", "true");
    wrap.appendChild(hint);

    /* First fit once the chart is visible and laid out */
    const tryFit = () => { if (!fitted && !mount.hidden && grid() && fitWidth()) fitted = true; };
    new MutationObserver(() => requestAnimationFrame(tryFit)).observe(mount, { childList: true, subtree: false, attributes: true, attributeFilter: ["hidden"] });
    if (window.ResizeObserver) new ResizeObserver(() => requestAnimationFrame(tryFit)).observe(mount);
    requestAnimationFrame(tryFit);
    render();
    window.FW_MIRO_FLOWCHART = { fitAll, fitWidth, reset, zoomIn: () => zoomBy(CFG.zoomStep), zoomOut: () => zoomBy(1 / CFG.zoomStep), getZoomPct: () => Math.round(s * 100),
      getPan: () => ({ x, y }) };
  }

  /* ═════════ 2. VISUALIZER header lock button ═════════ */
  function initVisualizerLock() {
    const btn = $("orb-btn-auto");
    const head = document.querySelector("#orb-title-bar .orb-stage-header-actions");
    const title = document.querySelector("#orb-title-bar .orb-stage-header-title");
    if (title) {
      title.setAttribute("data-plain-label", "Visualizer");
      title.setAttribute("data-tech-label", "Visualizer");
      title.textContent = "Visualizer";
    }
    if (!btn || !head || btn.dataset.w4Moved) return;
    btn.dataset.w4Moved = "1";
    btn.classList.add("fw4-viz-lock");
    const lbl = $("orb-lbl-auto");
    const txt = el("span", "fw4-viz-lock-text", "Visualizer");
    btn.appendChild(txt);
    function sync() {
      const locked = !!(lbl && /lock/i.test(lbl.textContent || ""));
      txt.textContent = locked ? "Visualizer · Locked" : "Visualizer · Unlocked";
      btn.title = locked ? "Visualizer is locked — click to unlock (resume auto-orbit)" : "Visualizer is unlocked — click to lock (stop auto-orbit)";
      btn.setAttribute("aria-label", locked ? "Unlock Visualizer" : "Lock Visualizer");
      btn.dataset.w4Locked = locked ? "1" : "0";
    }
    if (lbl) new MutationObserver(sync).observe(lbl, { childList: true, characterData: true, subtree: true });
    head.insertBefore(btn, head.firstChild);
    sync();
  }

  /* ═════════ 3. SETTINGS: wide layout, no tier row, default to Mode Comparison ═════════ */
  function initSettings() {
    const bd = $("settingsBackdrop");
    if (!bd || bd.dataset.w4) return;
    bd.dataset.w4 = "1";
    const general = $("settingsPageGeneral");
    if (general) general.querySelectorAll(".segmented.is-full.is-four").forEach((row) => { row.classList.add("fw4-tier-hidden"); row.setAttribute("aria-hidden", "true"); });
    let first = true, wasOpen = bd.classList.contains("is-open");
    new MutationObserver(() => {
      const open = bd.classList.contains("is-open");
      if (open && !wasOpen) {
        if (first) {
          first = false;
          const tab = document.querySelector('[data-settings-page="general"]');
          if (tab && !(general && general.classList.contains("is-active"))) tab.click();
        }
        const card = $("settingsModeCompareCard");
        if (card && general && general.classList.contains("is-active")) requestAnimationFrame(() => safe(() => card.scrollIntoView({ block: "start", behavior: "auto" }), "compare scroll"));
      }
      wasOpen = open;
    }).observe(bd, { attributes: true, attributeFilter: ["class"] });
  }

  /* ═════════ 4. SAFETY: Unified Policy, Routing & "+ New Rule" Sheet (Opus IA) ═════════ */
  function initSafety() {
    const tab = $("fleetSafetyProSection") || $("fleet-safety");
    if (!tab || $("fwW4SafetyRules")) return;
    // Keep #safetyTeamGatePanel visible inside #fwSafetyTeamGateDetails; only hide legacy #proTeamGatePanel.
    const dupGate = $("proTeamGatePanel"), safeGate = $("safetyTeamGatePanel");
    if (dupGate) dupGate.hidden = true; if (safeGate) safeGate.hidden = false;

    // Unified Routing Rules panel matching the exact boxed-minus panel pattern
    const sec = el("div", "panel fw4-safety-section");
    sec.id = "fwW4SafetyRules";
    sec.setAttribute("data-min-id", "safety-routing");
    sec.setAttribute("data-fw-engine-scope", "safety");
    const head = el("div", "panel-head");
    const titleWrap = el("div", "panel-title");
    titleWrap.innerHTML = '<span class="led accent"></span><span>Routing Rules</span>';
    const rightWrap = el("div", "fw-head-right");
    const newRuleBtn = el("button", "mini-btn is-accent", "+ New Rule");
    newRuleBtn.type = "button";
    newRuleBtn.id = "fwSafetyNewRuleBtn";
    const minBtn = el("button", "fw-min-btn", "−");
    minBtn.type = "button";
    minBtn.setAttribute("data-min-target", "safety-routing");
    minBtn.setAttribute("aria-expanded", "true");
    minBtn.setAttribute("aria-label", "Minimize Routing Rules");
    rightWrap.append(newRuleBtn, minBtn);
    head.append(titleWrap, rightWrap);
    sec.appendChild(head);

    const cols = el("div", "fw4-safety-cols");
    cols.id = "fwW4SafetyCols";
    sec.appendChild(cols);

    const bar = el("div", "fwx-apply-bar fw4-proxy-bar");
    bar.id = "fwW4SafetyBar";
    bar.dataset.dirty = "0";
    bar.style.display = "none";
    const st = el("span", "fwx-apply-status", "No pending changes");
    st.setAttribute("role", "status"); st.setAttribute("aria-live", "polite");
    const btns = el("span", "fwx-apply-btns");
    const rs = el("button", "keycap-btn", "Reset"); rs.type = "button";
    const ap = el("button", "keycap-btn is-accent", "Apply Changes"); ap.type = "button";
    rs.addEventListener("click", () => { const b = $("fwxEngineReset"); if (b && !b.disabled) b.click(); });
    ap.addEventListener("click", () => { const b = $("fwxEngineApply"); if (b && !b.disabled) b.click(); });
    btns.append(rs, ap);
    bar.append(st, btns);
    sec.appendChild(bar);

    // Insert unified Routing Rules panel right before Recent Run Log
    const auditPanel = document.querySelector('#tab-safety [data-min-id="safety-audit"]');
    if (auditPanel && auditPanel.parentElement) auditPanel.parentElement.insertBefore(sec, auditPanel);
    else tab.appendChild(sec);

    // "+ New Rule" opens AI Rule Builder in a clean flick-down bottom sheet
    const builderDlg = document.createElement("dialog");
    builderDlg.className = "fw-ti-dialog";
    builderDlg.id = "fwSafetyBuilderDialog";
    builderDlg.innerHTML = '<div class="fw-ti-head"><div class="fw-ti-title-wrap"><span class="led accent"></span><strong>New Rule (AI Builder)</' +
      'strong></div><button type="button" class="mini-btn" id="fwSafetyBuilderClose">Close</button></div><div class="fw-ti-body" id="fwSafetyBuilderBody"></div>';
    document.body.appendChild(builderDlg);
    const builderBody = builderDlg.querySelector("#fwSafetyBuilderBody");
    const builderClose = builderDlg.querySelector("#fwSafetyBuilderClose");
    if (builderClose) builderClose.addEventListener("click", () => builderDlg.close());
    builderDlg.addEventListener("click", (ev) => { if (ev.target === builderDlg) builderDlg.close(); });
    newRuleBtn.addEventListener("click", () => { try { builderDlg.showModal(); } catch (_) { builderDlg.open = true; } });
    // "Use AI to Create" drafts with the LOW-tier model of a connected provider (FW_AI_ROUTING "create").
    const fwAiDraft = async (text, tab, baseline) => {
      const routing = window.FW_AI_ROUTING;
      if (!routing) return null;
      const res = await routing.runJson("create",
        "Draft one Fleet Watch \"" + tab + "\" rule from this plain-English description: " + JSON.stringify(text) + "\n" +
        "Baseline draft (keep the same keys and value types, keep spec.type): " + JSON.stringify(baseline || { spec: { type: tab } }) + "\n" +
        "Improve the baseline so it matches the description.");
      const j = res.json;
      if (!j.spec || typeof j.spec !== "object" || Array.isArray(j.spec)) return null;
      return {
        draft: {
          name: typeof j.name === "string" && j.name.trim() ? j.name : ((baseline && baseline.name) || ""),
          enabled: j.enabled !== false,
          fail_closed: j.fail_closed !== false,
          spec: Object.assign({}, j.spec, { type: tab })
        },
        via: "low-tier " + routing.describe(res.route) + (res.fallbackNote ? " (answered by local fallback)" : "")
      };
    };
    if (W4 && typeof W4.mountRuleBuilder === "function") safe(() => W4.mountRuleBuilder(builderBody, { aiDraft: fwAiDraft }), "rule builder");
    else builderBody.appendChild(el("p", "section-sub", "Rule builder unavailable."));

    moveGroups();
    document.addEventListener("fw:engine-dirty", (ev) => {
      const d = (ev && ev.detail) || {};
      bar.dataset.dirty = d.dirty ? "1" : "0";
      bar.style.display = d.dirty ? "" : "none";
      st.textContent = d.text || "No pending changes";
      st.dataset.tone = d.tone || "";
      rs.disabled = !d.dirty; ap.disabled = !d.dirty || $("fwxEngineApply").disabled;
      if (!d.dirty && d.tone === "ok") {
        [bar, $("fwxEngineBar")].forEach((b) => { if (b) b.dataset.w4Flash = "1"; });
        clearTimeout(initSafety.t);
        initSafety.t = setTimeout(() => [bar, $("fwxEngineBar")].forEach((b) => { if (b) delete b.dataset.w4Flash; }), CFG.flashMs);
      }
    });
    rs.disabled = true; ap.disabled = true;
  }
  function moveGroups() {
    const cols = $("fwW4SafetyCols");
    if (!cols) return;
    // Only move Routing Rules into Safety — omit settingsEngineSafetyGroup (duplicate of top Safety Rules & Hooks!)
    const g = $("fwxRoutingGroup");
    if (g && g.parentElement !== cols) {
      g.open = true;
      cols.appendChild(g);
      g.classList.add("fw4-moved-group");
    }
  }

  /* ═════════ 5. PROVIDER QUOTAS & PACE — inline editable ═════════ */
  async function initPacing() {
    const mountQ = $("paceGoal");
    if (!mountQ || $("fwW4Pacing")) return;
    const block = mountQ.closest(".pro-only") || mountQ.parentElement;
    const sec = el("div", "stack fw4-pacing-section");
    sec.id = "fwW4Pacing";
    const head = el("div", "panel-head");
    const hw = el("div");
    hw.append(el("h2", "display-head fw4-h2", "Pace Controls"), el("p", "section-sub",
      "Per-provider mode, 5h reserve, weekly hard cap and parallel streams (∞ Unlimited by default). Saves instantly."));
    head.appendChild(hw);
    const host = el("div");
    sec.append(head, host);
    block.insertAdjacentElement("afterend", sec);
    if (!W4 || typeof W4.mountProviderPacing !== "function") { host.appendChild(el("p", "section-sub", "Pace controls unavailable.")); return; }
    let initial = {};
    let initialBurnGoals = {};
    let initialBurnGoalStatus = {};
    let paceModels = [];
    let resetBurn = null;
    let registeredIds = [];
    if (!FWX_W4_DEMO) {
      try {
        const { V1_ROUTES } = await import("/assets/generated/v1-routes.js");
        const [settings, pacing, providersRes] = await Promise.all([
          fetch("/v1/toggles", { cache: "no-store" }),
          fetch("/v1/pacing", { cache: "no-store" }),
          fetch(V1_ROUTES.getProviders, { cache: "no-store" }).catch(() => null)
        ]);
        const data = settings.ok && await settings.json();
        initial = data?.provider_pacing || data?.toggles?.provider_pacing;
        if (!data || data.ok === false || !initial || typeof initial !== "object" || Array.isArray(initial)) throw Error();
        initialBurnGoals = data?.burn_goals || data?.toggles?.burn_goals || {};
        paceModels = Array.isArray(data?.pace_models) ? data.pace_models : [];
        if (pacing.ok) {
          const pacingBody = await pacing.json();
          resetBurn = pacingBody.pacing?.pre_reset_burn;
          initialBurnGoalStatus = pacingBody.pacing?.burn_goal_status || {};
        }
        if (providersRes && providersRes.ok) {
          const provJson = await providersRes.json().catch(() => null);
          const raw = provJson?.providers;
          const entries = Array.isArray(raw)
            ? raw.map((p) => (typeof p === "string" ? p : typeof p?.id === "string" ? p.id : typeof p?.provider_id === "string" ? p.provider_id : ""))
            : raw && typeof raw === "object"
              ? Object.entries(raw).map(([key, p]) => (typeof p?.id === "string" && p.id.trim() ? p.id : typeof p?.provider_id === "string" && p.provider_id.trim() ? p.provider_id : key))
              : [];
          registeredIds = entries.map((id) => String(id || "").trim()).filter((id) => id && id !== "antigravity");
        }
      } catch {
        const retry = el("button", "mini-btn", "Pace controls unavailable · Retry");
        retry.addEventListener("click", () => { sec.remove(); initPacing(); });
        host.appendChild(retry);
        return;
      }
    }
    const pacingControls = W4.mountProviderPacing(host, initial, null, resetBurn, registeredIds);
    const burnGoalsHost = el("div");
    burnGoalsHost.id = "fwW4BurnGoals";
    sec.append(burnGoalsHost);
    const burnGoalsControl = typeof W4.mountBurnTimeGoals === "function"
      ? W4.mountBurnTimeGoals(burnGoalsHost, initialBurnGoals, initialBurnGoalStatus, paceModels)
      : null;
    window.addEventListener("fw:live-connected", (event) => {
      pacingControls.updateResetBurn(event.detail?.pre_reset_burn);
      if (burnGoalsControl) burnGoalsControl.update(event.detail?.toggles?.burn_goals, event.detail?.burn_goal_status);
    });
    window.addEventListener("fw:live-disconnected", () => {
      pacingControls.updateResetBurn(null);
      if (burnGoalsControl) burnGoalsControl.update(null, null);
    });
  }

  /* ═════════ 6. QUICK CONNECT install command + Run as Script ═════════ */
  function initInstall() {
    const grid = $("fwxQuickGrid");
    if (!grid || grid.dataset.w4) return;
    grid.dataset.w4 = "1";
    let decorateRafId = 0;
    let decorating = false;
    function decorate() {
      if (decorating || !W4 || typeof W4.createInstallScriptControl !== "function") return;
      decorating = true;
      try {
        grid.querySelectorAll(".fwx-prov-card[data-prov]").forEach((card) => {
          if (card.querySelector(".fw4-install-slot")) return;
          const slot = el("div", "fw4-install-slot");
          slot.appendChild(el("div", "fw4-install-label", "Update or install CLI"));
          const ctl = safe(() => W4.createInstallScriptControl(card.getAttribute("data-prov")), "install");
          if (ctl) slot.appendChild(ctl);
          const actions = card.querySelector(".fwx-prov-actions");
          if (actions) card.insertBefore(slot, actions); else card.appendChild(slot);
        });
      } finally {
        decorating = false;
      }
    }
    const scheduleDecorate = () => {
      if (decorating || decorateRafId) return;
      decorateRafId = requestAnimationFrame(() => {
        decorateRafId = 0;
        decorate();
      });
    };
    new MutationObserver(scheduleDecorate).observe(grid, { childList: true });
    decorate();
  }

  /* ═════════ 7. SCHEDULED TASKS card (Fleet) ═════════ */
  const DEMO_TASKS = {
    count: 4, enabled_count: 3,
    items: [
      { task_id: "demo-1", title: "Nightly dependency audit", enabled: true, schedule: { type: "interval", every_ms: 86400000 }, next_run_at: new Date(Date.now() + 14 *
        3600000).toISOString(), last_run_status: "succeeded", run_count: 14 },
      { task_id: "demo-2", title: "Hourly CI health sweep", enabled: true, schedule: { type: "interval", every_ms: 3600000 }, next_run_at: new Date(Date.now() + 42 *
        60000).toISOString(), last_run_status: "succeeded", run_count: 212 },
      { task_id: "demo-3", title: "Weekly usage report", enabled: true, schedule: { type: "interval", every_ms: 604800000 }, next_run_at: new Date(Date.now() + 4 *
        86400000).toISOString(), last_run_status: "failed", last_run_error: "demo: rate limited", run_count: 6 },
      { task_id: "demo-4", title: "Docs link checker", enabled: false, schedule: { type: "interval", every_ms: 43200000 }, next_run_at: null, last_run_status: null, run_count: 0 }
    ]
  };
  function every(ms) {
    const n = Number(ms);
    if (!Number.isFinite(n) || n <= 0) return "—";
    const units = [[86400000, "d"], [3600000, "h"], [60000, "m"], [1000, "s"]];
    for (const [u, l] of units) if (n >= u && n % u === 0) return "every " + (n / u) + l;
    return "every " + Math.round(n / 60000) + "m";
  }
  function when(iso) {
    if (!iso) return "—";
    const t = Date.parse(iso);
    if (!Number.isFinite(t)) return "—";
    const d = t - Date.now(), a = Math.abs(d);
    const r = a < 3600000 ? Math.round(a / 60000) + "m" : a < 172800000 ? Math.round(a / 3600000) + "h" : Math.round(a / 86400000) + "d";
    return d >= 0 ? "in " + r : r + " ago";
  }
