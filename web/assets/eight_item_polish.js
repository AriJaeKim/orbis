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

  /* ── 2. All Sections in Settings Collapsible (26px Circular Chevron Pill) ─ */
  const COLLAPSED_KEY = "fw.settingsCollapsed.v1";
  const settingsBody = document.getElementById("settingsSheetBody");

  function loadCollapsedSet() {
    try {
      const raw = localStorage.getItem(COLLAPSED_KEY);
      const arr = raw ? JSON.parse(raw) : [];
      return new Set(Array.isArray(arr) ? arr.map(String) : []);
    } catch (_) {
      return new Set();
    }
  }
  function saveCollapsedSet(set) {
    try { localStorage.setItem(COLLAPSED_KEY, JSON.stringify(Array.from(set))); } catch (_) {}
  }

  let collapsedIds = loadCollapsedSet();
  const usedSgIds = new Set();

  function slugifyTitle(txt) {
    return String(txt || "section")
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-|-$/g, "")
      .slice(0, 48) || "section";
  }

  function resolveGroupId(groupEl, titleText) {
    if (groupEl.dataset.fwSgId) return groupEl.dataset.fwSgId;
    let id = groupEl.id ? String(groupEl.id) : ("sg-" + slugifyTitle(titleText));
    if (!groupEl.id && usedSgIds.has(id)) {
      let n = 2;
      while (usedSgIds.has(id + "-" + n)) n++;
      id = id + "-" + n;
    }
    usedSgIds.add(id);
    groupEl.dataset.fwSgId = id;
    return id;
  }

  function createChevronBtn(labelText, expanded) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "fw-sg-chevron-btn";
    btn.setAttribute("aria-expanded", String(expanded));
    btn.setAttribute("aria-label", (expanded ? "Collapse " : "Expand ") + labelText);
    btn.innerHTML =
      '<svg width="13" height="13" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' +
      '<path d="m4 6 4 4 4-4"/>' +
      '</svg>';
    return btn;
  }

  function applyGroupCollapsedState(groupEl, btn, labelText, collapsed) {
    groupEl.classList.toggle("is-collapsed", collapsed);
    btn.setAttribute("aria-expanded", String(!collapsed));
    btn.setAttribute("aria-label", (collapsed ? "Expand " : "Collapse ") + labelText);
  }

  function enhanceSettingGroup(groupEl) {
    if (!groupEl || groupEl.dataset.fwCollapsibleWired === "1") return;
    if (groupEl.closest("#settingsSheetBody") !== settingsBody) return;
    // Skip nested .setting-group inside another .setting-group if any
    if (groupEl.parentElement && groupEl.parentElement.closest(".setting-group")) return;

    groupEl.dataset.fwCollapsibleWired = "1";
    const firstEl = groupEl.firstElementChild;
    let headRow = null;
    let titleText = "Settings section";

    if (groupEl.id === "settingsEngineSafetyGroup") {
      const details = groupEl.querySelector("#fwxSafetyHooksDetails");
      const summary = details ? details.querySelector(":scope > summary") : null;
      const summaryLbl = summary ? summary.querySelector(".setting-group-label") : null;
      const hooksTag = summary ? summary.querySelector("#uthHooksSummaryTag") : null;
      if (details) details.open = true;
      titleText = (summaryLbl && summaryLbl.textContent.trim()) || "Safety & Hooks";
      headRow = document.createElement("div");
      headRow.className = "setting-row fw-sg-head";
      const lbl = document.createElement("div");
      lbl.className = "setting-group-label";
      lbl.style.margin = "0";
      lbl.textContent = titleText;
      const rightWrap = document.createElement("div");
      rightWrap.className = "fw-sg-head-right";
      if (hooksTag) rightWrap.appendChild(hooksTag);
      headRow.append(lbl, rightWrap);
      groupEl.insertBefore(headRow, groupEl.firstChild);
    } else if (firstEl && firstEl.classList.contains("setting-row")) {
      headRow = firstEl;
      headRow.classList.add("fw-sg-head");
      const lblEl = headRow.querySelector(".setting-group-label, .setting-name, .setting-title");
      titleText = (lblEl && lblEl.textContent.trim()) || "Settings section";
      const children = Array.from(headRow.children);
      let rightWrap = headRow.querySelector(".fw-sg-head-right");
      if (!rightWrap) {
        rightWrap = document.createElement("div");
        rightWrap.className = "fw-sg-head-right";
        for (let i = 1; i < children.length; i++) {
          rightWrap.appendChild(children[i]);
        }
        headRow.appendChild(rightWrap);
      }
    } else if (firstEl && (firstEl.classList.contains("setting-group-label") || firstEl.classList.contains("setting-title"))) {
      titleText = firstEl.textContent.trim() || "Settings section";
      firstEl.style.margin = "0";
      headRow = document.createElement("div");
      headRow.className = "setting-row fw-sg-head";
      const rightWrap = document.createElement("div");
      rightWrap.className = "fw-sg-head-right";
      groupEl.insertBefore(headRow, firstEl);
      headRow.append(firstEl, rightWrap);
    } else {
      const lblEl = groupEl.querySelector(".setting-group-label, .setting-title, .setting-name");
      titleText = (lblEl && lblEl.textContent.trim()) || "Settings section";
      headRow = document.createElement("div");
      headRow.className = "setting-row fw-sg-head";
      const lbl = document.createElement("div");
      lbl.className = "setting-group-label";
      lbl.style.margin = "0";
      lbl.textContent = titleText;
      const rightWrap = document.createElement("div");
      rightWrap.className = "fw-sg-head-right";
      headRow.append(lbl, rightWrap);
      groupEl.insertBefore(headRow, groupEl.firstChild);
    }

    const sgId = resolveGroupId(groupEl, titleText);
    const isCollapsed = collapsedIds.has(sgId);
    const chevBtn = createChevronBtn(titleText, !isCollapsed);
    const rightSlot = headRow.querySelector(".fw-sg-head-right") || headRow;
    rightSlot.appendChild(chevBtn);

    const bodyWrap = document.createElement("div");
    bodyWrap.className = "fw-sg-body";
    const bodyInner = document.createElement("div");
    bodyInner.className = "fw-sg-body-inner";
    const bodyId = sgId + "-body";
    bodyInner.id = bodyId;
    chevBtn.setAttribute("aria-controls", bodyId);

    const nodesToMove = [];
    let cur = headRow.nextSibling;
    while (cur) {
      nodesToMove.push(cur);
      cur = cur.nextSibling;
    }
    nodesToMove.forEach((node) => bodyInner.appendChild(node));
    bodyWrap.appendChild(bodyInner);
    groupEl.appendChild(bodyWrap);

    applyGroupCollapsedState(groupEl, chevBtn, titleText, isCollapsed);

    const toggle = () => {
      const nextCollapsed = !groupEl.classList.contains("is-collapsed");
      applyGroupCollapsedState(groupEl, chevBtn, titleText, nextCollapsed);
      if (nextCollapsed) collapsedIds.add(sgId);
      else collapsedIds.delete(sgId);
      saveCollapsedSet(collapsedIds);
    };

    chevBtn.addEventListener("click", (e) => {
      e.preventDefault();
      e.stopPropagation();
      toggle();
    });
    headRow.addEventListener("click", (e) => {
      if (e.target && e.target.closest && e.target.closest("button, a, input, select, textarea, label, [role='switch']")) return;
      toggle();
    });
  }

  function enhanceAllSettingsGroups() {
    if (!settingsBody) return;
    settingsBody.querySelectorAll(".setting-group").forEach(enhanceSettingGroup);
  }

  enhanceAllSettingsGroups();
  if (settingsBody && typeof window.MutationObserver === "function") {
    let sgRaf = 0;
    new window.MutationObserver(() => {
      if (sgRaf) return;
      sgRaf = window.requestAnimationFrame(() => {
        sgRaf = 0;
        enhanceAllSettingsGroups();
      });
    }).observe(settingsBody, { childList: true, subtree: true });
  }

  /* ── 4. Compact / Narrow-Window Floating Chats Bubble (#fwOrbChatsBtn) ── */
  function initCompactChatsBubble() {
    const nav = document.querySelector(".bottom-nav");
    if (!nav) return;
    const DISMISS_KEY = "fw_orb_chats_dismissed_v1";
    const POST_TRANSITION_SYNC_MS = 280;
    const SWIPE_DISMISS_THRESHOLD_PX = 36;
    const isDismissed = () => {
      try { return localStorage.getItem(DISMISS_KEY) === "1"; } catch (_) { return false; }
    };
    const setDismissed = (val) => {
      try { localStorage.setItem(DISMISS_KEY, val ? "1" : "0"); } catch (_) {}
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

    let syncTimer = null, inspectorVisible = false;
    const inspector = document.querySelector("#orbInspectorPanel .orb-panel-head");
    if (inspector && window.IntersectionObserver) new IntersectionObserver(([entry]) => {
      inspectorVisible = entry.isIntersecting; syncCompactChatsBubble();
    }).observe(inspector);
    function syncCompactChatsBubble() {
      const vw = window.innerWidth || 0;
      const isCompact = vw > 0 && vw <= 1023;
      const pillOpen = nav.classList.contains("is-pill-open");
      const morphing = document.body.classList.contains("fw-flip-morphing");
      const onChats = Boolean(document.getElementById("tab-overview")?.classList.contains("is-active"));
      chatsBtn.classList.toggle("is-active", onChats);

      if (!isCompact || pillOpen || morphing || onChats || inspectorVisible || isDismissed()) {
        chatsBtn.classList.add("is-hidden");
        return;
      }
      const r = nav.getBoundingClientRect();
      if (!r || r.width < 10 || r.height < 10 || r.width > vw * 0.5) {
        chatsBtn.classList.add("is-hidden");
        return;
      }
      chatsBtn.classList.remove("is-hidden");
      const btnW = chatsBtn.offsetWidth || 104;
      const btnH = chatsBtn.offsetHeight || 42;
      const gap = 8;
      let left = r.left - btnW - gap;
      if (left < 10) left = r.right + gap;
      left = Math.max(10, Math.min(vw - btnW - 10, left));
      const top = Math.max(8, Math.min((window.innerHeight || 844) - btnH - 8, r.top + (r.height - btnH) / 2));
      chatsBtn.style.left = Math.round(left) + "px";
      chatsBtn.style.top = Math.round(top) + "px";
    }
    function scheduleSyncAfterTransition() {
      window.requestAnimationFrame(syncCompactChatsBubble);
      if (syncTimer) clearTimeout(syncTimer);
      syncTimer = setTimeout(syncCompactChatsBubble, POST_TRANSITION_SYNC_MS);
    }

    window.__fwSyncCompactChatsBubble = syncCompactChatsBubble;
    syncCompactChatsBubble();
    window.addEventListener("resize", syncCompactChatsBubble, { passive: true });
    window.addEventListener("pointermove", syncCompactChatsBubble, { passive: true });
    window.addEventListener("pointerup", scheduleSyncAfterTransition, { passive: true });
    nav.addEventListener("transitionend", syncCompactChatsBubble, { passive: true });
    window.addEventListener("fw-tab-change", scheduleSyncAfterTransition);
    if (typeof window.MutationObserver === "function") {
      new window.MutationObserver(scheduleSyncAfterTransition)
        .observe(nav, { attributes: true, attributeFilter: ["class", "style"] });
    }
    if (typeof window.ResizeObserver === "function") {
      new window.ResizeObserver(syncCompactChatsBubble).observe(nav);
    }
  }
  initCompactChatsBubble();
})();
