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

  const backdrop = document.createElement("dialog");
  backdrop.setAttribute("aria-label", "Command palette");
  backdrop.className = "fw-cmd-backdrop";
  backdrop.id = "fwCmdPalette";
  backdrop.hidden = true;
  backdrop.innerHTML =
    '<div class="fw-cmd-modal">' +
    '<input type="search" class="fw-cmd-input" id="fwCmdInput" role="combobox" aria-label="Find commands and threads" aria-controls="fwCmdList" aria-expanded="false" ' +
    'placeholder="Jump to tab, action, or thread… (Esc to close)" autocomplete="off">' +
    '<div class="fw-cmd-list" id="fwCmdList" role="listbox"></div>' +
    '</div>';
  document.body.appendChild(backdrop);

  const cmdInput = document.getElementById("fwCmdInput");
  const cmdList = document.getElementById("fwCmdList");
  let selIdx = 0;
  let currentItems = [];

  function buildActions() {
    const items = [
      { label: "Go to Chats", kbd: "g c", run: () => window.switchTab && window.switchTab("chats") },
      { label: "Go to Project", kbd: "g p", run: () => window.switchTab && window.switchTab("project") },
      { label: "Go to Orbis", kbd: "g o", run: () => window.switchTab && window.switchTab("constellation") },
      { label: "Go to Monitor (Usage, Devices, Queues)", kbd: "g m", run: () => window.switchTab && window.switchTab("monitor") },
      { label: "Go to Fleet", kbd: "g f", run: () => window.switchTab && window.switchTab("fleet") },
      { label: "Start New Chat", kbd: "New +", run: () => window.fwStartNewChat() },
      { label: "Toggle Threads Sidebar", kbd: "Ctrl+B / Cmd+B", run: toggleLeftSidebar },
      { label: "Open Workers / Subagents", kbd: "Workers", run: () => {
        if (typeof window.__fwOpenSidebarWorkersTab === "function") window.__fwOpenSidebarWorkersTab();
        else if (typeof window.__fwOpenSubagentInspector === "function") window.__fwOpenSubagentInspector(null);
      } },
      { label: "Switch Experience Mode", kbd: "Mode", run: () => { if (typeof window.fwOpenModePicker === "function") window.fwOpenModePicker(); } },
      { label: "Open Settings", kbd: "Settings", run: () => (document.getElementById("openSettingsBtn") || document.querySelector(".app-header [aria-label='Settings']"))?.click() },
      { label: "Toggle Dark / Light Theme", kbd: "Theme", run: () => {
          const cur = document.documentElement.getAttribute("data-theme") === "light" ? "dark" : "light";
          if (typeof window.applyTheme === "function") window.applyTheme(cur);
          else document.documentElement.setAttribute("data-theme", cur);
        }
      },
    ];
    document.querySelectorAll("#chatsThreadList [data-chat-tid]").forEach((el) => {
      const title = (el.querySelector(".fw-chats-thread-title")?.textContent || "").trim();
      if (title) {
        items.push({
          label: "Thread: " + title,
          kbd: "Chat",
          run: () => {
            window.switchTab && window.switchTab("chats");
            el.click();
          }
        });
      }
    });
    return items;
  }

  function renderCmdList() {
    const q = (cmdInput?.value || "").trim().toLowerCase();
    const all = buildActions();
    currentItems = q ? all.filter((it) => it.label.toLowerCase().includes(q)) : all.slice(0, 14);
    selIdx = Math.max(0, Math.min(selIdx, Math.max(0, currentItems.length - 1)));
    if (!cmdList) return;
    cmdInput.removeAttribute("aria-activedescendant");
    if (!currentItems.length) {
      cmdList.innerHTML = '<div class="live-empty-note" style="padding:12px;">No matching commands or threads.</div>';
      return;
    }
    cmdList.replaceChildren();
    currentItems.forEach((it, idx) => {
      const btn = document.createElement("button");
      btn.type = "button"; btn.className = "fw-cmd-item" + (idx === selIdx ? " is-selected" : "");
      btn.setAttribute("data-cmd-idx", String(idx));
      btn.id = "fwCmdOption-" + all.indexOf(it);
      btn.tabIndex = -1;
      btn.setAttribute("role", "option");
      btn.setAttribute("aria-selected", String(idx === selIdx));
      const lbl = document.createElement("span"); lbl.textContent = String(it.label || "");
      const kbd = document.createElement("span"); kbd.className = "fw-cmd-kbd"; kbd.textContent = String(it.kbd || "");
      btn.append(lbl, kbd); btn.addEventListener("click", () => { closeCmd(); it.run(); });
      cmdList.appendChild(btn);
      if (idx === selIdx) {
        cmdInput.setAttribute("aria-activedescendant", btn.id);
        btn.scrollIntoView({ block: "nearest" });
      }
    });
  }

  function openCmd() {
    backdrop.hidden = false;
    if (!backdrop.open) { if (typeof backdrop.showModal === "function") backdrop.showModal(); else backdrop.setAttribute("open", ""); }
    cmdInput.setAttribute("aria-expanded", "true");
    selIdx = 0;
    if (cmdInput) { cmdInput.value = ""; cmdInput.focus(); }
    renderCmdList();
  }
  backdrop.addEventListener("cancel", ev => { ev.preventDefault(); closeCmd(); });
  function closeCmd() {
    cmdInput.setAttribute("aria-expanded", "false");
    if (typeof backdrop.close === "function") backdrop.close(); else backdrop.removeAttribute("open");
    backdrop.hidden = true;
  }

  backdrop.addEventListener("click", (ev) => {
    if (ev.target === backdrop) closeCmd();
  });
  cmdInput?.addEventListener("input", () => { selIdx = 0; renderCmdList(); });
  cmdInput?.addEventListener("keydown", (ev) => {
    if (ev.key === "Tab") ev.preventDefault();
    else if (ev.key === "ArrowDown") { ev.preventDefault(); selIdx = (selIdx + 1) % Math.max(1, currentItems.length); renderCmdList(); }
    else if (ev.key === "ArrowUp") { ev.preventDefault(); selIdx = (selIdx - 1 + Math.max(1, currentItems.length)) % Math.max(1, currentItems.length); renderCmdList(); }
    else if (ev.key === "Enter" && currentItems[selIdx]) { ev.preventDefault(); const fn = currentItems[selIdx].run; closeCmd(); fn(); }
  });
  backdrop.addEventListener("keydown", ev => {
    if (ev.key !== "Escape" || ev.isComposing || ev.defaultPrevented) return;
    ev.preventDefault();
    ev.stopPropagation();
    closeCmd();
  });

  document.addEventListener("keydown", (ev) => {
    const mod = ev.ctrlKey || ev.metaKey;
    if (mod && String(ev.key).toLowerCase() === "k") {
      ev.preventDefault();
      if (backdrop.hidden) openCmd(); else closeCmd();
    } else if (mod && String(ev.key).toLowerCase() === "b" && window.innerWidth >= 1024) {
      ev.preventDefault();
      toggleLeftSidebar();
    }
  });
})();
