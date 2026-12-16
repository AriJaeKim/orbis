(function initCollapsibleBottomNav() {
  const nav = document.querySelector(".bottom-nav");
  if (!nav) return;

  // Inject collapsed Orbis/Nav orb toggle + expanded close button (mobile Chats only via CSS)
  if (!document.getElementById("fwNavOrbToggle")) {
    const orb = document.createElement("button");
    orb.type = "button";
    orb.id = "fwNavOrbToggle";
    orb.title = "Open navigation (Chats, Project, Orbis, Monitor, Fleet) and actions (Mode, Settings, New Chat)";
    orb.setAttribute("aria-label", "Open navigation and actions");
    orb.setAttribute("aria-expanded", "false");
    orb.innerHTML =
      '<svg width="22" height="22" viewBox="0 0 22 22" fill="none" aria-hidden="true">' +
      '<circle cx="11" cy="11" r="8.2" stroke="currentColor" stroke-width="1" stroke-opacity="0.32" stroke-dasharray="2 2"/>' +
      '<ellipse cx="11" cy="11" rx="8.6" ry="3.7" transform="rotate(-28 11 11)" stroke="currentColor" stroke-width="1.5"/>' +
      '<ellipse cx="11" cy="11" rx="8.6" ry="3.7" transform="rotate(28 11 11)" stroke="currentColor" stroke-width="1.25" stroke-opacity="0.7"/>' +
      '<circle cx="11" cy="11" r="2.3" fill="currentColor"/>' +
      '<circle cx="17.6" cy="7.2" r="1.45" fill="currentColor"/>' +
      '</svg>';
    nav.prepend(orb);
  }
  if (!document.getElementById("fwNavPillClose")) {
    const cls = document.createElement("button");
    cls.type = "button";
    cls.id = "fwNavPillClose";
    cls.title = "Collapse navigation";
    cls.setAttribute("aria-label", "Collapse navigation");
    cls.innerHTML = "&times;";
    nav.appendChild(cls);
  }

  const orbBtn = document.getElementById("fwNavOrbToggle");
  const closeBtn = document.getElementById("fwNavPillClose");
  const ORB_POS_KEY = "fw_nav_orb_pos_v1";
  const ORB_SIZE = 50;
  const ORB_MARGIN = 10;
  const DRAG_THRESHOLD = 7;

  let savedRatio = null;
  let suppressClickUntil = 0;

  // Pointer coordinates are viewport pixels, but zoom scales the nav's CSS offsets.
  function orbViewport() {
    const zoom = Number(getComputedStyle(nav).getPropertyValue("--fw-menu-scale"));
    const scale = Number.isFinite(zoom) && zoom > 0 ? zoom : 1;
    return {
      scale,
      vw: (window.innerWidth || 390) / scale,
      vh: (window.innerHeight || 844) / scale,
    };
  }

  const inspectorControls = document.querySelector("#orbInspectorPanel .fw-head-right");
  const FAB_CLEARANCE_PX = 6;
  function rectValid(r) {
    return !!(r && r.width > 0 && r.bottom > r.top);
  }
  function orbHitsRect(x, y, scale, r, pad = 0) {
    return x * scale < r.right + pad && (x + ORB_SIZE) * scale > r.left - pad &&
      y * scale < r.bottom + pad && (y + ORB_SIZE) * scale > r.top - pad;
  }
  function clampOrbPos(x, y, { vw, vh, scale } = orbViewport()) {
    const minY = ORB_MARGIN + 44;
    const maxX = Math.max(ORB_MARGIN, vw - ORB_SIZE - ORB_MARGIN);
    const maxY = Math.max(minY, vh - ORB_SIZE - ORB_MARGIN);
    x = Math.round(Math.min(maxX, Math.max(ORB_MARGIN, x)));
    y = Math.round(Math.min(maxY, Math.max(minY, y)));
    // Use the inspector header's reserved end padding only when the bubble would cover its buttons.
    const r = inspectorControls?.getBoundingClientRect();
    if (rectValid(r) && orbHitsRect(x, y, scale, r)) {
      const fitsEnd = Math.round(maxX) * scale >= r.right;
      x = fitsEnd ? Math.round(maxX) : Math.max(ORB_MARGIN, Math.floor(r.left / scale) - ORB_SIZE - 4);
    }
    // Keep the bubble clear of visible Queue instead (.fw-sq-alt) and composer controls.
    const targets = [
      document.querySelector(".fw-sq-alt"),
      document.querySelector("#orchCompose .fw-sq-row"),
      document.getElementById("orchCompose"),
    ];
    for (const el of targets) {
      if (!el || el.hidden) continue;
      const box = el.getBoundingClientRect?.();
      if (!rectValid(box) || !orbHitsRect(x, y, scale, box, FAB_CLEARANCE_PX)) continue;
      const aboveY = Math.floor((box.top - FAB_CLEARANCE_PX) / scale) - ORB_SIZE;
      if (aboveY >= minY) {
        y = Math.max(minY, Math.min(maxY, aboveY));
      } else {
        const leftX = Math.floor((box.left - FAB_CLEARANCE_PX) / scale) - ORB_SIZE;
        if (leftX >= ORB_MARGIN) x = leftX;
      }
    }
    return { x, y };
  }

  function applyOrbPos(x, y, viewport) {
    const clamped = clampOrbPos(x, y, viewport);
    nav.style.setProperty("--fw-orb-x", clamped.x + "px");
    nav.style.setProperty("--fw-orb-y", clamped.y + "px");
    nav.classList.add("has-custom-pos");
    return clamped;
  }

  function loadSavedOrbPos() {
    try {
      const parsed = JSON.parse(localStorage.getItem(ORB_POS_KEY));
      if (parsed && Number.isFinite(parsed.rx) && Number.isFinite(parsed.ry)) {
        savedRatio = {
          rx: Math.min(1, Math.max(0, parsed.rx)),
          ry: Math.min(1, Math.max(0, parsed.ry)),
        };
      }
    } catch (_) { /* Storage unavailable or invalid. */ }
  }
  function saveOrbPos(x, y) {
    const { vw, vh } = orbViewport();
    savedRatio = { rx: x / Math.max(1, vw - ORB_SIZE), ry: y / Math.max(1, vh - ORB_SIZE) };
    try { localStorage.setItem(ORB_POS_KEY, JSON.stringify(savedRatio)); } catch (_) { /* Storage unavailable. */ }
  }

  const mode = nav.querySelector(".bottom-mode");
  const PINCH_MS = 180;
  const GLIDE_MS = 280;
  const PINCH_EASE = "cubic-bezier(.4,0,.2,1)";
  const GLIDE_EASE = "cubic-bezier(.22,.61,.36,1)";
  const PINCH_INSET = 0.32;
  const PILL_RADIUS_PX = 26;
  const FULL_RADIUS_PX = 999;
  const PINCH_END = PINCH_MS / (PINCH_MS + GLIDE_MS);

  function pillFrames(pill, bubble) {
    // Percentages stay in the nav's coordinate space even with menu zoom.
    const dx = (bubble.left + bubble.width / 2 - pill.left) / pill.width - 0.5;
    const dy = (bubble.top + bubble.height / 2 - pill.top) / pill.height - 0.5;
    const squareInset = Math.max(0, (1 - pill.height / pill.width) / 2);
    const pinch = Math.min(PINCH_INSET, squareInset);
    return [
      { translate: "0% 0%", scale: "1", clipPath: `inset(0 0% round ${PILL_RADIUS_PX}px)`, easing: PINCH_EASE },
      { translate: "0% 0%", scale: "1", clipPath: `inset(0 ${pinch * 100}% round ${FULL_RADIUS_PX}px)`,
        offset: PINCH_END, easing: GLIDE_EASE },
      { translate: `${dx * 100}% ${dy * 100}%`, scale: String(bubble.height / pill.height),
        clipPath: `inset(0 ${squareInset * 100}% round ${FULL_RADIUS_PX}px)` },
    ];
  }

  const MOTION_WATCHDOG_MS = PINCH_MS + GLIDE_MS + 150;
  let pillMotion = null;
  let pillWatchdog;
  function armPillWatchdog() {
    clearTimeout(pillWatchdog);
    pillWatchdog = setTimeout(finishPillMotion, MOTION_WATCHDOG_MS);
  }

  function finishPillMotion() {
    clearTimeout(pillWatchdog);
    if (!pillMotion && !nav.classList.contains("is-pill-morphing")) return;
    const animations = pillMotion || [];
    pillMotion = null;
    for (const animation of animations) animation.cancel();
    nav.classList.remove("is-pill-morphing");
    nav.classList.toggle("is-pill-open", orbBtn.getAttribute("aria-expanded") === "true");
    nav.inert = false;
    window.__fwSyncCompactChatsBubble?.();
  }

  function setPillOpen(open) {
    if (orbBtn.getAttribute("aria-expanded") === String(open)) return;
    if (open) mode.setAttribute("aria-label", "Mode, currently " + document.getElementById("headerModeLabel").textContent);
    document.body.classList.toggle("fw-nav-pill-open", open);
    orbBtn.setAttribute("aria-expanded", String(open));
    const animate = window.innerWidth <= 1023 && nav.animate &&
      window.CSS?.supports("translate", "1%") && !window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    if (animate && pillMotion) {
      nav.inert = !open;
      armPillWatchdog();
      for (const animation of pillMotion) animation.reverse();
      return;
    }
    finishPillMotion();
    const before = animate && nav.getBoundingClientRect();
    nav.classList.toggle("is-pill-open", open);
    if (!animate) return;
    const after = nav.getBoundingClientRect();
    const [pill, bubble] = open ? [after, before] : [before, after];
    if (!(pill.width > pill.height && pill.height > 0 && bubble.height > 0 && bubble.width > 0)) return;

    // Keep the grid painted while it closes, but retire its controls immediately.
    nav.classList.add("is-pill-open", "is-pill-morphing");
    nav.inert = !open;
    const timing = { duration: PINCH_MS + GLIDE_MS, direction: open ? "reverse" : "normal", fill: "both" };
    const motion = nav.animate(pillFrames(pill, bubble), timing);
    pillMotion = [motion];
    armPillWatchdog();
    for (const child of nav.children) {
      const frames = child === orbBtn
        ? [{ opacity: 0, visibility: "hidden", scale: "1" },
           { opacity: 0, visibility: "visible", offset: PINCH_END },
           { opacity: 1, visibility: "visible", scale: String(pill.height / bubble.height) }]
        : [{ opacity: 1 }, { opacity: 0, offset: PINCH_END }, { opacity: 0 }];
      pillMotion.push(child.animate(frames, timing));
    }
    motion.onfinish = motion.oncancel = () => {
      if (pillMotion?.[0] === motion) finishPillMotion();
    };
  }

  // Smooth pointer-driven dragging on mobile so the user can move the Orbit bubble anywhere
  let dragState = null;
  function onOrbPointerDown(ev) {
    if (window.innerWidth > 1023 || nav.classList.contains("is-pill-open")) return;
    if (ev.button !== undefined && ev.button !== 0) return;
    window.__fwOrbDragging = true;
    const rect = nav.getBoundingClientRect();
    dragState = {
      pointerId: ev.pointerId,
      startX: ev.clientX,
      startY: ev.clientY,
      origX: rect.left,
      origY: rect.top,
      lastX: rect.left,
      lastY: rect.top,
      moved: false,
    };
  }
  function onOrbPointerMove(ev) {
    if (!dragState || (ev.pointerId !== undefined && ev.pointerId !== dragState.pointerId)) return;
    const dx = ev.clientX - dragState.startX;
    const dy = ev.clientY - dragState.startY;
    if (!dragState.moved) {
      if (Math.hypot(dx, dy) < DRAG_THRESHOLD) return;
      dragState.moved = true;
      nav.classList.add("is-dragging");
      try { nav.setPointerCapture(ev.pointerId); } catch (_) {}
    }
    ev.preventDefault();
    const viewport = orbViewport();
    const pos = applyOrbPos((dragState.origX + dx) / viewport.scale, (dragState.origY + dy) / viewport.scale, viewport);
    dragState.lastX = pos.x;
    dragState.lastY = pos.y;
  }
  function onOrbPointerEnd(ev) {
    if (!dragState || (ev.pointerId !== undefined && ev.pointerId !== dragState.pointerId)) return;
    const wasMoved = dragState.moved;
    const finalX = dragState.lastX;
    const finalY = dragState.lastY;
    dragState = null;
    window.__fwOrbDragging = false;
    nav.classList.remove("is-dragging");
    try { nav.releasePointerCapture(ev.pointerId); } catch (_) {}
    if (wasMoved) {
      suppressClickUntil = Date.now() + 260;
      saveOrbPos(finalX, finalY);
    }
  }

  nav.addEventListener("pointerdown", onOrbPointerDown);
  nav.addEventListener("touchstart", (ev) => {
    if (window.innerWidth <= 1023 && !nav.classList.contains("is-pill-open")) {
      window.__fwOrbDragging = true;
      ev.stopPropagation();
    }
  }, { passive: true });
  nav.addEventListener("touchmove", (ev) => {
    if (window.innerWidth <= 1023 && !nav.classList.contains("is-pill-open")) {
      ev.stopPropagation();
    }
  }, { passive: true });
  nav.addEventListener("touchend", () => {
    window.__fwOrbDragging = false;
  }, { passive: true });
  nav.addEventListener("touchcancel", () => {
    window.__fwOrbDragging = false;
  }, { passive: true });
  window.addEventListener("pointermove", onOrbPointerMove, { passive: false });
  window.addEventListener("pointerup", onOrbPointerEnd);
  window.addEventListener("pointercancel", onOrbPointerEnd);

  orbBtn?.addEventListener("click", (ev) => {
    ev.stopPropagation();
    if (Date.now() < suppressClickUntil) return;
    setPillOpen(true);
  });
  // Actions bypass tab clicks so Android PageBubbles sees only page selections.
  const settings = nav.querySelector(".bottom-settings");
  const trigger = document.getElementById("openSettingsBtn");
  const gear = trigger.querySelector("svg");
  if (gear) settings.prepend(gear.cloneNode(true));
  mode.addEventListener("click", () => {
    setPillOpen(false);
    window.fwOpenModePicker();
  });
  settings.addEventListener("click", () => {
    setPillOpen(false);
    trigger.click();
  });
  nav.querySelector(".bottom-new-chat").addEventListener("click", () => {
    setPillOpen(false);
    window.fwStartNewChat();
  });
  closeBtn?.addEventListener("click", (ev) => {
    ev.stopPropagation();
    setPillOpen(false);
  });
  nav.addEventListener("click", (ev) => {
    const tabBtn = ev.target && ev.target.closest ? ev.target.closest(".bottom-tab") : null;
    if (tabBtn) setPillOpen(false);
  });
  document.addEventListener("click", (ev) => {
    if (!nav.classList.contains("is-pill-open")) return;
    if (ev.target && nav.contains(ev.target)) return;
    setPillOpen(false);
  });
  document.addEventListener("keydown", (ev) => {
    if (ev.key === "Escape" && nav.classList.contains("is-pill-open") && !ev.defaultPrevented && !window.__fwLayerOccluded?.(nav)) {
      ev.preventDefault();
      setPillOpen(false);
    }
  });

  // Track live composer height so the default Orbit bubble always sits well above composer + floating pills
  const compose = document.getElementById("orchCompose");
  const composeMinBtn = document.getElementById("orchComposeMinBtn");
  const composePill = document.getElementById("orchComposePill");
  const COMPOSE_COLLAPSED_KEY = "fw_orch_compose_collapsed";
  function setComposeCollapsed(collapsed, moveFocus) {
    if (!compose || !composePill) return;
    compose.classList.toggle("is-collapsed", collapsed);
    composePill.hidden = !collapsed;
    composePill.setAttribute("aria-expanded", String(!collapsed));
    if (composeMinBtn) composeMinBtn.setAttribute("aria-expanded", String(!collapsed));
    try { localStorage.setItem(COMPOSE_COLLAPSED_KEY, collapsed ? "1" : "0"); } catch {}
    syncComposerHeight();
    if (moveFocus) {
      if (collapsed) composePill.focus?.();
      else document.getElementById("orchDraft")?.focus?.();
    }
  }
  function syncComposerHeight() {
    const h = Math.ceil(compose?.getBoundingClientRect().height || 0);
    if (h > 20) document.documentElement.style.setProperty("--fw-composer-h", h + "px");
    syncSavedOrbPos();
  }
  composeMinBtn?.addEventListener("click", () => setComposeCollapsed(true, true));
  composePill?.addEventListener("click", () => setComposeCollapsed(false, true));
  try {
    if (localStorage.getItem(COMPOSE_COLLAPSED_KEY) === "1") setComposeCollapsed(true, false);
  } catch {}
  function syncSavedOrbPos() {
    if (savedRatio && !dragState && window.innerWidth <= 1023) {
      const viewport = orbViewport();
      applyOrbPos(savedRatio.rx * (viewport.vw - ORB_SIZE), savedRatio.ry * (viewport.vh - ORB_SIZE), viewport);
    }
  }
  loadSavedOrbPos();
  syncComposerHeight();
  if (compose && typeof ResizeObserver === "function") {
    const ro = new ResizeObserver(syncComposerHeight);
    ro.observe(compose);
    if (inspectorControls) ro.observe(inspectorControls);
  }
  if (compose && typeof MutationObserver === "function") {
    new MutationObserver(syncComposerHeight).observe(compose, {
      attributes: true,
      attributeFilter: ["hidden", "class", "style"],
      childList: true,
      subtree: true,
    });
  }
  document.addEventListener("scroll", (ev) => {
    if (savedRatio && ev.target.contains(inspectorControls)) syncSavedOrbPos();
  }, { capture: true, passive: true });

  function clearStaleComposerFocus() {
    if (document.activeElement?.id !== "orchDraft") document.body.classList.remove("fw-composer-focused");
  }
  function recoverNav() {
    clearStaleComposerFocus();
    finishPillMotion();
    if (window.innerWidth <= 1023) nav.classList.remove("is-scroll-hidden");
  }
  for (const event of ["resize", "orientationchange", "pageshow", "fw-ui-scale-change"]) {
    window.addEventListener(event, () => {
      recoverNav();
      syncComposerHeight();
    });
  }
  window.addEventListener("fw-tab-change", () => { recoverNav(); syncSavedOrbPos(); });
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) recoverNav();
    else clearStaleComposerFocus();
  });
  document.addEventListener("pointerdown", (ev) => {
    if (ev.target?.closest?.("#orchDraft, #orchCompose")) return;
    clearStaleComposerFocus();
    // The default pointer action can move focus after this capture listener.
    if (document.activeElement?.id === "orchDraft") setTimeout(clearStaleComposerFocus, 0);
  }, true);

  // Swipe and button dismissal both remove is-open from the Chats sidebar.
  const sidebar = document.getElementById("fwChatsSidebar");
  if (sidebar && typeof MutationObserver === "function") {
    new MutationObserver(() => {
      if (window.innerWidth <= 1023 && !sidebar.classList.contains("is-open")) recoverNav();
    }).observe(sidebar, { attributes: true, attributeFilter: ["class"] });
  }

  // Hide orb cleanly while typing in composer; collapse expanded pill on focus
  document.addEventListener("focusin", (ev) => {
    if (window.innerWidth <= 1023 && ev.target && ev.target.id === "orchDraft") {
      setPillOpen(false);
      finishPillMotion();
      document.body.classList.add("fw-composer-focused");
    }
  });
  document.addEventListener("focusout", (ev) => {
    if (ev.target && ev.target.id === "orchDraft") {
      setTimeout(clearStaleComposerFocus, 120);
    }
  });
})();
