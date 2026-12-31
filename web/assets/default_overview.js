(() => {
  "use strict";
  const DEFAULT_COLLAPSED_TARGETS = ["overview-providers", "overview-default-hub", "fleet-simple-queue"];

  // 1. Mount inline thinking traces box directly inside Live Prompter (#promptComposer) for Default mode
  const composer = document.getElementById("promptComposer");
  let tracesList = null;
  let tracesMeta = null;
  if (composer && !document.getElementById("composerInlineTraces")) {
    const box = document.createElement("div");
    box.id = "composerInlineTraces";
    box.className = "fw-inline-traces";
    box.setAttribute("role", "region");
    box.setAttribute("aria-label", "Inline live thinking traces");

    const head = document.createElement("div");
    head.className = "fw-inline-traces-head";
    const title = document.createElement("span");
    title.className = "fw-inline-traces-title";
    const dot = document.createElement("span");
    dot.className = "led ok";
    const lbl = document.createElement("span");
    lbl.textContent = "Live Thinking & Active Steps";
    title.append(dot, lbl);
    tracesMeta = document.createElement("span");
    tracesMeta.className = "fw-inline-traces-meta";
    tracesMeta.textContent = "Live and ready";
    head.append(title, tracesMeta);

    tracesList = document.createElement("div");
    tracesList.className = "fw-inline-traces-list";
    tracesList.id = "composerInlineTracesList";
    const empty = document.createElement("div");
    empty.className = "pc-trace-empty";
    empty.textContent = "Live and ready — no active thinking traces";
    tracesList.appendChild(empty);

    box.append(head, tracesList);
    composer.appendChild(box);
    const revealTraces = () => { box.classList.add("is-active"); };
    const sendBtn = document.getElementById("composerSendBtn");
    const taEl = document.getElementById("composerTextarea");
    if (sendBtn) sendBtn.addEventListener("click", () => { if ((taEl?.value || "").trim()) revealTraces(); }, true);
    if (taEl) taEl.addEventListener("keydown", (ev) => {
      if (ev.isComposing || ev.keyCode === 229 || ev.defaultPrevented) return;
      if (ev.key === "Enter" && !ev.shiftKey && (taEl.value || "").trim()) revealTraces();
    }, true);
  }

  let lastTraces;
  function renderInlineTraces(traces) {
    if (document.hidden || !tracesList) return;
    const arr = Array.isArray(traces) ? traces : [];
    // A stream can update the same array in place. Compare only visible fields.
    const visible = arr.slice(0, 6);
    if (lastTraces?.count === arr.length && visible.every((row, i) => {
      const old = lastTraces.rows[i];
      return old.kind === row.kind && old.summary === row.summary && old.status === row.status;
    })) return;
    lastTraces = { count: arr.length, rows: visible.map(({ kind, summary, status }) => ({ kind, summary, status })) };
    tracesList.textContent = "";
    if (tracesMeta) {
      tracesMeta.textContent = arr.length > 0 ? (arr.length + " active") : "Live and ready";
    }
    if (!arr.length) {
      const empty = document.createElement("div");
      empty.className = "pc-trace-empty";
      empty.textContent = "Live and ready — no active thinking traces";
      tracesList.appendChild(empty);
      return;
    }
    const kindLbl = (k) => {
      const low = String(k || "").toLowerCase();
      if (low === "reasoning") return "THINK";
      if (low === "command_execution") return "CMD";
      if (low === "dynamic_tool" || low === "mcp_tool_call") return "TOOL";
      if (low === "file_change") return "EDIT";
      return low.toUpperCase().slice(0, 6) || "STEP";
    };
    visible.forEach((t) => {
      const row = document.createElement("div");
      row.className = "pc-trace-row";
      const badge = document.createElement("span");
      const k = kindLbl(t.kind);
      badge.className = "pc-trace-badge mono is-" + k.toLowerCase();
      badge.textContent = k;
      const sum = document.createElement("span");
      sum.className = "pc-trace-summary";
      sum.textContent = String(t.summary || "");
      const st = document.createElement("span");
      st.className = "pc-trace-status mono" + (t.status === "running" ? " is-running" : "");
      st.textContent = String(t.status || "active");
      row.append(badge, sum, st);
      tracesList.appendChild(row);
    });
  }

  const INLINE_TRACES_POLL_MS = 8000;
  const OVERVIEW_MUTATION_BATCH_MS = 60;
  async function refreshInlineTraces() {
    if (document.hidden) return;
    if (document.documentElement.getAttribute("data-mode") !== "default") return;
    if (window.fwDemoActive?.() || window.FW_DEMO) {
      renderInlineTraces((window.fwDemoSnapshot && window.fwDemoSnapshot.thinking_traces) || []);
      return;
    }
    const cached = window.liveData || window.__fwLiveSnapshot;
    if (cached && Array.isArray(cached.thinking_traces)) {
      renderInlineTraces(cached.thinking_traces);
      return;
    }
    try {
      const { V1_ROUTES } = await import("./generated/v1-routes.js");
      const r = await fetch(V1_ROUTES.getLive, { cache: "no-store" });
      if (r.ok) {
        const d = await r.json();
        renderInlineTraces(d.thinking_traces || []);
      }
    } catch (_) {}
  }

  // 2. Keep Clarify helper note synced with Clarify Depth
  function syncClarifyNote() {
    const note = document.querySelector("#composerClarifyNote span:last-child");
    if (!note || !window.FW_CLARIFY_DEPTH) return;
    const d = window.FW_CLARIFY_DEPTH.get();
    if (d.mode === "quick") note.textContent = "Clarify Quick: will ask 2–3 quick questions before executing";
    else if (d.mode === "custom") note.textContent = "Clarify Custom: will ask " + d.count + " questions before executing";
    else note.textContent = "Clarify Comprehensive: will ask all needed questions until clear";
  }

  // 3. In Default mode, start Providers & Pinned Projects minimized/collapsed by default (user can still expand with 1 click!)
  const userTouched = new Set();
  let autoCollapsing = false;
  document.addEventListener("click", (e) => {
    if (autoCollapsing) return;
    const btn = e.target.closest("[data-min-target]");
    if (btn) {
      const t = btn.getAttribute("data-min-target");
      if (t) userTouched.add(t);
    }
  }, true);

  function applyDefaultModeOverviewCollapse() {
    if (document.documentElement.getAttribute("data-mode") !== "default") return;
    const dynamicMachineIds = Array.from(document.querySelectorAll('#simpleFleetMachines [data-min-id]'))
      .map((el) => el.getAttribute("data-min-id"))
      .filter(Boolean);
    DEFAULT_COLLAPSED_TARGETS.concat(dynamicMachineIds).forEach((minId) => {
      if (userTouched.has(minId)) return;
      const panel = document.querySelector('[data-min-id="' + minId + '"]');
      if (!panel || panel.classList.contains("is-minimized")) return;
      const btn = panel.querySelector('[data-min-target="' + minId + '"]');
      if (btn && btn.getAttribute("aria-expanded") !== "false") {
        autoCollapsing = true;
        try { btn.click(); } finally { autoCollapsing = false; }
      } else if (!btn) {
        const hdr = panel.querySelector(":scope > .panel-head");
        if (hdr) {
          autoCollapsing = true;
          try { hdr.click(); } finally { autoCollapsing = false; }
        }
      }
    });
    // Ensure Clarify is ON by default in Default mode
    const compToggle = document.getElementById("composerClarifyToggle");
    if (compToggle && compToggle.getAttribute("aria-checked") === "false" && !userTouched.has("clarify")) {
      compToggle.click();
    }
    syncClarifyNote();
  }

  let tracesPending = false;
  let overviewCollapseTimer = 0;
  let overviewCollapseRaf = 0;
  function scheduleDefaultModeOverviewCollapse(withTraces) {
    tracesPending ||= withTraces;
    if (document.hidden || autoCollapsing || overviewCollapseTimer || overviewCollapseRaf) return;
    overviewCollapseTimer = window.setTimeout(() => {
      overviewCollapseTimer = 0;
      overviewCollapseRaf = requestAnimationFrame(() => {
        overviewCollapseRaf = 0;
        if (document.hidden) return;
        applyDefaultModeOverviewCollapse();
        if (tracesPending) refreshInlineTraces();
        tracesPending = false;
      });
    }, OVERVIEW_MUTATION_BATCH_MS);
  }

  if (!document.hidden) {
    applyDefaultModeOverviewCollapse();
    refreshInlineTraces();
    scheduleDefaultModeOverviewCollapse(false);
  }
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) {
      if (overviewCollapseTimer) window.clearTimeout(overviewCollapseTimer);
      if (overviewCollapseRaf) window.cancelAnimationFrame(overviewCollapseRaf);
      overviewCollapseTimer = overviewCollapseRaf = 0;
    } else {
      scheduleDefaultModeOverviewCollapse(true);
    }
  });
  const observe = window.FWOperatorPanel?.observe;
  const machines = document.getElementById("simpleFleetMachines");
  const mode = { attributes: true, attributeFilter: ["data-mode"] };
  const modeChanged = () => {
    if (!document.hidden) syncClarifyNote();
    scheduleDefaultModeOverviewCollapse(true);
  };
  if (observe) {
    observe(document.documentElement, mode, modeChanged);
    if (machines) observe(machines, { childList: true }, () => scheduleDefaultModeOverviewCollapse(false));
  } else if (typeof MutationObserver === "function") {
    const observer = new MutationObserver(modeChanged);
    observer.observe(document.documentElement, mode);
    if (machines) observer.observe(machines, { childList: true });
  }
  fwVisibleInterval(refreshInlineTraces, INLINE_TRACES_POLL_MS, 60000);
})();
