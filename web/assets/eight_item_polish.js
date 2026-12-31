(function initFwEightItemPolish() {
  "use strict";

  /* ── 1. Settings Full-Page Expand / Collapse Toggle ────────────────────── */
  const FULL_PAGE_KEY = "fw.settingsFullPage.v1";
  const expandBtn = document.getElementById("fwSettingsExpandBtn");
  const settingsBackdrop = document.getElementById("settingsBackdrop");
  const settingsSheet = document.getElementById("settingsSheet");

  function isFullPageEnabled() {
    try { return localStorage.getItem(FULL_PAGE_KEY) === "1"; } catch (_) { return false; }
  }
  function setFullPageEnabled(on, persist) {
    const active = Boolean(on);
    if (persist) {
      try { localStorage.setItem(FULL_PAGE_KEY, active ? "1" : "0"); } catch (_) {}
    }
    if (settingsBackdrop) settingsBackdrop.classList.toggle("is-full-page", active);
    if (settingsSheet) {
      settingsSheet.classList.toggle("is-full-page", active);
      if (active) {
        settingsSheet.style.transform = "";
        settingsSheet.style.transition = "";
      }
    }
    if (expandBtn) {
      expandBtn.setAttribute("aria-pressed", String(active));
      const lbl = active ? "Restore Settings sheet size" : "Expand Settings to full page";
      expandBtn.setAttribute("aria-label", lbl);
      expandBtn.title = lbl;
      expandBtn.innerHTML = active
        ? '<svg width="15" height="15" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' +
          '<path d="M6 2.5H2.5V6M10 13.5h3.5V10M2.5 2.5l4.2 4.2M13.5 13.5l-4.2-4.2"/></svg>'
        : '<svg width="15" height="15" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' +
          '<path d="M10 2.5h3.5V6M6 13.5H2.5V10M13.5 2.5 9.3 6.7M2.5 13.5l4.2-4.2"/></svg>';
    }
  }
  setFullPageEnabled(isFullPageEnabled(), false);
  if (expandBtn) {
    expandBtn.addEventListener("click", (e) => {
      e.preventDefault();
      e.stopPropagation();
      setFullPageEnabled(!isFullPageEnabled(), true);
    });
  }
  if (settingsBackdrop && typeof window.MutationObserver === "function") {
    new window.MutationObserver(() => {
      if (settingsBackdrop.classList.contains("is-open")) {
        setFullPageEnabled(isFullPageEnabled(), false);
      }
    }).observe(settingsBackdrop, { attributes: true, attributeFilter: ["class"] });
  }

  /* ── 2. Collapsible Settings sections moved to settings_sections.js ──── */

  /* ── 4. Compact / Narrow-Window Floating Chats Bubble (#fwOrbChatsBtn) ── */
  function initCompactChatsBubble() {
    const nav = document.querySelector(".bottom-nav");
    if (!nav) return;
    const DISMISS_KEY = "fw_orb_chats_dismissed_v1";
    const COMPACT_MAX_WIDTH_PX = 1023;
    const POST_TRANSITION_SYNC_MS = 280;
    const SWIPE_DISMISS_THRESHOLD_PX = 36;
    const DEFAULT_BTN_WIDTH_PX = 104;
    const DEFAULT_BTN_HEIGHT_PX = 42;
    const BUBBLE_GAP_PX = 8;
    const EDGE_X_MARGIN_PX = 10;
    const EDGE_Y_MARGIN_PX = 8;
    const DEFAULT_VIEWPORT_HEIGHT_PX = 844;
    const MIN_NAV_SIZE_PX = 10;

    const readDismissed = () => {
      try { return localStorage.getItem(DISMISS_KEY) === "1"; } catch (_) { return false; }
    };
    let dismissed = readDismissed();
    const setDismissed = (val) => {
      dismissed = Boolean(val);
      try { localStorage.setItem(DISMISS_KEY, dismissed ? "1" : "0"); } catch (_) {}
    };

    let chatsBtn = document.getElementById("fwOrbChatsBtn");
    if (!chatsBtn) {
      chatsBtn = document.createElement("div");
      chatsBtn.id = "fwOrbChatsBtn";
      chatsBtn.className = "fw-orb-chats-btn";
      chatsBtn.setAttribute("role", "group");
      chatsBtn.setAttribute("aria-label", "Quick Chats shortcut");
      chatsBtn.innerHTML =
        '<button type="button" class="fw-orb-chats-open" data-tab="chats" aria-label="Open Chats" title="Open Chats" ' +
        'style="display:inline-flex;align-items:center;gap:6px;background:none;border:none;color:inherit;font:inherit;padding:0;cursor:pointer;">' +
        '<svg width="16" height="16" viewBox="0 0 18 18" fill="none" aria-hidden="true">' +
        '<path d="M3 4.2A1.7 1.7 0 0 1 4.7 2.5h8.6A1.7 1.7 0 0 1 15 4.2v6.6a1.7 1.7 0 0 1-1.7 1.7H7.4l-3.1 2.6a.4.4 0 0 1-.66-.3v-2.3H4.7A1.7 1.7 0 0 1 3 10.8V4.2Z" ' +
          'stroke="currentColor" stroke-width="1.45" stroke-linejoin="round"/>' +
        '</svg>' +
        '<span>Chats</span>' +
        '</button>' +
        '<button type="button" class="fw-orb-chats-dismiss" aria-label="Dismiss Chats shortcut" title="Dismiss" ' +
        'style="display:inline-flex;align-items:center;justify-content:center;width:20px;height:20px;margin-left:4px;' +
          'border-radius:999px;border:none;background:rgba(255,255,255,0.10);color:inherit;font-size:13px;line-height:1;cursor:pointer;opacity:0.8;">&times;</button>';
      document.body.appendChild(chatsBtn);

      const openBtn = chatsBtn.querySelector(".fw-orb-chats-open");
      const dismissBtn = chatsBtn.querySelector(".fw-orb-chats-dismiss");
      if (openBtn) {
        openBtn.addEventListener("click", (e) => {
          e.preventDefault();
          e.stopPropagation();
          if (typeof window.switchTab === "function") {
            window.switchTab("chats");
          } else {
            const fallback = document.querySelector('.bottom-tab[data-tab="chats"], .desktop-nav .nav-tab[data-tab="chats"]');
            if (fallback) fallback.click();
          }
        });
      }
      if (dismissBtn) {
        dismissBtn.addEventListener("click", (e) => {
          e.preventDefault();
          e.stopPropagation();
          setDismissed(true);
          chatsBtn.classList.add("is-hidden");
        });
      }
      let touchStartX = 0;
      let touchStartY = 0;
      chatsBtn.addEventListener("touchstart", (ev) => {
        if (ev.touches.length !== 1) return;
        touchStartX = ev.touches[0].clientX;
        touchStartY = ev.touches[0].clientY;
      }, { passive: true });
      chatsBtn.addEventListener("touchend", (ev) => {
        if (!ev.changedTouches.length) return;
        const dx = ev.changedTouches[0].clientX - touchStartX;
        const dy = ev.changedTouches[0].clientY - touchStartY;
        if (dy > SWIPE_DISMISS_THRESHOLD_PX || dx < -SWIPE_DISMISS_THRESHOLD_PX) {
          setDismissed(true);
          chatsBtn.classList.add("is-hidden");
        }
      }, { passive: true });
    }

    let syncTimer = null;
    let rafPending = false;
    let inspectorVisible = false;
    let cachedBtnW = 0;
    let cachedBtnH = 0;
    let lastLeft = "";
    let lastTop = "";
    const hasResizeObserver = typeof window.ResizeObserver === "function";

    function scheduleRafSync() {
      if (rafPending) return;
      if (typeof window.requestAnimationFrame === "function") {
        rafPending = true;
        window.requestAnimationFrame(() => {
          rafPending = false;
          syncCompactChatsBubble();
        });
      } else {
        syncCompactChatsBubble();
      }
    }

    const inspector = document.querySelector("#orbInspectorPanel .orb-panel-head");
    if (inspector && window.IntersectionObserver) {
      new IntersectionObserver(([entry]) => {
        inspectorVisible = Boolean(entry && entry.isIntersecting);
        scheduleRafSync();
      }).observe(inspector);
    }

    function syncCompactChatsBubble() {
      const vw = window.innerWidth || 0;
      const isCompact = vw > 0 && vw <= COMPACT_MAX_WIDTH_PX;
      if (!isCompact) {
        if (!chatsBtn.classList.contains("is-hidden")) {
          chatsBtn.classList.add("is-hidden");
        }
        return;
      }

      // READ phase: collect all class and layout reads before any DOM write.
      const pillOpen = nav.classList.contains("is-pill-open");
      const morphing = document.body.classList.contains("fw-flip-morphing");
      const tabOverview = document.getElementById("tab-overview");
      const onChats = Boolean(tabOverview && tabOverview.classList.contains("is-active"));
      const currentlyActive = chatsBtn.classList.contains("is-active");
      const currentlyHidden = chatsBtn.classList.contains("is-hidden");
      const hideByState = pillOpen || morphing || onChats || inspectorVisible || dismissed;

      let r = null;
      let vh = 0;
      let btnW = cachedBtnW;
      let btnH = cachedBtnH;
      if (!hideByState) {
        r = nav.getBoundingClientRect();
        vh = window.innerHeight || DEFAULT_VIEWPORT_HEIGHT_PX;
        if (!currentlyHidden && (!btnW || !btnH)) {
          btnW = chatsBtn.offsetWidth || 0;
          btnH = chatsBtn.offsetHeight || 0;
          if (btnW > 0) cachedBtnW = btnW;
          if (btnH > 0) cachedBtnH = btnH;
        }
      }

      // WRITE phase: apply only changed classes and inline coordinates.
      if (currentlyActive !== onChats) {
        chatsBtn.classList.toggle("is-active", onChats);
      }
      const navInvalid = !r || r.width < MIN_NAV_SIZE_PX || r.height < MIN_NAV_SIZE_PX
        || r.width > vw * 0.5;
      if (hideByState || navInvalid) {
        if (!currentlyHidden) {
          chatsBtn.classList.add("is-hidden");
        }
        return;
      }

      const w = btnW || DEFAULT_BTN_WIDTH_PX;
      const h = btnH || DEFAULT_BTN_HEIGHT_PX;
      let left = r.left - w - BUBBLE_GAP_PX;
      if (left < EDGE_X_MARGIN_PX) left = r.right + BUBBLE_GAP_PX;
      left = Math.max(EDGE_X_MARGIN_PX, Math.min(vw - w - EDGE_X_MARGIN_PX, left));
      const top = Math.max(
        EDGE_Y_MARGIN_PX,
        Math.min(vh - h - EDGE_Y_MARGIN_PX, r.top + (r.height - h) / 2),
      );
      const nextLeft = Math.round(left) + "px";
      const nextTop = Math.round(top) + "px";
      if (currentlyHidden) {
        chatsBtn.classList.remove("is-hidden");
        if (!hasResizeObserver && (!cachedBtnW || !cachedBtnH)) {
          scheduleRafSync();
        }
      }
      if (nextLeft !== lastLeft) {
        chatsBtn.style.left = nextLeft;
        lastLeft = nextLeft;
      }
      if (nextTop !== lastTop) {
        chatsBtn.style.top = nextTop;
        lastTop = nextTop;
      }
    }

    function onPointerMove() {
      const vw = window.innerWidth || 0;
      if (vw <= 0 || vw > COMPACT_MAX_WIDTH_PX || dismissed) return;
      scheduleRafSync();
    }

    function onResize() {
      cachedBtnW = 0;
      cachedBtnH = 0;
      scheduleRafSync();
    }

    function scheduleSyncAfterTransition() {
      const vw = window.innerWidth || 0;
      if ((vw <= 0 || vw > COMPACT_MAX_WIDTH_PX || dismissed)
          && chatsBtn.classList.contains("is-hidden")) {
        return;
      }
      scheduleRafSync();
      if (syncTimer) clearTimeout(syncTimer);
      syncTimer = setTimeout(syncCompactChatsBubble, POST_TRANSITION_SYNC_MS);
    }

    window.__fwSyncCompactChatsBubble = syncCompactChatsBubble;
    syncCompactChatsBubble();
    window.addEventListener("storage", (ev) => {
      if (!ev || ev.key === null) {
        dismissed = readDismissed();
        scheduleRafSync();
      } else if (ev.key === DISMISS_KEY) {
        dismissed = ev.newValue === "1";
        scheduleRafSync();
      }
    });
    window.addEventListener("resize", onResize, { passive: true });
    window.addEventListener("pointermove", onPointerMove, { passive: true });
    window.addEventListener("pointerup", scheduleSyncAfterTransition, { passive: true });
    nav.addEventListener("transitionend", scheduleRafSync, { passive: true });
    window.addEventListener("fw-tab-change", scheduleSyncAfterTransition);
    if (typeof window.MutationObserver === "function") {
      new window.MutationObserver(scheduleSyncAfterTransition)
        .observe(nav, { attributes: true, attributeFilter: ["class", "style"] });
    }
    if (hasResizeObserver) {
      new window.ResizeObserver(scheduleRafSync).observe(nav);
      new window.ResizeObserver((entries) => {
        const entry = entries && entries[0];
        if (!entry) return;
        const box = entry.borderBoxSize && entry.borderBoxSize[0];
        const rect = entry.contentRect;
        const w = Math.round((box && box.inlineSize) || (rect && rect.width) || 0);
        const h = Math.round((box && box.blockSize) || (rect && rect.height) || 0);
        if (w > 0 && h > 0 && (w !== cachedBtnW || h !== cachedBtnH)) {
          cachedBtnW = w;
          cachedBtnH = h;
          scheduleRafSync();
        }
      }).observe(chatsBtn);
    }
  }
  initCompactChatsBubble();
})();
