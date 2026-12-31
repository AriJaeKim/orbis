/* Ctrl+K / Cmd+K command palette, also opened by "/" at the start of the chat
 * composer. Ranking comes from slash_score.js. */
(function initCommandPalette() {
  "use strict";

  const backdrop = document.createElement("dialog");
  backdrop.setAttribute("aria-label", "Command palette");
  backdrop.className = "fw-cmd-backdrop";
  backdrop.id = "fwCmdPalette";
  backdrop.hidden = true;
  backdrop.innerHTML =
    '<div class="fw-cmd-modal">' +
    '<input type="search" class="fw-cmd-input" id="fwCmdInput" role="combobox" aria-label="Find commands, settings and threads" ' +
    'aria-controls="fwCmdList" aria-expanded="false" aria-autocomplete="list" ' +
    'placeholder="Jump to a tab, setting, action, or thread… (Esc to close)" autocomplete="off">' +
    '<div class="fw-cmd-list" id="fwCmdList" role="listbox" aria-label="Commands and threads"></div>' +
    '</div>';
  document.body.appendChild(backdrop);

  const cmdInput = document.getElementById("fwCmdInput");
  const cmdList = document.getElementById("fwCmdList");
  let selIdx = 0;
  let currentItems = [];
  /** The composer textarea when the palette was opened by "/", else null. */
  let composer = null;

  const goTo = (tab) => () => window.switchTab && window.switchTab(tab);

  function openInbox() {
    if (window.__fwOpenRightDrawer) window.__fwOpenRightDrawer("inbox");
    else document.getElementById("openInboxBtn")?.click();
  }

  function densityStore() {
    try {
      return window.FWSettingsPersistence?.createLocalStore({
        storage: window.localStorage, key: "fw.settings.density",
      });
    } catch (_) { return null; }
  }

  async function restoreDensity() {
    try {
      const saved = await densityStore()?.load();
      if (saved === "compact" || saved === "comfortable") document.documentElement.dataset.fwDensity = saved;
    } catch (_) { /* Keep the theme default if storage is unavailable. */ }
  }
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", restoreDensity, { once: true });
  else restoreDensity();

  function toggleDensity() {
    const root = document.documentElement;
    const next = root.dataset.fwDensity === "compact" ? "comfortable" : "compact";
    root.dataset.fwDensity = next;
    const store = densityStore();
    if (store) void window.FWSettingsPersistence.persistVerified(store, next);
  }

  function buildActions() {
    const items = [
      { id: "now", label: "Go to Now", aliases: ["home"], run: goTo("home") },
      { id: "chat", label: "Go to Chat", aliases: ["chats", "overview"], kbd: "g c", run: goTo("chats") },
      { id: "work", label: "Go to Work", aliases: ["project", "quotas"], kbd: "g p", run: goTo("work") },
      { id: "system", label: "Go to System", aliases: ["fleet"], kbd: "g f", run: goTo("fleet") },
      { id: "monitor", label: "System → Usage, Devices, Queues", aliases: ["usage"], kbd: "g m", run: goTo("monitor") },
      { id: "orbit", label: "Open Orbit Map", aliases: ["orbis", "constellation"], kbd: "g o", run: goTo("constellation") },
      { id: "inbox", label: "Open Inbox", run: openInbox },
      { id: "max-token", label: "Toggle Maximize Token Mode", run: () => document.getElementById("ovMaxTokenToggle")?.click() },
      { id: "inspect", label: "Inspect JSON", run: () => window.fwOpenJsonInspector?.() },
      { id: "density", label: "Toggle Density", aliases: composer ? [] : ["compact", "comfortable"], run: toggleDensity },
      { id: "guide", label: "Open Guide", run: () => (document.getElementById("openGlossaryBtn")
        || document.getElementById("aboutOpenGuideBtn"))?.click() },
      { id: "new", label: "Start New Chat", kbd: "New +", run: () => window.fwStartNewChat() },
      { id: "sidebar", label: "Toggle Threads Sidebar", kbd: "Ctrl+B / Cmd+B", run: () => window.__fwToggleLeftSidebar && window.__fwToggleLeftSidebar() },
      { id: "workers", label: "Open Workers / Subagents", kbd: "Workers", run: () => {
        if (typeof window.__fwOpenSidebarWorkersTab === "function") window.__fwOpenSidebarWorkersTab();
        else if (typeof window.__fwOpenSubagentInspector === "function") window.__fwOpenSubagentInspector(null);
      } },
      { id: "mode", label: "Switch Experience Mode", kbd: "Mode", run: () => { if (typeof window.fwOpenModePicker === "function") window.fwOpenModePicker(); } },
      { id: "settings", label: "Open Settings", kbd: "Settings", aliases: ["preferences"], run: () =>
        window.fwOpenSettings ? window.fwOpenSettings() : (document.getElementById("openSettingsBtn")
        || document.querySelector(".app-header [aria-label='Settings']"))?.click() },
      { id: "theme", label: "Toggle Dark / Light Theme", kbd: "Theme", run: () => {
        const cur = document.documentElement.getAttribute("data-theme") === "light" ? "dark" : "light";
        if (typeof window.applyTheme === "function") window.applyTheme(cur);
        else document.documentElement.setAttribute("data-theme", cur);
      } },
    ];
    // The palette loads before the settings module. Resolve the index when opened.
    const sections = window.fwSettingsSections;
    if (!composer) for (const { group, title } of sections?.INDEX || []) {
      items.push({ label: "Settings → " + title, aliases: [title], description: group,
        kbd: group, run: () => sections.openEditor(title) });
    }
    document.querySelectorAll("#chatsThreadList [data-chat-tid]").forEach((el) => {
      const title = (el.querySelector(".fw-chats-thread-title")?.textContent || "").trim();
      if (!title) return;
      items.push({
        thread: true,
        label: "Thread: " + title,
        kbd: "Chat",
        run: () => {
          window.switchTab && window.switchTab("chats");
          el.click();
        },
      });
    });
    return items;
  }

  /** A "/" palette must not take a typed command: no thread rows and no scattered-letter (tier 6) matches. */
  function filterActions(all, query) {
    const scorer = window.fwSlashScore;
    if (scorer) {
      const ranked = scorer.rankSlash(all, query);
      return composer ? ranked.filter((it) => scorer.slashTier(query, it) < 6) : ranked;
    }
    const q = query.trim().replace(/^\//, "").toLowerCase();
    return all.filter(it => [it.id, it.label, ...(it.aliases || [])].some(name => name?.toLowerCase().includes(q)));
  }

  function renderCmdList() {
    const q = (cmdInput.value || "").trim().replace(/^\//, "");
    const all = buildActions();
    const offered = composer ? all.filter((it) => !it.thread) : all;
    currentItems = q ? filterActions(offered, q) : offered.slice(0, 16);
    selIdx = Math.max(0, Math.min(selIdx, Math.max(0, currentItems.length - 1)));
    cmdInput.removeAttribute("aria-activedescendant");
    if (!currentItems.length) {
      const note = document.createElement("div");
      note.className = "live-empty-note";
      note.style.padding = "12px";
      note.textContent = composer ? "No matching command. Enter sends it as typed." : "No matching commands or threads.";
      cmdList.replaceChildren(note);
      return;
    }
    cmdList.replaceChildren();
    currentItems.forEach((it, idx) => {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "fw-cmd-item" + (idx === selIdx ? " is-selected" : "");
      btn.setAttribute("data-cmd-idx", String(idx));
      btn.id = "fwCmdOption-" + all.indexOf(it);
      btn.tabIndex = -1;
      btn.setAttribute("role", "option");
      btn.setAttribute("aria-selected", String(idx === selIdx));
      const lbl = document.createElement("span");
      lbl.textContent = String(it.label || "");
      const kbd = document.createElement("span");
      kbd.className = "fw-cmd-kbd";
      kbd.textContent = String(it.kbd || "");
      btn.append(lbl, kbd);
      btn.addEventListener("click", () => run(it));
      cmdList.appendChild(btn);
      if (idx === selIdx) {
        cmdInput.setAttribute("aria-activedescendant", btn.id);
        btn.scrollIntoView({ block: "nearest" });
      }
    });
  }

  function openCmd(from) {
    composer = from || null;
    backdrop.hidden = false;
    if (!backdrop.open) {
      if (typeof backdrop.showModal === "function") backdrop.showModal();
      else backdrop.setAttribute("open", "");
    }
    cmdInput.setAttribute("aria-expanded", "true");
    selIdx = 0;
    cmdInput.value = composer ? "/" : "";
    cmdInput.focus();
    renderCmdList();
  }

  function closeCmd() {
    composer = null;
    cmdInput.setAttribute("aria-expanded", "false");
    if (typeof backdrop.close === "function") backdrop.close();
    else backdrop.removeAttribute("open");
    backdrop.hidden = true;
  }

  function run(item) {
    closeCmd();
    item.run();
  }

  /** Closes a "/" palette, putting the typed text back at the start of the composer. */
  function returnToComposer(suffix = "") {
    const target = composer;
    const typed = cmdInput.value + suffix;
    closeCmd();
    if (!target) return null;
    target.value = typed + target.value;
    target.dispatchEvent(new window.Event("input", { bubbles: true }));
    target.focus();
    target.setSelectionRange(typed.length, typed.length);
    return target;
  }

  const dismiss = () => (composer ? returnToComposer() : closeCmd());
  const ignoreKey = ev => ev.defaultPrevented || ev.isComposing || ev.keyCode === 229;

  backdrop.addEventListener("cancel", (ev) => { ev.preventDefault(); dismiss(); });
  backdrop.addEventListener("click", (ev) => { if (ev.target === backdrop) dismiss(); });
  cmdInput.addEventListener("input", () => {
    if (composer && !cmdInput.value.startsWith("/")) { returnToComposer(); return; }
    selIdx = 0;
    renderCmdList();
  });
  cmdInput.addEventListener("keydown", (ev) => {
    if (ignoreKey(ev)) return;
    const count = Math.max(1, currentItems.length);
    if (ev.key === "Tab") ev.preventDefault();
    else if (ev.key === "ArrowDown") { ev.preventDefault(); selIdx = (selIdx + 1) % count; renderCmdList(); }
    else if (ev.key === "ArrowUp") { ev.preventDefault(); selIdx = (selIdx - 1 + count) % count; renderCmdList(); }
    else if (ev.key === "Enter" && ev.shiftKey) {
      ev.preventDefault();
      if (composer) returnToComposer("\n");
    }
    else if (ev.key === "Enter" && currentItems[selIdx]) { ev.preventDefault(); run(currentItems[selIdx]); }
    else if (ev.key === "Enter" && composer) {
      ev.preventDefault();
      // The composer's own Enter handler sends it.
      returnToComposer().dispatchEvent(new window.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    }
  });
  backdrop.addEventListener("keydown", (ev) => {
    if (ev.key !== "Escape" || ignoreKey(ev)) return;
    ev.preventDefault();
    ev.stopPropagation();
    dismiss();
  });

  // Header hosts can launch the same dialog without synthesizing a keystroke.
  document.querySelector('[aria-controls="fwCmdPalette"]')?.addEventListener("click", () => openCmd());
  const badge = document.getElementById("demoBrandBadge");
  const refresh = document.getElementById("liveRefreshBtn");
  if (badge && refresh && badge !== refresh && !badge.closest("#liveRefreshBtn")) {
    badge.title = "Refresh live telemetry";
    badge.addEventListener("click", () => refresh.click());
    if (badge.tagName !== "BUTTON") {
      badge.tabIndex = 0;
      badge.setAttribute("role", "button");
      badge.addEventListener("keydown", event => {
        if (event.key !== "Enter" && event.key !== " ") return;
        event.preventDefault();
        refresh.click();
      });
    }
  }

  document.addEventListener("keydown", (ev) => {
    if (ignoreKey(ev)) return;
    const mod = ev.ctrlKey || ev.metaKey;
    if (mod && String(ev.key).toLowerCase() === "k") {
      // Chats uses a dialog as its page shell. Keep the shortcut there, but never take focus from a modal.
      if (document.querySelector(
        "dialog[open]:not(#orchPageOverlay):not(#fwCmdPalette), #fwModelSheet.is-open, " +
        "[aria-modal='true'].is-open, .fw4-overlay, #fwAuthLoginOverlay"
      ) || ev.target?.closest?.("[aria-modal='true']")) return;
      ev.preventDefault();
      if (backdrop.hidden) openCmd(); else dismiss();
      return;
    }
    const field = ev.target;
    if (ev.key === "/" && !mod && !ev.altKey && field?.id === "composerTextarea" &&
      field.selectionStart === 0 && field.selectionEnd === 0) {
      ev.preventDefault();
      openCmd(field);
    }
  });
})();
