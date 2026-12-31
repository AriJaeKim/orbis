(function initMobileChromeAndSwipeThreads() {
  const sidebar = document.getElementById("fwChatsSidebar");
  const backdrop = document.getElementById("fwChatsBackdrop");
  const tabOverview = document.getElementById("tab-overview");

  function setChatsTabClass() {
    const onChats = !!(tabOverview && tabOverview.classList.contains("is-active"));
    document.body.classList.toggle("fw-on-chats-tab", onChats);
  }
  let chatsTabClassRaf = 0;
  function scheduleChatsTabClass() {
    if (chatsTabClassRaf) return;
    chatsTabClassRaf = requestAnimationFrame(() => {
      chatsTabClassRaf = 0;
      setChatsTabClass();
    });
  }
  setChatsTabClass();
  if (tabOverview) {
    const options = { attributes: true, attributeFilter: ["class"] };
    if (window.FWOperatorPanel?.observe) window.FWOperatorPanel.observe(tabOverview, options, scheduleChatsTabClass);
    else if (typeof MutationObserver === "function") new MutationObserver(scheduleChatsTabClass).observe(tabOverview, options);
  }

  let _sidebarOrigParent = null;
  let _sidebarOrigNext = null;
  let _backdropOrigParent = null;
  let _backdropOrigNext = null;
  let _inboxOrigParent = null;
  let _inboxOrigNext = null;

  function activeDrawerHost() {
    const orchDlg = document.getElementById("orchPageOverlay");
    if (orchDlg && orchDlg.open) return orchDlg;
    return document.body;
  }

  function mountForOverlay(el, storeOrig) {
    if (!el) return;
    const host = activeDrawerHost();
    if (el.parentElement === host) return;
    if (storeOrig && !storeOrig.parent) {
      storeOrig.parent = el.parentElement;
      storeOrig.next = el.nextSibling;
    }
    host.appendChild(el);
  }

  function restoreFromOverlay(el, orig) {
    if (!el || !orig || !orig.parent) return;
    if (el.parentElement !== orig.parent) {
      if (orig.next && orig.next.parentElement === orig.parent) {
        orig.parent.insertBefore(el, orig.next);
      } else {
        orig.parent.appendChild(el);
      }
    }
  }

  const _sbOrig = { parent: null, next: null };
  const _bdOrig = { parent: null, next: null };
  const _ibOrig = { parent: null, next: null };

  let railLauncher;
  function openDrawer(open) {
    if (!sidebar) return;
    const wasOpen = sidebar.classList.contains("is-open");
    if (open && !wasOpen) railLauncher = document.activeElement;
    sidebar.classList.remove("is-dragging");
    sidebar.style.removeProperty("transform");
    sidebar.style.removeProperty("transition");
    if (backdrop) {
      backdrop.classList.remove("is-dragging", "is-closing");
      backdrop.style.removeProperty("opacity");
      backdrop.style.removeProperty("transition");
    }
    const overlayOpen = !!(document.getElementById("orchPageOverlay") && document.getElementById("orchPageOverlay").open);
    if (window.innerWidth >= 1024 && !overlayOpen) {
      restoreFromOverlay(backdrop, _bdOrig);
      restoreFromOverlay(sidebar, _sbOrig);
      if (backdrop) backdrop.hidden = true;
      sidebar.classList.remove("is-open");
      // The desktop sidebar only renders on the Chats tab; opening it from any other tab must go there first.
      if (open && tabOverview && !tabOverview.classList.contains("is-active") && typeof window.switchTab === "function") {
        window.switchTab("chats");
      }
      if (typeof window.__fwSetDesktopSidebarCollapsed === "function") {
        window.__fwSetDesktopSidebarCollapsed(!open);
      }
      return;
    }
    window.__fwRenderDrawerButton?.(open);
    if (open) {
      if (window.innerWidth <= 1023 || overlayOpen) {
        mountForOverlay(backdrop, _bdOrig);
        mountForOverlay(sidebar, _sbOrig);
      }
      sidebar.inert = false;
      sidebar.classList.add("is-open");
      if (backdrop) backdrop.hidden = false;
      if (!wasOpen) document.getElementById("chatsCloseSidebarBtn")?.focus?.({ preventScroll: true });
    } else {
      sidebar.classList.remove("is-open");
      sidebar.inert = true;
      if (wasOpen) {
        const fallback = document.getElementById("orchDockedThreadsBtn") || document.getElementById("orchDeskRailBtn");
        (railLauncher !== document.body && railLauncher?.isConnected ? railLauncher : fallback)?.focus?.();
      }
      if (backdrop) backdrop.hidden = true;
      if (window.innerWidth > 1023) {
        restoreFromOverlay(backdrop, _bdOrig);
        restoreFromOverlay(sidebar, _sbOrig);
      }
    }
  }
  if (window.matchMedia) {
    const deskMq = window.matchMedia("(min-width: 1024px)");
    const syncDesktopReparent = () => {
      const overlayOpen = !!(document.getElementById("orchPageOverlay") && document.getElementById("orchPageOverlay").open);
      if (deskMq.matches && !overlayOpen) {
        restoreFromOverlay(backdrop, _bdOrig);
        restoreFromOverlay(sidebar, _sbOrig);
        if (backdrop) backdrop.hidden = true;
        if (sidebar) sidebar.classList.remove("is-open");
      }
    };
    if (typeof deskMq.addEventListener === "function") deskMq.addEventListener("change", syncDesktopReparent);
    else if (typeof deskMq.addListener === "function") deskMq.addListener(syncDesktopReparent);
  }
  window.__fwOpenLeftDrawer = () => openDrawer(true);
  window.__fwCloseLeftDrawer = () => openDrawer(false);

  // 1. Drawer header actions and desktop footer. Keep New mounted for orb and palette clicks.
  if (sidebar && !document.getElementById("fwChatsSbFooter")) {
    const foot = document.createElement("div");
    foot.className = "fw-chats-sb-footer";
    foot.id = "fwChatsSbFooter";

    const mkBtn = (label, title, onClick) => {
      const b = document.createElement("button");
      b.type = "button";
      b.className = "mini-btn";
      b.textContent = label;
      b.title = title;
      b.addEventListener("click", () => {
        openDrawer(false);
        onClick();
      });
      return b;
    };

    const modeBtn = mkBtn("Mode", "Switch experience mode", () => {
      if (typeof window.fwOpenModePicker === "function") {
        window.fwOpenModePicker();
        return;
      }
      const m = document.getElementById("headerModeBtn");
      if (m) m.click();
    });
    const guideBtn = mkBtn("", "Quick Guide & Glossary", () => {
      try { localStorage.setItem("fw.guideOpenedOnce", "1"); } catch (_) {}
      const g = document.getElementById("openGlossaryBtn");
      if (g) g.click();
      if (typeof window.__fwSyncGuideDismissState === "function") window.__fwSyncGuideDismissState();
    });
    guideBtn.id = "fwSbGuideBtn";
    guideBtn.style.display = "inline-flex";
    guideBtn.style.alignItems = "center";
    guideBtn.style.gap = "6px";
    guideBtn.innerHTML = '<span>? Guide</span><span role="button" tabindex="0" class="fw-sb-guide-hide" aria-label="Hide Guide button" title="Hide ' +
      'Guide (always in Settings → About)" style="opacity:0.7;padding:0 2px;line-height:1;">&times;</span>';
    const syncSbGuide = () => {
      let dismissed = false;
      try { dismissed = localStorage.getItem("fw.guideBtnDismissed") === "1"; } catch (_) {}
      guideBtn.hidden = dismissed;
      guideBtn.style.display = dismissed ? "none" : "inline-flex";
    };
    guideBtn.querySelector(".fw-sb-guide-hide")?.addEventListener("click", (e) => {
      e.stopPropagation();
      try { localStorage.setItem("fw.guideBtnDismissed", "1"); } catch (_) {}
      syncSbGuide();
      if (typeof window.__fwSyncGuideDismissState === "function") window.__fwSyncGuideDismissState();
      if (typeof showToast === "function") showToast("Guide hidden — find it anytime in Settings → About");
    });
    const origSyncGuide = window.__fwSyncGuideDismissState;
    window.__fwSyncGuideDismissState = () => {
      if (typeof origSyncGuide === "function") origSyncGuide();
      syncSbGuide();
    };
    syncSbGuide();
    const inboxBtn = mkBtn("Inbox", "Important Inbox", () => {
      if (typeof window.__fwOpenRightDrawer === "function") window.__fwOpenRightDrawer("inbox");
      else { const ib = document.getElementById("openInboxBtn"); if (ib) ib.click(); }
    });
    inboxBtn.id = "fwSbInboxBtn";
    const settingsTrigger = document.getElementById("openSettingsBtn") || document.querySelector(".app-header [aria-label='Settings']");
    const showSettings = () => settingsTrigger?.click();
    const headerSettings = mkBtn("", "Settings", showSettings);
    headerSettings.id = "fwSbSettingsBtn";
    headerSettings.setAttribute("aria-label", "Settings");
    const gear = settingsTrigger?.querySelector("svg");
    headerSettings.append(gear ? gear.cloneNode(true) : "Settings");
    const newChatBtn = document.getElementById("chatsNewThreadBtn");
    if (newChatBtn && newChatBtn.parentElement) {
      newChatBtn.before(inboxBtn, headerSettings);
      newChatBtn.addEventListener("click", () => openDrawer(false));
    }
    const settingsBtn = mkBtn("", "Open Settings", showSettings);
    settingsBtn.innerHTML =
      '<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" ' +
        'stroke-linejoin="round" aria-hidden="true" style="margin-right:5px;vertical-align:-2px;"><circle cx="12" cy="12" r="3"/><path d="M19.4 ' +
          '15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 ' +
            '1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 ' +
              '1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 ' +
                '1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 ' +
                  '1.82V9c.26.604.852.997 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1Z"/></svg><span>Settings</span>';
    const topRow = document.createElement("div");
    topRow.style.cssText = "display:flex;align-items:center;gap:6px;width:100%;";
    topRow.append(modeBtn, guideBtn, newChatBtn || inboxBtn);
    const botRow = document.createElement("div");
    botRow.style.cssText = "display:flex;align-items:center;gap:6px;width:100%;";
    settingsBtn.style.flex = "1";
    botRow.append(settingsBtn);
    foot.style.flexDirection = "column";
    foot.append(topRow, botRow);
    sidebar.appendChild(foot);
  }

  // 2. Top-right Settings gear & New + buttons removed from Chat header (both live in Left Menu)

  // 3. Floating corner Guide + Right Drawer pills on non-Chat mobile tabs (Settings lives in Left Menu — zero duplicate gear icons)
  if (!document.getElementById("fwMobileCornerTools")) {
    const bar = document.createElement("div");
    bar.className = "fw-mobile-corner-tools";
    bar.id = "fwMobileCornerTools";
    bar.innerHTML =
      '<span class="fw-guide-wrap fw-mob-guide-wrap" id="fwMobGuideWrap">' +
      '<button type="button" class="fw-mobile-corner-btn" id="fwMobGuideBtn" title="Quick Guide" aria-label="Quick Guide">?</button>' +
      '<button type="button" class="fw-guide-dismiss-x" id="dismissMobGuideBtn" aria-label="Dismiss Guide button" title="Dismiss Guide (always in Settings → About)">&times;</button>' +
      '</span>' +
      '<button type="button" class="fw-mobile-corner-btn" id="fwMobRightDrawerBtn" title="Open right drawer (Inbox · Files · Git)" aria-label="Open right drawer">' +
      '<svg width="16" height="16" viewBox="0 0 18 18" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" ' +
        'stroke-linejoin="round" aria-hidden="true"><rect x="2.2" y="3" width="13.6" height="12" rx="2.4"/><path d="M11.4 3.2v11.6"/></svg>' +
      '</button>';
    document.body.appendChild(bar);
    document.getElementById("fwMobRightDrawerBtn")?.addEventListener("click", () => {
      if (typeof window.__fwToggleRightDrawer === "function") window.__fwToggleRightDrawer();
      else if (typeof window.__fwOpenRightDrawer === "function") window.__fwOpenRightDrawer();
    });
    document.getElementById("fwMobGuideBtn")?.addEventListener("click", () => {
      try { localStorage.setItem("fw.guideOpenedOnce", "1"); } catch (_) {}
      document.getElementById("openGlossaryBtn")?.click();
      if (typeof window.__fwSyncGuideDismissState === "function") window.__fwSyncGuideDismissState();
    });
    document.getElementById("dismissMobGuideBtn")?.addEventListener("click", (e) => {
      e.stopPropagation();
      try { localStorage.setItem("fw.guideBtnDismissed", "1"); } catch (_) {}
      if (typeof window.__fwSyncGuideDismissState === "function") window.__fwSyncGuideDismissState();
      if (typeof showToast === "function") showToast("Guide hidden — find it anytime in Settings → About");
    });
    if (typeof window.__fwSyncGuideDismissState === "function") window.__fwSyncGuideDismissState();
  }

  // 4. Unified Right Drawer (Inbox / Files / Git) tabs + live finger-tracking edge swipes:
  //    - Swipe left from right third (clear of OS back gesture) -> live-drag Right Drawer open
  //    - Swipe right on open Right Drawer -> live-drag Right Drawer closed
  //    - Swipe right from left side (in Chat) -> open Threads drawer; swipe left -> close Threads drawer
  const inboxBd = document.getElementById("inboxBackdrop");
  const rightDrawerEl = document.getElementById("fwRightDrawer") || (inboxBd && inboxBd.querySelector(".inbox-drawer"));
  const rightTabsWrap = document.getElementById("fwRightDrawerTabs");
  let activeRightTab = "inbox";

  function selectRightDrawerTab(tab) {
    const panes = Array.from(rightDrawerEl?.querySelectorAll(".fw-rdrawer-pane") || []);
    const next = panes.some(pane => pane.dataset.rdrawerPane === tab) ? tab : "inbox";
    activeRightTab = next;
    if (rightTabsWrap) {
      rightTabsWrap.querySelectorAll(".fw-rdrawer-tab").forEach((btn) => {
        const isAct = btn.getAttribute("data-rdrawer-tab") === next;
        btn.classList.toggle("is-active", isAct);
        btn.setAttribute("aria-selected", String(isAct));
      });
    }
    if (rightDrawerEl) {
      panes.forEach(pane => {
        const isAct = pane.dataset.rdrawerPane === next;
        if (!isAct && !pane.hidden) pane.dispatchEvent(new Event("close"));
        pane.classList.toggle("is-active", isAct);
        pane.hidden = !isAct;
      });
    }
    if (next === "inbox" && typeof window.__fwRefreshInbox === "function") window.__fwRefreshInbox(false);
    if (next === "files" && typeof window.__fwLoadRightFiles === "function") window.__fwLoadRightFiles();
    if (next === "git" && typeof window.__fwLoadRightGit === "function") window.__fwLoadRightGit();
  }

  if (rightTabsWrap) {
    rightTabsWrap.addEventListener("click", (ev) => {
      const btn = ev.target && ev.target.closest ? ev.target.closest(".fw-rdrawer-tab") : null;
      if (!btn) return;
      const tab = btn.getAttribute("data-rdrawer-tab");
      if (tab === "json" && window.fwOpenJsonInspector) window.fwOpenJsonInspector();
      else selectRightDrawerTab(tab || "inbox");
    });
  }

  if (!document.getElementById("fwRightDrawerEdgeHandle")) {
    const DRAWER_HANDLES_KEY = "fw.drawerHandlesHidden";
    const mkEdgeHandle = (id, side, label, title, pathD, onClick) => {
      const tab = document.createElement("button");
      tab.id = id;
      tab.className = "fw-drawer-edge-handle fw-drawer-edge-" + side;
      tab.type = "button";
      tab.setAttribute("aria-label", label);
      tab.title = title;
      const isRight = side === "right";
      // >= 36px touch/click target wrapping a crisp pill tab with chevron
      tab.style.cssText =
        "position:fixed;" + side + ":0;top:50%;transform:translateY(-50%);z-index:1200;" +
        "width:36px;height:80px;padding:0;margin:0;border:none;background:transparent;" +
        "display:inline-flex;align-items:center;" +
        "justify-content:" + (isRight ? "flex-end" : "flex-start") + ";" +
        "cursor:pointer;touch-action:manipulation;-webkit-tap-highlight-color:transparent;";
      const pill = document.createElement("span");
      pill.className = "fw-drawer-edge-pill";
      pill.style.cssText =
        "width:16px;height:60px;pointer-events:none;" +
        "border-radius:" + (isRight ? "999px 0 0 999px" : "0 999px 999px 0") + ";" +
        "border:1px solid var(--line-strong, rgba(255,255,255,0.18));border-" + side + ":none;" +
        "background:var(--u-card, var(--bg-raised, rgba(28,24,34,0.84)));color:var(--ink-2, #b8b3c2);" +
        "backdrop-filter:blur(8px);-webkit-backdrop-filter:blur(8px);" +
        "display:inline-flex;align-items:center;justify-content:center;" +
        "box-shadow:" + (isRight ? "-2px" : "2px") + " 0 10px rgba(0,0,0,0.22);opacity:0.92;";
      pill.innerHTML =
        '<svg width="11" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" ' +
          'stroke-linejoin="round" aria-hidden="true"><path d="' + pathD + '"/></svg>';
      tab.appendChild(pill);
      tab.addEventListener("touchstart", (e) => { e.stopPropagation(); }, { passive: true });
      tab.addEventListener("pointerdown", (e) => { e.stopPropagation(); });
      tab.addEventListener("click", (e) => {
        e.preventDefault();
        e.stopPropagation();
        onClick();
      });
      document.body.appendChild(tab);
      return tab;
    };

    const leftTab = mkEdgeHandle(
      "fwLeftDrawerEdgeHandle",
      "left",
      "Open Chats drawer",
      "Open left drawer (Chats)",
      "m9 18 6-6-6-6",
      () => openDrawer(true)
    );
    const rightTab = mkEdgeHandle(
      "fwRightDrawerEdgeHandle",
      "right",
      "Open Inbox, Files & Git drawer",
      "Open right drawer (Inbox · Files · Git)",
      "m15 18-6-6 6-6",
      () => setInboxOpen(true)
    );

    const syncDrawerHandles = () => {
      let hidden = false;
      try { hidden = localStorage.getItem(DRAWER_HANDLES_KEY) === "1"; } catch (_) {}
      leftTab.hidden = hidden;
      rightTab.hidden = hidden;
      leftTab.style.display = hidden ? "none" : "inline-flex";
      rightTab.style.display = hidden ? "none" : "inline-flex";
      const sw = document.getElementById("settingsDrawerHandlesSwitch");
      if (sw) sw.setAttribute("aria-checked", String(!hidden));
    };
    syncDrawerHandles();

    // showModal() makes everything outside #orchPageOverlay inert, including body-level edge handles.
    // Move the handles into the dialog while it is open; on close, put handles and a mounted drawer back.
    const orchDlgForHandles = document.getElementById("orchPageOverlay");
    if (orchDlgForHandles) {
      const syncHandleHost = () => {
        const host = activeDrawerHost();
        [leftTab, rightTab].forEach((h) => { if (h.parentElement !== host) host.appendChild(h); });
        window.__fwRenderDrawerButton?.(orchDlgForHandles.open
          ? sidebar?.classList.contains("is-open")
          : !document.body.classList.contains("fw-left-sb-collapsed"));
        if (orchDlgForHandles.open) return;
        if (inboxBd?.parentElement === orchDlgForHandles) {
          setInboxOpen(false);
          restoreFromOverlay(inboxBd, _ibOrig);
        }
        if (sidebar?.parentElement === orchDlgForHandles) {
          sidebar.classList.remove("is-open");
          if (backdrop) backdrop.hidden = true;
          restoreFromOverlay(backdrop, _bdOrig);
          restoreFromOverlay(sidebar, _sbOrig);
        }
      };
      const options = { attributes: true, attributeFilter: ["open"] };
      if (window.FWOperatorPanel?.observe) window.FWOperatorPanel.observe(orchDlgForHandles, options, syncHandleHost);
      else if (typeof MutationObserver === "function") new MutationObserver(syncHandleHost).observe(orchDlgForHandles, options);
      syncHandleHost();
    }

    const genPanel = document.querySelector(
      '[data-settings-page-panel="general"] .stack, [data-settings-page-panel="general"], [data-settings-panel="general"] .stack, [data-settings-panel="general"]');
    if (genPanel && !document.getElementById("settingsLayoutResetGroup")) {
      const grp = document.createElement("div");
      grp.id = "settingsLayoutResetGroup";
      grp.className = "setting-group";
      grp.style.cssText = "margin-top:10px;";
      grp.innerHTML =
        '<div class="setting-group-label">Reset Layout (Per Page)</div>' +
        '<div style="display:flex;flex-wrap:wrap;gap:6px;margin-top:6px;">' +
          '<button class="mini-btn" type="button" data-settings-reset="overview">Overview</button>' +
          '<button class="mini-btn" type="button" data-settings-reset="project">Project</button>' +
          '<button class="mini-btn" type="button" data-settings-reset="constellation">Orbis</button>' +
          '<button class="mini-btn" type="button" data-settings-reset="monitor">Monitor</button>' +
          '<button class="mini-btn" type="button" data-settings-reset="fleet">Fleet</button>' +
          '<button class="mini-btn is-accent" type="button" data-settings-reset="all">Reset All</button>' +
        '</div>';
      genPanel.appendChild(grp);
      grp.querySelectorAll("[data-settings-reset]").forEach((b) => {
        b.addEventListener("click", () => {
          const k = b.getAttribute("data-settings-reset");
          const fn = window.__fwResetSection;
          if (typeof fn === "function") {
            fn(k, true);
          }
          if (typeof window.showToast === "function") showToast(k === "all" ? "Reset all page layouts" : ("Reset " + b.textContent + " layout"));
        });
      });
    }
    if (genPanel && !document.getElementById("settingsDrawerHandlesSwitch")) {
      const row = document.createElement("div");
      row.className = "switch-row";
      row.style.cssText = "margin-top:8px;";
      let hiddenNow = false;
      try { hiddenNow = localStorage.getItem(DRAWER_HANDLES_KEY) === "1"; } catch (_) {}
      row.innerHTML =
        '<div style="min-width:0;flex:1;"><div class="switch-label">Show Drawer Edge Handles</div>' +
        '<div class="switch-sub">Display slim left &amp; right edge arrows for Chats and Inbox/Files/Git drawers</div></div>' +
        '<button class="hw-toggle" id="settingsDrawerHandlesSwitch" type="button" role="switch" aria-checked="' + (!hiddenNow) + '" aria-label="Show Drawer Edge Handles"></button>';
      genPanel.appendChild(row);
      document.getElementById("settingsDrawerHandlesSwitch")?.addEventListener("click", () => {
        let cur = false;
        try { cur = localStorage.getItem(DRAWER_HANDLES_KEY) === "1"; } catch (_) {}
        const nextHidden = !cur;
        try { localStorage.setItem(DRAWER_HANDLES_KEY, nextHidden ? "1" : "0"); } catch (_) {}
        syncDrawerHandles();
        if (typeof showToast === "function") showToast(nextHidden ? "Drawer edge handles hidden" : "Drawer edge handles shown");
      });
    }
  }

  function syncRightDrawerOpeners() {
    const bd = document.getElementById("inboxBackdrop");
    const isOpen = !!(bd && bd.classList.contains("is-open"));
    document.body.classList.toggle("fw-right-drawer-open", isOpen);
    const headerBtn = document.getElementById("orchRightDrawerBtn");
    if (headerBtn) {
      headerBtn.setAttribute("aria-expanded", String(isOpen));
      headerBtn.classList.toggle("is-active", isOpen);
    }
  }

