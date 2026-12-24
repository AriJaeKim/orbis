  function setInboxOpen(open, tab) {
    const bd = document.getElementById("inboxBackdrop");
    if (!bd) return;
    if (rightDrawerEl) {
      rightDrawerEl.style.transform = "";
    }
    bd.classList.remove("is-dragging");
    const isOpen = bd.classList.contains("is-open");
    if (open) {
      mountForOverlay(bd, _ibOrig);
      if (tab) selectRightDrawerTab(tab);
      if (!isOpen) {
        const btn = document.getElementById("openInboxBtn");
        if (btn) btn.click();
        else bd.classList.add("is-open");
      }
    } else if (isOpen) {
      const closeBtn = document.getElementById("closeInboxBtn");
      if (closeBtn) closeBtn.click();
      else bd.classList.remove("is-open");
      restoreFromOverlay(bd, _ibOrig);
    }
    syncRightDrawerOpeners();
  }

  window.__fwOpenRightDrawer = (tab) => setInboxOpen(true, tab || activeRightTab);
  window.__fwCloseRightDrawer = () => setInboxOpen(false);
  window.__fwToggleRightDrawer = (tab) => {
    const bd = document.getElementById("inboxBackdrop");
    const isOpen = !!(bd && bd.classList.contains("is-open"));
    setInboxOpen(!isOpen, tab || activeRightTab);
  };
  window.__fwSelectRightDrawerTab = selectRightDrawerTab;

  const orchRightDrawerBtn = document.getElementById("orchRightDrawerBtn");
  if (orchRightDrawerBtn) {
    orchRightDrawerBtn.addEventListener("click", (e) => {
      e.preventDefault();
      e.stopPropagation();
      window.__fwToggleRightDrawer();
    });
  }
  if (inboxBd && typeof MutationObserver === "function") {
    new MutationObserver(syncRightDrawerOpeners).observe(inboxBd, { attributes: true, attributeFilter: ["class"] });
  }
  syncRightDrawerOpeners();

  const SWIPE_PREFS_KEY = "fw.drawerSwipePrefs.v1";
  const SWIPE_SENS_PRESETS = {
    low: { lockPx: 22, angleRatio: 2.2, distPx: 96, velMinPx: 54, velThresh: 0.65 },
    balanced: { lockPx: 18, angleRatio: 1.8, distPx: 72, velMinPx: 40, velThresh: 0.5 },
    high: { lockPx: 14, angleRatio: 1.4, distPx: 48, velMinPx: 28, velThresh: 0.38 }
  };
  const SWIPE_ZONE_PRESETS = {
    edge: 0.38,
    wide: 0.68,
    anywhere: 1.0
  };
  function loadSwipePrefs() {
    try {
      const p = JSON.parse(localStorage.getItem(SWIPE_PREFS_KEY) || "null");
      if (p && typeof p === "object") {
        return {
          enabled: p.enabled !== false,
          zone: SWIPE_ZONE_PRESETS[p.zone] ? p.zone : "anywhere",
          sensitivity: SWIPE_SENS_PRESETS[p.sensitivity] ? p.sensitivity : "low"
        };
      }
    } catch (_) {}
    return { enabled: true, zone: "anywhere", sensitivity: "low" };
  }
  function saveSwipePrefs(p) {
    try { localStorage.setItem(SWIPE_PREFS_KEY, JSON.stringify(p)); } catch (_) {}
  }

  // Inject Komikku-style Drawer Swipes settings into Settings -> General
  (function mountSwipeSettings() {
    const genPanel = document.querySelector(
      '[data-settings-page-panel="general"] .stack, [data-settings-page-panel="general"], [data-settings-panel="general"] .stack, [data-settings-panel="general"]');
    if (!genPanel || document.getElementById("settingsDrawerSwipesGroup")) return;
    const grp = document.createElement("div");
    grp.id = "settingsDrawerSwipesGroup";
    grp.className = "setting-group";
    grp.style.cssText = "margin-top:10px;";
    const p = loadSwipePrefs();
    grp.innerHTML =
      '<div class="setting-group-label">Drawer Swipes</div>' +
      '<div class="switch-row" style="margin-top:4px;">' +
        '<div style="min-width:0;flex:1;"><div class="switch-label">Swipe to Open Drawers</div>' +
        '<div class="switch-sub">Angle-locked horizontal swipes (prevents accidental triggers while scrolling)</div></div>' +
        '<button class="hw-toggle" id="settingsSwipeEnabledSw" type="button" role="switch" aria-checked="' + p.enabled + '" aria-label="Swipe to Open Drawers"></button>' +
      '</div>' +
      '<div style="margin-top:8px;"><div class="switch-sub" style="margin-bottom:4px;">Start Zone (Reach)</div>' +
        '<div style="display:flex;gap:6px;flex-wrap:wrap;" id="settingsSwipeZoneBar">' +
          '<button class="mini-btn" type="button" data-swipe-zone="edge">Edge</button>' +
          '<button class="mini-btn" type="button" data-swipe-zone="wide">Wide</button>' +
          '<button class="mini-btn" type="button" data-swipe-zone="anywhere">Anywhere</button>' +
        '</div>' +
      '</div>' +
      '<div style="margin-top:8px;"><div class="switch-sub" style="margin-bottom:4px;">Sensitivity (Swipe Distance &amp; Angle Lock)</div>' +
        '<div style="display:flex;gap:6px;flex-wrap:wrap;" id="settingsSwipeSensBar">' +
          '<button class="mini-btn" type="button" data-swipe-sens="low">Low (Far)</button>' +
          '<button class="mini-btn" type="button" data-swipe-sens="balanced">Balanced</button>' +
          '<button class="mini-btn" type="button" data-swipe-sens="high">High</button>' +
        '</div>' +
      '</div>';
    genPanel.appendChild(grp);
    const syncUi = () => {
      const cur = loadSwipePrefs();
      const sw = document.getElementById("settingsSwipeEnabledSw");
      if (sw) sw.setAttribute("aria-checked", String(cur.enabled));
      grp.querySelectorAll("[data-swipe-zone]").forEach((b) => b.classList.toggle("is-accent", b.getAttribute("data-swipe-zone") === cur.zone));
      grp.querySelectorAll("[data-swipe-sens]").forEach((b) => b.classList.toggle("is-accent", b.getAttribute("data-swipe-sens") === cur.sensitivity));
    };
    syncUi();
    document.getElementById("settingsSwipeEnabledSw")?.addEventListener("click", () => {
      const cur = loadSwipePrefs();
      cur.enabled = !cur.enabled;
      saveSwipePrefs(cur);
      syncUi();
      if (typeof showToast === "function") showToast(cur.enabled ? "Drawer swipes enabled" : "Drawer swipes off");
    });
    grp.querySelectorAll("[data-swipe-zone]").forEach((b) => b.addEventListener("click", () => {
      const cur = loadSwipePrefs();
      cur.zone = b.getAttribute("data-swipe-zone") || "anywhere";
      saveSwipePrefs(cur);
      syncUi();
      if (typeof showToast === "function") showToast("Swipe zone: " + b.textContent);
    }));
    grp.querySelectorAll("[data-swipe-sens]").forEach((b) => b.addEventListener("click", () => {
      const cur = loadSwipePrefs();
      cur.sensitivity = b.getAttribute("data-swipe-sens") || "low";
      saveSwipePrefs(cur);
      syncUi();
      if (typeof showToast === "function") showToast("Swipe sensitivity: " + b.textContent);
    }));
  })();

  let sx = null;
  let sy = null;
  let startTime = 0;
  let lastDx = 0;
  let tracking = false;
  let axisLock = null;
  let dragMode = null; // "open-right" | "close-right" | "open-left" | "close-left"
  let activeDrawerW = 300;
  let leftCloseTimer = null;
  let rightCloseTimer = null;
  let suppressDrawerHandleClickUntil = 0;

  function clearLeftCloseTimer() {
    if (leftCloseTimer) {
      window.clearTimeout(leftCloseTimer);
      leftCloseTimer = null;
    }
  }
  function clearRightCloseTimer() {
    if (rightCloseTimer) {
      window.clearTimeout(rightCloseTimer);
      rightCloseTimer = null;
    }
  }

  function hasHorizontalScrollAncestor(el) {
    let cur = el;
    while (cur && cur !== document.body && cur !== document.documentElement) {
      if (cur.nodeType === 1) {
        const cw = cur.clientWidth;
        const sw = cur.scrollWidth;
        if (cw > 0 && sw > cw + 4) {
          const ox = window.getComputedStyle ? window.getComputedStyle(cur).overflowX : "";
          if (ox === "auto" || ox === "scroll") return true;
        }
      }
      cur = cur.parentElement;
    }
    return false;
  }

  function clearLeftDragStyles() {
    if (sidebar) {
      sidebar.classList.remove("is-dragging");
      sidebar.style.removeProperty("transition");
      sidebar.style.removeProperty("transform");
    }
    if (backdrop) {
      backdrop.classList.remove("is-dragging");
      backdrop.style.removeProperty("transition");
      backdrop.style.removeProperty("opacity");
    }
  }

  function clearRightDragStyles() {
    if (inboxBd) {
      inboxBd.classList.remove("is-dragging");
      inboxBd.style.removeProperty("transition");
      inboxBd.style.removeProperty("opacity");
    }
    if (rightDrawerEl) {
      rightDrawerEl.style.removeProperty("transition");
      rightDrawerEl.style.removeProperty("transform");
    }
  }

  let gesturePrefs;
  function resetSwipeState() {
    window.removeEventListener("touchmove", onDrawerMove, true);
    clearLeftDragStyles();
    clearRightDragStyles();
    if (backdrop && sidebar && !sidebar.classList.contains("is-open")) {
      backdrop.hidden = true;
      backdrop.classList.remove("is-closing");
    }
    sx = null;
    sy = null;
    startTime = 0;
    lastDx = 0;
    tracking = false;
    axisLock = null;
    dragMode = null;
    window.__fwSwipeAxisLock = null;
  }

  // Capture-phase listeners on window so full-height swipes (top/middle/bottom) never get swallowed by child stopPropagation
  window.addEventListener("touchstart", (ev) => {
    const prefs = loadSwipePrefs();
    if (!prefs.enabled || window.innerWidth > 1023 || !ev.touches || ev.touches.length !== 1) {
      resetSwipeState();
      return;
    }
    if (window.__fwOrbDragging || document.querySelector(".bottom-nav.is-dragging")) {
      resetSwipeState();
      return;
    }
    const tgt = ev.target;
    // Do not intercept behind open modal sheets (Auto model sheet, Settings, Mode picker, Glossary, or other dialogs)
    if (document.querySelector("dialog[open], #fwModelSheet.is-open, #settingsBackdrop.is-open, .fw-mode-picker-backdrop:not([hidden]), .glossary-backdrop.is-open")) {
      resetSwipeState();
      return;
    }
    // A drag on a switch or its label belongs to the control, even in the anywhere zone.
    if (tgt?.closest?.("button, input, textarea, select, label, a, [contenteditable='true'], " +
        "[role='button'], [role='switch'], [role='checkbox'], [role='slider'], .hw-toggle, .bottom-nav")) {
      resetSwipeState();
      return;
    }
    // Ignore genuine horizontally scrollable containers (el.scrollWidth > el.clientWidth + 4)
    if (tgt && hasHorizontalScrollAncestor(tgt)) {
      resetSwipeState();
      return;
    }
    clearLeftCloseTimer();
    clearRightCloseTimer();
    sx = ev.touches[0].clientX;
    sy = ev.touches[0].clientY;
    startTime = Date.now();
    lastDx = 0;
    tracking = true;
    axisLock = null;
    dragMode = null;
    window.__fwSwipeAxisLock = null;
    gesturePrefs = prefs;
    window.addEventListener("touchmove", onDrawerMove, { capture: true, passive: false });
  }, { capture: true, passive: true });

  function onDrawerMove(ev) {
    if (window.__fwOrbDragging || document.querySelector(".bottom-nav.is-dragging")) {
      resetSwipeState();
      return;
    }
    if (!tracking || sx == null || sy == null || !ev.touches || ev.touches.length !== 1) return;
    const prefs = gesturePrefs;
    const sens = SWIPE_SENS_PRESETS[prefs.sensitivity] || SWIPE_SENS_PRESETS.low;
    const zoneFrac = SWIPE_ZONE_PRESETS[prefs.zone] || 1.0;
    const dx = ev.touches[0].clientX - sx;
    const dy = ev.touches[0].clientY - sy;
    const adx = Math.abs(dx);
    const ady = Math.abs(dy);
    lastDx = dx;

    if (!axisLock) {
      if (adx < sens.lockPx && ady < sens.lockPx) return;
      axisLock = adx >= ady * sens.angleRatio ? "h" : "v";
      window.__fwSwipeAxisLock = axisLock;
      if (axisLock === "v") {
        window.removeEventListener("touchmove", onDrawerMove, true);
        return;
      }

      const inboxOpen = !!(inboxBd && inboxBd.classList.contains("is-open"));
      const threadsOpen = !!(sidebar && sidebar.classList.contains("is-open"));
      if (inboxOpen && dx > 0) {
        dragMode = "close-right";
        activeDrawerW = (rightDrawerEl && rightDrawerEl.offsetWidth) || Math.min(window.innerWidth * 0.92, 430);
        if (inboxBd) {
          inboxBd.classList.add("is-dragging");
          inboxBd.style.setProperty("transition", "none", "important");
        }
        if (rightDrawerEl) {
          rightDrawerEl.style.setProperty("transition", "none", "important");
        }
      } else if (threadsOpen && dx < 0) {
        dragMode = "close-left";
        activeDrawerW = (sidebar && sidebar.offsetWidth) || Math.min(300, window.innerWidth * 0.86);
        if (sidebar) {
          sidebar.classList.add("is-dragging");
          sidebar.style.setProperty("transition", "none", "important");
        }
        if (backdrop) {
          backdrop.classList.remove("is-closing");
          backdrop.hidden = false;
          backdrop.classList.add("is-dragging");
          backdrop.style.setProperty("transition", "none", "important");
        }
      } else if (!inboxOpen && !threadsOpen) {
        const w = window.innerWidth;
        const canOpenRight = zoneFrac >= 1.0 || sx >= w * (1 - zoneFrac);
        const canOpenLeft = zoneFrac >= 1.0 || sx <= w * zoneFrac;
        if (dx < 0 && canOpenRight && rightDrawerEl && inboxBd) {
          dragMode = "open-right";
          activeDrawerW = rightDrawerEl.offsetWidth || Math.min(w * 0.92, 430);
          mountForOverlay(inboxBd, _ibOrig);
          inboxBd.classList.add("is-dragging");
          inboxBd.style.setProperty("transition", "none", "important");
          rightDrawerEl.style.setProperty("transition", "none", "important");
        } else if (dx > 0 && canOpenLeft && sidebar) {
          dragMode = "open-left";
          activeDrawerW = sidebar.offsetWidth || Math.min(300, w * 0.86);
          mountForOverlay(backdrop, _bdOrig);
          mountForOverlay(sidebar, _sbOrig);
          sidebar.classList.add("is-dragging");
          sidebar.style.setProperty("transition", "none", "important");
          if (backdrop) {
            backdrop.classList.remove("is-closing");
            backdrop.hidden = false;
            backdrop.classList.add("is-dragging");
            backdrop.style.setProperty("transition", "none", "important");
          }
        }
      }
    }
    if (axisLock === "v" || !dragMode) return;
    if (ev.cancelable) ev.preventDefault();

    const drawerW = activeDrawerW || 300;
    if (dragMode === "open-right" && rightDrawerEl) {
      const clamped = Math.max(0, Math.min(drawerW, drawerW + dx));
      const progress = Math.max(0, Math.min(1, 1 - clamped / drawerW));
      rightDrawerEl.style.transform = "translateX(" + clamped + "px)";
      if (inboxBd) inboxBd.style.opacity = String(progress);
    } else if (dragMode === "close-right" && rightDrawerEl) {
      const clamped = Math.max(0, Math.min(drawerW, dx));
      const progress = Math.max(0, Math.min(1, 1 - clamped / drawerW));
      rightDrawerEl.style.transform = "translateX(" + clamped + "px)";
      if (inboxBd) inboxBd.style.opacity = String(progress);
    } else if (dragMode === "open-left" && sidebar) {
      const clamped = Math.max(-drawerW, Math.min(0, -drawerW + dx));
      const progress = Math.max(0, Math.min(1, 1 + clamped / drawerW));
      sidebar.style.transform = "translateX(" + clamped + "px)";
      if (backdrop) backdrop.style.opacity = String(progress);
    } else if (dragMode === "close-left" && sidebar) {
      const clamped = Math.max(-drawerW, Math.min(0, dx));
      const progress = Math.max(0, Math.min(1, 1 + clamped / drawerW));
      sidebar.style.transform = "translateX(" + clamped + "px)";
      if (backdrop) backdrop.style.opacity = String(progress);
    }
  }

