(function () {
  "use strict";
  const sheet = document.getElementById("fwModelSheet");
  if (!sheet) return;
  const closeBtn = document.getElementById("fwMsCloseBtn");
  const doneBtn = document.getElementById("fwMsDoneBtn");
  const searchEl = document.getElementById("fwMsSearch");
  const provBar = document.getElementById("fwMsProviders");
  const listEl = document.getElementById("fwMsList");
  const effortRow = document.getElementById("fwMsEffortRow");
  const accessRow = document.getElementById("fwMsAccessRow");
  const summaryEl = document.getElementById("fwMsSummary");

  const ORBIS_FAVORITE_MODELS_KEY = "fw.favoriteModels.v1";
  const autoModel = { id: "Auto", provider: "Auto", label: "Auto (Smart Route)" };
  const favorites = new Set();
  try {
    const saved = JSON.parse(localStorage.getItem(ORBIS_FAVORITE_MODELS_KEY));
    if (Array.isArray(saved)) saved.forEach(key => {
      if (typeof key === "string") favorites.add(key);
    });
  } catch (_) { /* Storage may be unavailable or corrupt. */ }

  function modelKey(model) {
    const profile = window.fwCodexApiProfiles?.get(model.provider);
    return JSON.stringify([profile?.id || model.provider, model.id]);
  }

  let catalog = [];
  let selProvider = "Auto";
  let selModel = "Auto";
  let selEffort = "Auto";
  let selAccess = "Default";

  const { getCatalog, fmtEff, getLiveStatusForGroup, syncOrchTargetFromSheet } = fwSheetCatalog;
  function findCatalogItem(prov, modelId) {
    return catalog.find((m) =>
      m.id === modelId &&
      (m.provider === prov || (prov === "Gemini" && m.provider === "Antigravity"))
    ) || null;
  }

  function readFromDom() {
    const fam = document.getElementById("composerFamily")?.value || "Auto";
    const mod = document.getElementById("composerModel")?.value || "Auto";
    const eff = document.getElementById("composerEffort")?.value || "Auto";
    const acc = document.getElementById("composerAccess")?.value || "Default";
    selProvider = fam;
    selModel = mod;
    selEffort = fmtEff(eff);
    selAccess = acc;
  }

  let projectPicker = null;
  window.fwPickProjectModel = (current, onChange) => {
    projectPicker = { current, onChange };
    openModelSheet();
  };
  function syncToDom() {
    if (projectPicker) {
      const target = selProvider === "Auto" ? null : { provider: selProvider, model: selModel, effort: selEffort };
      projectPicker.current = target;
      projectPicker.onChange(target);
      return;
    }
    window.__fwExplicitComposerTarget = !(selProvider === "Auto" && (!selModel || selModel === "Auto"));
    const famEl = document.getElementById("composerFamily");
    const modEl = document.getElementById("composerModel");
    const effEl = document.getElementById("composerEffort");
    const accEl = document.getElementById("composerAccess");

    if (famEl) {
      if (!Array.from(famEl.options).some((o) => o.value === selProvider)) {
        const opt = document.createElement("option");
        opt.value = selProvider;
        opt.textContent = selProvider === "Antigravity" ? "Gemini" : selProvider;
        famEl.appendChild(opt);
      }
      famEl.value = selProvider;
      famEl.dispatchEvent(new Event("change", { bubbles: true }));
    }
    if (modEl) {
      if (!Array.from(modEl.options).some((o) => o.value === selModel)) {
        const opt = document.createElement("option");
        opt.value = selModel;
        opt.textContent = typeof window.fwModelDisplayLabel === "function" ? window.fwModelDisplayLabel(selProvider, selModel) : selModel;
        modEl.appendChild(opt);
      }
      modEl.value = selModel;
      modEl.dispatchEvent(new Event("change", { bubbles: true }));
    }
    if (effEl) {
      if (!Array.from(effEl.options).some((o) => o.value === selEffort)) {
        const opt = document.createElement("option");
        opt.value = selEffort;
        opt.textContent = "Effort: " + selEffort;
        effEl.appendChild(opt);
      }
      effEl.value = selEffort;
      effEl.dispatchEvent(new Event("change", { bubbles: true }));
    }
    if (accEl) {
      accEl.value = selAccess;
      accEl.dispatchEvent(new Event("change", { bubbles: true }));
    }
    if (typeof window.__syncComposerTargetPill === "function") {
      window.__syncComposerTargetPill();
    }
    syncOrchTargetFromSheet(selProvider, selModel, selEffort, selAccess);
  }

  function renderEfforts() {
    if (!effortRow) return;
    effortRow.replaceChildren();
    const item = selProvider === "Auto" || selModel === "Auto" ? null : findCatalogItem(selProvider, selModel);
    const efforts = item && Array.isArray(item.efforts) && item.efforts.length
      ? (window.fwPromptEfforts?.(item.efforts, item.id) || item.efforts).map(fmtEff)
      : (typeof window.fwModelEfforts === "function" ? window.fwModelEfforts(selProvider, selModel) : ["Auto"]);
    if (!efforts.includes(selEffort)) {
      selEffort = item && item.default_effort ? fmtEff(item.default_effort) : efforts[0];
      if (!efforts.includes(selEffort)) selEffort = efforts[0];
    }
    efforts.forEach((eff) => {
      const b = document.createElement("button");
      b.type = "button";
      b.className = "fw-ms-pill" + (selEffort === eff ? " is-active" : "");
      b.textContent = eff;
      b.setAttribute("data-ms-effort", eff.toLowerCase());
      b.setAttribute("aria-pressed", String(selEffort === eff));
      b.addEventListener("click", () => {
        selEffort = eff;
        syncToDom();
        renderEfforts();
        effortRow.querySelector(".is-active")?.focus();
        renderSummary();
      });
      effortRow.appendChild(b);
    });
  }

  function renderAccess() {
    if (!accessRow) return;
    accessRow.querySelectorAll("[data-ms-access]").forEach((btn) => {
      const val = btn.getAttribute("data-ms-access") || "Default";
      const on = val === selAccess || (selAccess === "Ask First" && val === "Default");
      btn.classList.toggle("is-active", on);
      btn.setAttribute("aria-pressed", String(on));
    });
  }

  function renderSummary() {
    if (!summaryEl) return;
    const label = selProvider === "Auto"
      ? "Auto (Smart Route)"
      : (typeof window.fwModelDisplayLabel === "function" ? window.fwModelDisplayLabel(selProvider, selModel) : selModel);
    summaryEl.textContent = label + " · Effort: " + selEffort;
  }

  const groupOf = m => m.provider_group || m.provider;
  const groupLabel = group => group === "Gemini" ? "Gemini / Antigravity" : group;
  const defaults = new Map();
  let visibleModels = [];

  function renderProviders() {
    const previous = provBar.value;
    const groups = new Set(["Auto", ...catalog.map(groupOf)]);
    provBar.replaceChildren(new Option("All", ""));
    for (const group of groups) provBar.add(new Option(groupLabel(group), group));
    provBar.value = groups.has(previous) ? previous : "";
  }

  function updateSelection() {
    for (const card of listEl.querySelectorAll(".fw-ms-card")) {
      const { msProvider, msModelId } = card.dataset;
      const selected = msModelId === selModel && (msProvider === selProvider ||
        (selProvider === "Gemini" && msProvider === "Antigravity"));
      card.setAttribute("aria-pressed", String(selected));
      card.parentElement.classList.toggle("is-selected", selected);
    }
  }

  function setStar(star, on) {
    star.setAttribute("aria-pressed", String(on));
    star.textContent = on ? "★" : "☆";
  }

  const monograms = new Map([
    ["Auto", "A"], ["Antigravity", "AG"], ["Codex", "CX"], ["Claude", "CL"],
    ["Local", "L"], ["Bonsai (Local)", "B"]
  ]);

  function createRow(model) {
    const { id, provider, label = id } = model;
    const key = modelKey(model);
    const row = document.createElement("div");
    row.className = "fw-ms-row";
    const card = document.createElement("button");
    card.type = "button";
    card.className = "fw-ms-card";
    card.dataset.msModelId = id;
    card.dataset.msProvider = provider;
    card.innerHTML = '<span class="fw-ms-radio" aria-hidden="true"></span>' +
      '<span class="fw-ms-monogram" aria-hidden="true"></span>' +
      '<span class="fw-ms-info"><span class="fw-ms-name"></span><span class="fw-ms-sub"></span></span>';
    card.querySelector(".fw-ms-monogram").textContent = window.fwCodexApiProfiles?.has(provider)
      ? "API" : monograms.get(provider) || provider.slice(0, 2).toUpperCase();
    const name = card.querySelector(".fw-ms-name");
    name.textContent = label;
    if (defaults.get(provider) === id) {
      const badge = document.createElement("span");
      badge.className = "fw-ms-default";
      badge.textContent = "Default";
      name.append(badge);
    }
    const status = getLiveStatusForGroup(groupOf(model), model.badge);
    card.querySelector(".fw-ms-sub").textContent = model === autoModel ? "Quota-aware routing"
      : provider + (status.cls ? " · " + status.text : "");
    card.addEventListener("click", () => {
      if (model === autoModel || provider !== selProvider || id !== selModel) {
        selProvider = provider;
        selModel = id;
        selEffort = fmtEff(model.default_effort || model.efforts?.[0] || "auto");
      }
      renderEfforts();
      syncToDom();
      updateSelection();
      renderSummary();
    });

    const star = document.createElement("button");
    star.className = "fw-ms-star";
    star.type = "button";
    star.dataset.favoriteKey = key;
    star.setAttribute("aria-label", "Favorite " + label);
    star.title = provider;
    star.addEventListener("click", () => {
      if (favorites.has(key)) favorites.delete(key);
      else favorites.add(key);
      try {
        localStorage.setItem(ORBIS_FAVORITE_MODELS_KEY, JSON.stringify([...favorites]));
      } catch (_) { /* Keep working in memory for this session. */ }
      const inFavorites = star.closest("#fwMsFavorites");
      renderFavorites();
      if (inFavorites) listEl.querySelector("#fwMsFavorites summary").focus();
    });
    row.append(card, star);
    return row;
  }

  function createGroup(title) {
    const section = document.createElement("details");
    section.open = true;
    const summary = document.createElement("summary");
    summary.textContent = title;
    section.append(summary);
    listEl.append(section);
    return section;
  }

  function note(message) {
    const el = document.createElement("p");
    el.className = "fw-ms-note";
    el.textContent = message;
    return el;
  }

  function renderFavorites() {
    const section = document.getElementById("fwMsFavorites");
    if (!section) return;
    const pinned = visibleModels.filter(m => favorites.has(modelKey(m)));
    section.replaceChildren(section.firstElementChild, ...pinned.map(createRow));
    if (!pinned.length) section.append(note(favorites.size
      ? "No favorites match this view." : "Star a model to keep it here."));
    for (const star of listEl.querySelectorAll(".fw-ms-star")) {
      setStar(star, favorites.has(star.dataset.favoriteKey));
    }
    updateSelection();
  }

  function renderList() {
    const filter = provBar.value;
    const label = document.getElementById("fwMsFilterLabel");
    label.textContent = provBar.selectedOptions[0].text;
    provBar.parentElement.classList.toggle("is-active", Boolean(filter));
    provBar.parentElement.title = "Filter by provider · " + label.textContent;
    const q = searchEl.value.trim().toLowerCase();
    listEl.replaceChildren();
    listEl.scrollTop = 0;
    visibleModels = [autoModel, ...catalog].filter(m =>
      (!filter || groupOf(m) === filter) &&
      (!q || [m.label, m.id, m.provider, groupLabel(groupOf(m))].some(
        value => String(value || "").toLowerCase().includes(q))));
    if (!visibleModels.length) {
      listEl.append(note("No models match your search."));
      return;
    }
    if (visibleModels.includes(autoModel)) listEl.append(createRow(autoModel));
    createGroup("★ Favorites").id = "fwMsFavorites";
    const groups = new Map();
    for (const model of visibleModels) {
      if (model === autoModel) continue;
      const group = groupOf(model);
      if (!groups.has(group)) groups.set(group, createGroup(groupLabel(group)));
      groups.get(group).append(createRow(model));
    }
    renderFavorites();
  }

  function renderAll() {
    catalog = getCatalog();
    renderProviders();
    // Resolve badges before filtering, using the same defaults as composer dispatch.
    defaults.clear();
    for (const m of catalog) {
      const preferred = window.fwCodexApiProfiles?.get(m.provider)?.defaultModel
        || window.FW_COMPOSER_DEFAULTS?.[m.provider];
      const matches = preferred && (m.label === preferred || m.id === preferred);
      if (!defaults.has(m.provider) || matches || m.is_default) {
        defaults.set(m.provider, m.id);
      }
    }
    renderList();
    renderEfforts();
    renderAccess();
    renderSummary();
  }

  let msCloseTimer = null;
  let msSuppressClickUntil = 0;
  const msReducedMotion = () => !!(window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches);
  const msPanel = sheet.querySelector(".fw-ms-panel");

  function clearModelSheetInline() {
    if (msPanel) {
      msPanel.style.removeProperty("transform");
      msPanel.style.removeProperty("transition");
    }
    sheet.style.removeProperty("opacity");
    sheet.style.removeProperty("transition");
  }

  function cancelClose() {
    if (msCloseTimer) {
      window.clearTimeout(msCloseTimer);
      msCloseTimer = null;
    }
  }

  function openModelSheet() {
    cancelClose();
    readFromDom();
    if (projectPicker) {
      selProvider = projectPicker.current?.provider || "Auto";
      selModel = projectPicker.current?.model || "Auto";
      selEffort = projectPicker.current?.effort || "Auto";
    }
    provBar.value = "";
    if (searchEl) searchEl.value = "";
    renderAll();
    sheet.classList.remove("is-closing", "is-dragging");
    clearModelSheetInline();
    if (typeof sheet.showModal === "function") {
      if (!sheet.open) {
        try { sheet.showModal(); } catch (_) {}
      }
    }
    if (!msReducedMotion() && msPanel) {
      void msPanel.offsetHeight;
    }
    sheet.classList.add("is-open");
    sheet.setAttribute("aria-hidden", "false");
    const targetBtn = document.getElementById("composerTargetPill");
    if (targetBtn) targetBtn.setAttribute("aria-expanded", "true");
    const orchBtn = document.getElementById("orchTargetBtn");
    if (orchBtn) orchBtn.setAttribute("aria-expanded", "true");
  }

  function finishCloseModelSheet() {
    msCloseTimer = null;
    sheet.classList.remove("is-open", "is-closing", "is-dragging");
    clearModelSheetInline();
    if (typeof sheet.close === "function" && sheet.open) {
      try { sheet.close(); } catch (_) {}
    }
    sheet.setAttribute("aria-hidden", "true");
  }

  function closeModelSheet() {
    projectPicker = null;
    cancelClose();
    const targetBtn = document.getElementById("composerTargetPill");
    if (targetBtn) targetBtn.setAttribute("aria-expanded", "false");
    const orchBtn = document.getElementById("orchTargetBtn");
    if (orchBtn) orchBtn.setAttribute("aria-expanded", "false");
    if (!sheet.open && !sheet.classList.contains("is-open")) {
      finishCloseModelSheet();
      return;
    }
    if (msReducedMotion() || !msPanel) {
      finishCloseModelSheet();
      return;
    }
    sheet.classList.remove("is-open", "is-dragging");
    sheet.classList.add("is-closing");
    msCloseTimer = window.setTimeout(finishCloseModelSheet, 230);
  }

  sheet.addEventListener("cancel", (e) => {
    e.preventDefault();
    closeModelSheet();
  });

  window.fwOpenModelSheet = openModelSheet;
  window.fwCloseModelSheet = closeModelSheet;
  window.__fwRefreshModelSheet = () => {
    if (sheet.classList.contains("is-open")) {
      if (!projectPicker) readFromDom();
      renderAll();
    }
  };

  wireModelSheetGestures({
    sheet, msPanel, provBar, searchEl, renderAll, readFromDom, closeModelSheet,
    cancelClose, suppressClickUntil: until => { msSuppressClickUntil = until; }
  });

  // Intercept Main Chat's Auto/Model button and Orbis Prompter's model trigger so both open #fwModelSheet
  document.addEventListener("click", (e) => {
    if (Date.now() < msSuppressClickUntil) return;
    const ob = e.target && e.target.closest ? e.target.closest("#orchTargetBtn, #orbitModelSheetBtn, #orbitAutoPill") : null;
    if (!ob) return;
    e.preventDefault();
    e.stopImmediatePropagation();
    const oldSheet = document.getElementById("orchTargetSheet");
    if (oldSheet) oldSheet.hidden = true;
    openModelSheet();
  }, true);

  closeBtn?.addEventListener("click", closeModelSheet);
  doneBtn?.addEventListener("click", closeModelSheet);
  sheet.addEventListener("click", (e) => {
    if (e.target === sheet) closeModelSheet();
  });
  document.addEventListener("keydown", (e) => {
    if (e.isComposing || e.keyCode === 229) return;
    if (e.key === "Escape" && sheet.classList.contains("is-open") && !e.defaultPrevented && !window.__fwLayerOccluded?.(sheet)) {
      e.preventDefault();
      closeModelSheet();
    }
  });
  searchEl?.addEventListener("input", renderList);
  provBar.addEventListener("change", renderList);
  accessRow?.addEventListener("click", (e) => {
    const btn = e.target.closest("[data-ms-access]");
    if (!btn) return;
    selAccess = btn.getAttribute("data-ms-access") || "Default";
    syncToDom();
    renderAccess();
  });

  // Add a clean trigger button in Settings -> Model + Effort Routing so Settings also opens #fwModelSheet
  function mountSettingsSheetTrigger() {
    const grp = document.getElementById("fwAiRoutingGroup");
    if (!grp || document.getElementById("fwSettingsOpenModelSheetBtn")) return;
    const btn = document.createElement("button");
    btn.type = "button";
    btn.id = "fwSettingsOpenModelSheetBtn";
    btn.className = "keycap-btn is-accent";
    btn.style.marginTop = "6px";
    btn.textContent = "Choose Model & Effort…";
    btn.addEventListener("click", openModelSheet);
    grp.appendChild(btn);
  }
  mountSettingsSheetTrigger();
  setTimeout(mountSettingsSheetTrigger, 600);
})();
