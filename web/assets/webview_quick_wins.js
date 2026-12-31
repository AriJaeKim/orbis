(function initWebviewQuickWins() {
  // 1. Mobile visualViewport soft-keyboard docking for docked Full Chat
  if (window.visualViewport) {
    const syncVv = () => {
      if (window.innerWidth > 1023) {
        document.body.classList.remove("fw-kb-open");
        document.documentElement.style.removeProperty("--fw-mobile-vh");
        return;
      }
      const vh = Math.round(window.visualViewport.height);
      const kbOpen = vh < window.innerHeight - 110;
      document.body.classList.toggle("fw-kb-open", kbOpen);
      if (kbOpen) {
        document.documentElement.style.setProperty("--fw-mobile-vh", vh + "px");
      } else {
        document.documentElement.style.removeProperty("--fw-mobile-vh");
      }
    };
    window.visualViewport.addEventListener("resize", syncVv, { passive: true });
    window.visualViewport.addEventListener("scroll", syncVv, { passive: true });
  }

  // 2. Desktop collapsible Threads sidebar (Ctrl+B / Cmd+B + header icon/pill button)
  const shell = document.getElementById("fwChatsShell");
  const SB_KEY = "fw_chats_sb_collapsed_v1";
  function renderDeskRailBtn(btn, collapsed) {
    if (!btn) return;
    btn.classList.toggle("is-collapsed", !!collapsed);
    btn.setAttribute("aria-pressed", String(!!collapsed));
    btn.setAttribute("aria-expanded", String(!collapsed));
    btn.setAttribute("aria-label", collapsed ? "Open Chats sidebar" : "Collapse Chats sidebar");
    btn.title = collapsed ? "Open Chats sidebar (Ctrl+B / Cmd+B)" : "Collapse Chats sidebar (Ctrl+B / Cmd+B)";
    if (collapsed) {
      btn.innerHTML =
        '<svg width="16" height="16" viewBox="0 0 18 18" fill="none" aria-hidden="true">' +
        '<rect x="2.2" y="3" width="13.6" height="12" rx="2.4" stroke="currentColor" stroke-width="1.5"/>' +
        '<path d="M6.8 3.2v11.6" stroke="currentColor" stroke-width="1.5"/>' +
        '</svg>' +
        '<span>Chats</span>' +
        '<svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' +
        '<path d="m9 18 6-6-6-6"/></svg>';
    } else {
      btn.innerHTML =
        '<svg width="16" height="16" viewBox="0 0 18 18" fill="none" aria-hidden="true">' +
        '<rect x="2.2" y="3" width="13.6" height="12" rx="2.4" stroke="currentColor" stroke-width="1.4"/>' +
        '<path d="M6.8 3.2v11.6" stroke="currentColor" stroke-width="1.4"/>' +
        '</svg>';
    }
  }
  function setDesktopSidebarCollapsed(collapsed) {
    if (!shell) return;
    const isCollapsed = !!collapsed;
    shell.classList.toggle("is-sidebar-collapsed", isCollapsed);
    document.body.classList.toggle("fw-left-sb-collapsed", isCollapsed);
    try { localStorage.setItem(SB_KEY, isCollapsed ? "1" : "0"); } catch (_) {}
    renderDeskRailBtn(document.getElementById("orchDeskRailBtn"), isCollapsed);
  }
  window.__fwSetDesktopSidebarCollapsed = setDesktopSidebarCollapsed;
  window.__fwRenderDrawerButton = (open) => renderDeskRailBtn(document.getElementById("orchDeskRailBtn"), !open);
  function toggleLeftSidebar() {
    const overlay = document.getElementById("orchPageOverlay")?.open;
    const open = overlay || window.innerWidth < 1024
      ? document.getElementById("fwChatsSidebar")?.classList.contains("is-open")
      : document.getElementById("tab-overview")?.classList.contains("is-active")
        && !shell?.classList.contains("is-sidebar-collapsed");
    if (open) window.__fwCloseLeftDrawer();
    else window.__fwOpenLeftDrawer();
  }
  if (shell) {
    const topLeft = document.querySelector("#orchPage .orch-top-left");
    if (topLeft && !document.getElementById("orchDeskRailBtn")) {
      const rBtn = document.createElement("button");
      rBtn.type = "button";
      rBtn.id = "orchDeskRailBtn";
      rBtn.className = "orch-desk-rail-btn";
      rBtn.addEventListener("click", toggleLeftSidebar);
      topLeft.insertBefore(rBtn, topLeft.firstChild);
    }
    let initCollapsed = false;
    try { initCollapsed = localStorage.getItem(SB_KEY) === "1"; } catch (_) {}
    setDesktopSidebarCollapsed(initCollapsed);
  }

  // 3. Gemini Ctrl+K / Cmd+K Quick Command Palette
  // Keep off-canvas controls out of sequential navigation, including after a swipe.
  const rail = document.getElementById("fwChatsSidebar");
  const inbox = document.getElementById("inboxBackdrop");
  function syncDrawers() {
    const docked = window.innerWidth >= 1024 && !document.getElementById("orchPageOverlay")?.open;
    if (rail) rail.inert = docked ? shell?.classList.contains("is-sidebar-collapsed") : !rail.classList.contains("is-open");
    if (inbox) inbox.inert = !inbox.classList.contains("is-open");
  }
  const observer = new MutationObserver(syncDrawers);
  for (const el of [rail, inbox, shell, document.getElementById("orchPageOverlay")]) {
    if (el) observer.observe(el, { attributes: true, attributeFilter: ["class", "open"] });
  }
  window.addEventListener("resize", syncDrawers);
  syncDrawers();

  // DOM order is not the top-layer order. A second modal can cover a drawer inside the first.
  function layerOccluded(layer) {
    return [...document.querySelectorAll("dialog:modal")].some(modal => !modal.contains(layer));
  }
  window.__fwLayerOccluded = layerOccluded;

  // Let focused controls handle Escape before drawers and the browser's native dialog cancel.
  window.addEventListener("keydown", ev => {
    if (ev.defaultPrevented || ev.isComposing || !["Tab", "Escape"].includes(ev.key)) return;
    const layer = [...document.querySelectorAll(".fw4-overlay, #settingsBackdrop.is-open, #onboardingBackdrop.is-open"),
      inbox, rail].find(el => el && (el.classList.contains("fw4-overlay") || el.classList.contains("is-open")) && !layerOccluded(el));
    if (!layer) return;
    if (ev.key === "Escape") {
      if (layer !== inbox && layer !== rail) return;
      ev.preventDefault();
      if (layer === inbox) window.__fwCloseRightDrawer();
      else window.__fwCloseLeftDrawer();
      return;
    }
    const eligible = Array.from(layer.querySelectorAll("a[href],button,input,select,textarea,summary,[tabindex]"))
      .filter(el => el.tabIndex >= 0 && !el.matches(":disabled") && !el.closest("[inert]") && el.checkVisibility?.() !== false && el.getClientRects().length);
    const i = eligible.indexOf(document.activeElement);
    if (eligible.length && (i < 0 || (ev.shiftKey ? i === 0 : i === eligible.length - 1))) {
      ev.preventDefault();
      eligible[ev.shiftKey ? eligible.length - 1 : 0].focus();
    }
  });

  // The command palette itself lives in command_palette.js.
  window.__fwToggleLeftSidebar = toggleLeftSidebar;
  document.addEventListener("keydown", (ev) => {
    if ((ev.ctrlKey || ev.metaKey) && String(ev.key).toLowerCase() === "b" && window.innerWidth >= 1024) {
      ev.preventDefault();
      toggleLeftSidebar();
    }
  });
})();
