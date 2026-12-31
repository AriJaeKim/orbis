
(function initPass4PhonePolish() {
  "use strict";
  const MODES = [
    { id: "default", name: "Default", desc: "Guided · Calm, minimal Auto prompt orchestrator" },
    { id: "vibe", name: "Vibe Coders", desc: "Clean quotas, tempo toggle & quick switchers" },
    { id: "engineer", name: "Engineer", desc: "Calm bright-box layout, live console & telemetry" },
    { id: "complex", name: "Complex", desc: "Full telemetry, pace math, hooks & controls" }
  ];

  let backdrop = null;

  function currentMode() {
    const raw = String(document.documentElement.getAttribute("data-mode") || "default").trim().toLowerCase();
    return MODES.some((m) => m.id === raw) ? raw : "default";
  }

  function switchModeInstant(modeId) {
    const valid = MODES.some((m) => m.id === modeId) ? modeId : "default";
    if (typeof window.fwApplyMode === "function") {
      window.fwApplyMode(valid);
    } else {
      const btn = document.querySelector('[data-set-mode="' + valid + '"]');
      if (btn) btn.click();
      else document.documentElement.setAttribute("data-mode", valid);
    }
    const picked = MODES.find((m) => m.id === valid);
    if (picked && typeof window.showToast === "function") {
      window.showToast("Mode: " + picked.name);
    }
    closeModePicker();
  }

  function renderPickerOptions() {
    if (!backdrop) return;
    const list = backdrop.querySelector(".fw-mode-picker-list");
    if (!list) return;
    const active = currentMode();
    list.replaceChildren();
    MODES.forEach((m) => {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "fw-mode-picker-opt" + (m.id === active ? " is-active" : "");
      btn.setAttribute("role", "menuitemradio");
      btn.setAttribute("aria-checked", String(m.id === active));
      btn.dataset.pickMode = m.id;
      btn.innerHTML =
        '<span class="fw-mode-picker-opt-main">' +
          '<span class="fw-mode-picker-opt-name">' + m.name + '</span>' +
          '<span class="fw-mode-picker-opt-desc">' + m.desc + '</span>' +
        '</span>' +
        '<span class="fw-mode-picker-check" aria-hidden="true">' +
          '<svg width="13" height="13" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M3.2 8.4 6.5 11.6 12.8 4.8"/></svg>' +
        '</span>';
      btn.addEventListener("click", () => switchModeInstant(m.id));
      list.appendChild(btn);
    });
  }

  function ensurePicker() {
    if (backdrop) return backdrop;
    backdrop = document.createElement("dialog");
    backdrop.id = "fwModePickerBackdrop";
    backdrop.className = "fw-mode-picker-backdrop";
    backdrop.setAttribute("aria-label", "Switch Experience Mode");
    backdrop.hidden = true;
    backdrop.innerHTML =
      '<div class="fw-mode-picker-sheet">' +
        '<div class="fw-mode-picker-head">' +
          '<span class="fw-mode-picker-title">Experience Mode</span>' +
          '<button type="button" class="fw-mode-picker-close" aria-label="Close mode picker">&times;</button>' +
        '</div>' +
        '<div class="fw-mode-picker-list" role="menu"></div>' +
      '</div>';
    backdrop.addEventListener("click", (ev) => {
      if (ev.target === backdrop) closeModePicker();
    });
    const closeBtn = backdrop.querySelector(".fw-mode-picker-close");
    if (closeBtn) closeBtn.addEventListener("click", closeModePicker);
    document.body.appendChild(backdrop);
    backdrop.addEventListener("cancel", ev => { ev.preventDefault(); closeModePicker(); });
    backdrop.addEventListener("keydown", ev => {
      if (!["ArrowUp","ArrowDown","Home","End"].includes(ev.key)) return;
      const items = Array.from(backdrop.querySelectorAll("[role=menuitemradio]"));
      const index = items.indexOf(ev.target);
      if (index < 0) return;
      ev.preventDefault();
      const next = ev.key === "Home" ? 0 : ev.key === "End" ? items.length - 1
        : (index + (ev.key === "ArrowUp" ? -1 : 1) + items.length) % items.length;
      items[next].focus();
    });
    return backdrop;
  }

  function openModePicker() {
    const bd = ensurePicker();
    renderPickerOptions();
    bd.hidden = false;
    if (!bd.open) { if (typeof bd.showModal === "function") bd.showModal(); else bd.setAttribute("open", ""); }
    const activeOpt = bd.querySelector(".fw-mode-picker-opt.is-active") || bd.querySelector(".fw-mode-picker-opt");
    if (activeOpt && typeof activeOpt.focus === "function") activeOpt.focus();
  }

  function closeModePicker() {
    if (backdrop) {
      if (typeof backdrop.close === "function") backdrop.close(); else backdrop.removeAttribute("open");
      backdrop.hidden = true;
    }
  }

  window.fwOpenModePicker = openModePicker;
  window.fwCloseModePicker = closeModePicker;

  // Ensure initial sync of Live Pipeline & floating Subagents | CORE pill once all scripts mount
  if (typeof window.__fwRefreshOrchPipeline === "function") {
    try { window.__fwRefreshOrchPipeline(); } catch (_) {}
  }
})();
