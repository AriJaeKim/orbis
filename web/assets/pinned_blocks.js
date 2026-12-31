(() => {
  "use strict";
  const PIN_KEY = "fw_pinned_blocks_v1";
  const COLLAPSE_KEY = "fw_pinned_dock_collapsed_v1";
  const SVGNS = "http://www.w3.org/2000/svg";

  function makePinSvg(size) {
    const svg = document.createElementNS(SVGNS, "svg");
    svg.setAttribute("width", String(size || 14));
    svg.setAttribute("height", String(size || 14));
    svg.setAttribute("viewBox", "0 0 24 24");
    svg.setAttribute("fill", "none");
    svg.setAttribute("stroke", "currentColor");
    svg.setAttribute("stroke-width", "2");
    svg.setAttribute("stroke-linecap", "round");
    svg.setAttribute("stroke-linejoin", "round");
    svg.setAttribute("aria-hidden", "true");
    const p1 = document.createElementNS(SVGNS, "path");
    p1.setAttribute("d", "M12 17v5");
    const p2 = document.createElementNS(SVGNS, "path");
    p2.setAttribute("d", "M9 10.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16a1 1 0 0 0 1 1h12" +
      "a1 1 0 0 0 1-1v-.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V7a1 1 0 0 1 1-1 2 2 0 0 0 0-4H8a2 2 0 0 0 0 4 1 1 0 0 1 1 1z");
    svg.append(p1, p2);
    return svg;
  }

  function loadPinnedIds() {
    try {
      const arr = JSON.parse(localStorage.getItem(PIN_KEY) || "[]");
      return Array.isArray(arr) ? arr.filter((x) => typeof x === "string" && x.length > 0 && x.length <= 64) : [];
    } catch (_) {
      return [];
    }
  }
  function savePinnedIds(ids) {
    try { localStorage.setItem(PIN_KEY, JSON.stringify(ids)); } catch (_) {}
  }

  let pinnedIds = loadPinnedIds();
  const homePlaceholders = new Map();

  // Create collapsible Pinned Across Pages dock at top of .app-main
  const main = document.querySelector("main.app-main");
  if (!main) return;

  const dock = document.createElement("section");
  dock.id = "fwPinnedDock";
  dock.className = "fw-pin-dock";
  dock.setAttribute("aria-label", "Pinned blocks across pages");
  dock.hidden = true;

  const head = document.createElement("div");
  head.className = "fw-pin-dock-head";

  const titleWrap = document.createElement("div");
  titleWrap.className = "fw-pin-dock-title";
  const titleLabel = document.createElement("span");
  titleLabel.textContent = "Pinned Across Pages";
  const countPill = document.createElement("span");
  countPill.className = "fw-pin-dock-count";
  countPill.id = "fwPinnedDockCount";
  countPill.textContent = "0";
  titleWrap.append(makePinSvg(14), titleLabel, countPill);

  const actions = document.createElement("div");
  actions.className = "fw-pin-dock-actions";
  const toggleBtn = document.createElement("button");
  toggleBtn.type = "button";
  toggleBtn.className = "fw-pin-dock-btn";
  toggleBtn.id = "fwPinnedDockToggle";
  toggleBtn.textContent = "Collapse";
  const unpinAllBtn = document.createElement("button");
  unpinAllBtn.type = "button";
  unpinAllBtn.className = "fw-pin-dock-btn";
  unpinAllBtn.id = "fwPinnedDockClear";
  unpinAllBtn.textContent = "Unpin All";
  actions.append(toggleBtn, unpinAllBtn);

  head.append(titleWrap, actions);

  const grid = document.createElement("div");
  grid.className = "fw-pin-dock-grid";
  grid.id = "fwPinnedDockGrid";

  dock.append(head, grid);
  main.insertBefore(dock, main.firstChild);

  let collapsed = false;
  try { collapsed = localStorage.getItem(COLLAPSE_KEY) === "1"; } catch (_) {}
  function syncDockState() {
    const n = grid.childElementCount;
    dock.hidden = n === 0;
    countPill.textContent = String(n);
    dock.classList.toggle("is-collapsed", collapsed);
    toggleBtn.textContent = collapsed ? "Expand" : "Collapse";
    toggleBtn.setAttribute("aria-expanded", String(!collapsed));
  }

  toggleBtn.addEventListener("click", () => {
    collapsed = !collapsed;
    try { localStorage.setItem(COLLAPSE_KEY, collapsed ? "1" : "0"); } catch (_) {}
    syncDockState();
  });

  function blockPinId(el) {
    return el.getAttribute("data-min-id") || el.id || "";
  }

  function pinBlock(el, save) {
    const id = blockPinId(el);
    if (!id || el.dataset.fwPinned === "1" || !el.parentElement) return;
    if (!homePlaceholders.has(id)) {
      const marker = document.createComment("fw-pin-home:" + id);
      el.parentElement.insertBefore(marker, el);
      homePlaceholders.set(id, marker);
    }
    el.dataset.fwPinned = "1";
    el.classList.remove("is-idle", "is-hidden");
    grid.appendChild(el);
    const btn = el.querySelector(":scope .fw-pin-btn[data-fw-pin-id='" + CSS.escape(id) + "']");
    if (btn) {
      btn.classList.add("is-pinned");
      btn.setAttribute("aria-pressed", "true");
      btn.title = "Unpin from top dock";
      btn.setAttribute("aria-label", "Unpin block");
    }
    if (!pinnedIds.includes(id)) pinnedIds.push(id);
    if (save) savePinnedIds(pinnedIds);
    syncDockState();
  }

  function unpinBlock(el, save) {
    const id = blockPinId(el);
    if (!id) return;
    const marker = homePlaceholders.get(id);
    if (marker && marker.parentNode) {
      marker.parentNode.insertBefore(el, marker);
      marker.remove();
    }
    homePlaceholders.delete(id);
    delete el.dataset.fwPinned;
    const btn = el.querySelector(":scope .fw-pin-btn[data-fw-pin-id='" + CSS.escape(id) + "']");
    if (btn) {
      btn.classList.remove("is-pinned");
      btn.setAttribute("aria-pressed", "false");
      btn.title = "Pin across pages";
      btn.setAttribute("aria-label", "Pin block across pages");
    }
    pinnedIds = pinnedIds.filter((x) => x !== id);
    if (save) savePinnedIds(pinnedIds);
    syncDockState();
  }

  unpinAllBtn.addEventListener("click", () => {
    Array.from(grid.children).forEach((el) => unpinBlock(el, false));
    pinnedIds = [];
    savePinnedIds(pinnedIds);
    syncDockState();
  });

  function installPinButtons() {
    const candidates = document.querySelectorAll("main.app-main [data-min-id], #promptConsolePanel, #fleetRagCard");
    candidates.forEach((el) => {
      if (el.closest("#fwPinnedDock")) return;
      const id = blockPinId(el);
      if (!id) return;
      // Find header action slot
      const headEl = el.querySelector(":scope > .panel-head, :scope > .card-head, :scope > .simple-card-head, :scope > .orb-bar");
      if (!headEl) return;
      if (headEl.querySelector(".fw-pin-btn[data-fw-pin-id='" + CSS.escape(id) + "']")) return;

      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "fw-pin-btn";
      btn.setAttribute("data-fw-pin-id", id);
      btn.setAttribute("aria-pressed", "false");
      btn.setAttribute("aria-label", "Pin block across pages");
      btn.title = "Pin across pages";
      btn.appendChild(makePinSvg(14));
      btn.addEventListener("click", (ev) => {
        ev.stopPropagation();
        if (el.dataset.fwPinned === "1") unpinBlock(el, true);
        else pinBlock(el, true);
      });

      const rightSlot = headEl.querySelector(".fw-head-right, .pc-head-actions, .orb-bar-right");
      if (rightSlot) rightSlot.insertBefore(btn, rightSlot.firstChild);
      else headEl.appendChild(btn);

      if (pinnedIds.includes(id)) {
        pinBlock(el, false);
      }
    });
    syncDockState();
  }

  const PIN_MUTATION_BATCH_MS = 250;
  let installingPins = false;
  function runInstallPinButtons() {
    if (installingPins) return;
    installingPins = true;
    try { installPinButtons(); } finally { installingPins = false; }
  }
  runInstallPinButtons();
  setTimeout(runInstallPinButtons, 500);
  let pinTimer = 0;
  let pinRafId = 0;
  new MutationObserver((records) => {
    if (installingPins || pinTimer || pinRafId) return;
    let hasElementAdd = false;
    for (let i = 0; i < records.length && !hasElementAdd; i++) {
      const added = records[i].addedNodes;
      for (let j = 0; j < added.length; j++) {
        if (added[j].nodeType === 1) { hasElementAdd = true; break; }
      }
    }
    if (!hasElementAdd) return;
    pinTimer = setTimeout(() => {
      pinTimer = 0;
      pinRafId = requestAnimationFrame(() => {
        pinRafId = 0;
        runInstallPinButtons();
      });
    }, PIN_MUTATION_BATCH_MS);
  }).observe(main, { childList: true, subtree: true });
})();
