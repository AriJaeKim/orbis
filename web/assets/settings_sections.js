/* Settings sections: one collapsible header per top-level Settings card.
   - Plain cards (.setting-group) get a header row with title, optional 1-line subtitle
     (data-settings-subtitle) and a chevron button (aria-expanded / aria-controls).
   - Fold cards (.is-fold-card / <details>) already collapse through their own <summary>;
     they only get the subtitle, never a second header.
   - Default state: cards marked data-settings-open start open, every other card starts
     collapsed. A user's choice per card is kept on this device (fold state is view state,
     not a daemon setting).
   - Collapsed bodies are inert so hidden controls never take focus, except while the
     Settings filter is active (.is-searching), which shows every matching card in full.
   Extracted from eight_item_polish.js section 2 so there is one collapse mechanism. */
(function (root, factory) {
  "use strict";
  const api = factory();
  if (typeof module === "object" && module.exports) module.exports = api;
  if (root && root.document && typeof root.document.getElementById === "function") {
    root.fwSettingsSections = api;
    api.mount(root.document);
  }
})(typeof window !== "undefined" ? window : globalThis, function () {
  "use strict";

  // One directory over the existing editors. Resolve on selection because
  // providers, pairing and other groups mount asynchronously.
  const CATEGORIES = Object.freeze({
    "General": [
      "App & Connection", "Customizability Prompt",
      "Experience Presets", "Guide & Help",
      "Main Console", "OSS reuse",
      "Pick a project folder & start", "Quick Jump & Live Commands",
      "Reply defaults",
    ],
    "Appearance": [
      "Backgrounds & Local Wallpaper", "Built-in SVG Avatars (Zero External URLs)",
      "Custom Color Pickers", "Drawer Swipes",
      "Font Size", "Interface Style",
      "Live Background & Wallpaper", "Menu Size",
      "Opt-In Companion Widget", "Orbis Display & Nodes",
      "Orbis Ring Order", "Overview Blocks",
      "Overview Compute & Provider Cards", "Reset Layout (Per Page)",
      "Saved Themes", "Theme Presets",
      "Theme Studio", "Vibe a Theme",
    ],
    "Providers & Routing": [
      "Custom Harnesses", "Model Drift",
      "Model catalog & runtime checks", "Per-Provider Granularity",
      "Provider & Compute Blocks", "Providers & Models",
      "Saved Model Preference", "Subscription Optimization",
      "Universal Providers (+ Add Any Provider)", "Quick Connect",
      "Auto Mode Policy & Routing Matrix", "Auto Task Delegation",
      "Engine Limits & Refill", "Model + Effort Routing",
      "Multi-Project Elastic Pools", "Pro Operator Envelope",
      "Pro Routing Rules",
    ],
    "System & Safety": [
      "Automation Blueprints", "Context Lifecycle & Clear/Restore",
      "Improvement & 24/7 Autopilot Loops", "Polymath Packs",
      "Prompt Budget", "Schedule Incidents",
      "Thread Mailbox", "Turn Events",
      "FW Review Process", "File Visibility & Access",
      "Hook Timers & Custom Scripts", "Login & Remote Access",
      "Safety & Hooks", "Write Scan Waivers",
      "Account Watch", "Connect a page to Orbis",
      "Connected browsers and phones", "Import & Export",
      "MCP Servers", "PR Watch & CI Logs",
      "T3 Code", "Check this computer",
      "Peer Nodes", "Phone Settings",
      "Diagnostics & Reset", "Install / Connect Your Own Core",
      "License & Build", "Live Subsystem JSON Inspector",
      "Local Engine Core (Bundled or Custom Daemon)", "RAG Engine Type",
      "Restart Daemon", "User Cores",
    ],
  });

  const ALIASES = {
    "Opt-In Companion Widget": "settingsCompanionGroup",
    "Install / Connect Your Own Core": "settingsCoreGroup",
    "Provider & Compute Blocks": "settingsOverviewProvidersGroup",
    "Model catalog & runtime checks": "modelCatalogPanel",
    "Connect a page to Orbis": "fwPairingPrompt",
    "Pro Routing Rules": "fwxRoutingAdd",
  };

  function findEditor(doc, title) {
    if (Object.hasOwn(ALIASES, title)) return doc.getElementById(ALIASES[title]);
    const labels = doc.querySelectorAll("#settingsSheetBody .setting-group-label, #settingsSheetBody summary, .onboarding-body .setting-group-label");
    const normalize = text => text.trim().replace(/\s+/g, " ").toLowerCase();
    return Array.from(labels).find(el => normalize(el.textContent).startsWith(normalize(title)));
  }

  const INDEX = Object.freeze(Object.entries(CATEGORIES).flatMap(([group, titles]) =>
    titles.map(title => Object.freeze({ group, title }))));

  // Retain the original panels (and their grid/persistence IDs) on six-tab hosts.
  // An old deep link to Orbit or About still selects the corresponding pair.
  function groupTabs(doc) {
    const tabs = doc.getElementById("settingsPageTabs");
    if (!tabs) return;
    const byId = id => doc.getElementById("settingsTab" + id);
    if (byId("Providers")) byId("Providers").textContent = "Providers & Routing";
    if (byId("Engine")) byId("Engine").textContent = "System & Safety";
    for (const [main, alias] of [["Appearance", "Orbit"], ["Engine", "About"]]) {
      const tab = byId(main), old = byId(alias);
      const first = doc.getElementById("settingsPage" + main);
      const second = doc.getElementById("settingsPage" + alias);
      if (!tab || !old || !first || !second) continue;
      old.hidden = true;
      old.style.display = "none";
      tab.setAttribute("aria-controls", first.id + " " + second.id);
      second.setAttribute("aria-labelledby", tab.id);
      const sync = () => {
        const selected = tab.getAttribute("aria-selected") === "true" || old.getAttribute("aria-selected") === "true";
        for (const node of [tab, first, second]) node.classList.toggle("is-active", selected);
        if (tab.getAttribute("aria-selected") !== String(selected)) tab.setAttribute("aria-selected", String(selected));
      };
      sync();
      if (doc.defaultView?.MutationObserver) {
        new doc.defaultView.MutationObserver(sync).observe(tabs, {
          subtree: true, attributes: true, attributeFilter: ["aria-selected"],
        });
      }
    }
  }

  function mountDirectory(doc, reveal) {
    groupTabs(doc);
    const search = doc.getElementById("settingsSearchInput");
    const bar = doc.getElementById("settingsSearchBar");
    const win = doc.defaultView;
    const matches = doc.createElement("div");
    matches.id = "settingsDirectory";
    matches.setAttribute("aria-label", "Matching settings");
    matches.setAttribute("role", "group");
    matches.hidden = true;
    matches.style.maxHeight = "25vh";
    matches.style.overflowY = "auto";
    const note = doc.createElement("div");
    note.className = "setting-desc";
    note.setAttribute("role", "status");

    function openEditor(title, openSheet = false) {
      if (openSheet) {
        if (typeof win?.fwOpenSettings === "function") win.fwOpenSettings();
        else doc.getElementById("openSettingsBtn")?.click();
      }
      const target = findEditor(doc, title);
      if (!target) {
        note.textContent = title === "Connect a page to Orbis"
          ? "Choose Connect on the requesting page to open its approval prompt."
          : title + " is unavailable in this session.";
        return false;
      }
      if (search) {
        search.value = "";
        search.dispatchEvent(new win.Event("input", { bubbles: true }));
      }
      if (target.closest("#fleet-safety")) {
        doc.getElementById("engineJumpSafetyBtn")?.click();
        target.closest(".pro-only")?.classList.add("work-expanded");
      }
      if (target.closest(".onboarding-body")) doc.getElementById("settingsOpenOnboardingBtn")?.click();
      for (const panel of [target.closest(".settings-page"), target.closest(".fwx-pane")]) {
        if (panel) doc.getElementById(panel.getAttribute("aria-labelledby"))?.click();
      }
      for (let el = target; el; el = el.parentElement) {
        if (el.tagName === "DETAILS") el.open = true;
        if (el.classList.contains("setting-group")) reveal(el);
      }
      const focus = () => {
        if (!target.hasAttribute("tabindex")) target.tabIndex = -1;
        target.focus({ preventScroll: true });
        target.scrollIntoView?.({ block: "center" });
      };
      if (doc.defaultView.requestAnimationFrame) doc.defaultView.requestAnimationFrame(focus);
      else focus();
      return true;
    }

    // The existing settings-search bundle filters actual cards, including late
    // mounts. Also offer direct jumps by catalog name, group and off-sheet alias.
    if (bar && search && !doc.getElementById(matches.id)) {
      bar.after(matches, note);
      function filter() {
        note.textContent = "";
        const query = search.value.trim().toLowerCase();
        const hits = query ? INDEX.filter(({ group, title }) =>
          (group + " " + title).toLowerCase().includes(query)) : [];
        matches.hidden = !hits.length;
        matches.replaceChildren(...hits.map(({ title }) => {
          const button = doc.createElement("button");
          button.type = "button";
          button.className = "mini-btn";
          button.textContent = title;
          button.addEventListener("click", () => openEditor(title));
          return button;
        }));
      }
      search.addEventListener("input", filter);
      filter();
    }
    return openEditor;
  }

  const STATE_KEY = "fw.settingsSections.v2";
  const LEGACY_COLLAPSED_KEY = "fw.settingsCollapsed.v1";
  const OPEN = "open";
  const CLOSED = "closed";
  const MAX_SLUG_CHARS = 48;
  const BODY_ID_SUFFIX = "-body";
  const DEFAULT_TITLE = "Settings section";
  const INTERACTIVE_SELECTOR = "button, a, input, select, textarea, label, [role='switch']";
  const LABEL_SELECTOR = ".setting-group-label, .setting-name, .setting-title";
  /* Cards whose renderer replaces their children (FWModelPanel.mount) keep their own markup. */
  const RENDERER_OWNED_IDS = Object.freeze(["modelCatalogPanel"]);
  const CHEVRON_SVG =
    '<svg width="13" height="13" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.9" ' +
    'stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m4 6 4 4 4-4"/></svg>';

  function slugifyTitle(text) {
    return String(text || "section")
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-|-$/g, "")
      .slice(0, MAX_SLUG_CHARS) || "section";
  }

  /* Stored state is a plain {id: "open"|"closed"} map. Anything else reads as empty. */
  function parseState(raw) {
    try {
      const data = raw ? JSON.parse(raw) : null;
      if (!data || typeof data !== "object" || Array.isArray(data)) return {};
      const out = {};
      for (const [id, value] of Object.entries(data)) {
        if (value === OPEN || value === CLOSED) out[String(id)] = value;
      }
      return out;
    } catch (_) {
      return {};
    }
  }

  /* v1 stored only the ids a user collapsed; carry those over as explicit "closed". */
  function migrateLegacy(rawV1) {
    try {
      const list = rawV1 ? JSON.parse(rawV1) : [];
      if (!Array.isArray(list)) return {};
      const out = {};
      for (const id of list) out[String(id)] = CLOSED;
      return out;
    } catch (_) {
      return {};
    }
  }

  function resolveCollapsed(id, opensByDefault, state) {
    const saved = state && state[id];
    if (saved === OPEN) return false;
    if (saved === CLOSED) return true;
    return !opensByDefault;
  }

  function isFoldCard(groupEl) {
    return groupEl.tagName === "DETAILS" || groupEl.classList.contains("is-fold-card");
  }

  /* Only top-level plain cards inside the Settings body get a chevron header. */
  function isEnhanceable(groupEl, bodyEl) {
    if (!groupEl || !bodyEl || groupEl.dataset.fwCollapsibleWired === "1") return false;
    if (isFoldCard(groupEl) || groupEl.dataset.settingsSection === "static") return false;
    if (RENDERER_OWNED_IDS.includes(groupEl.id)) return false;
    if (groupEl.closest("#settingsSheetBody") !== bodyEl) return false;
    const parent = groupEl.parentElement;
    return !(parent && parent.closest(".setting-group"));
  }

  function mount(doc) {
    const settingsBody = doc.getElementById("settingsSheetBody");
    const settingsSheet = doc.getElementById("settingsSheet");
    if (!settingsBody) return null;
    const win = doc.defaultView || globalThis;
    const storage = (() => { try { return win.localStorage; } catch (_) { return null; } })();
    let state = {};
    if (storage) {
      try {
        const raw = storage.getItem(STATE_KEY);
        state = raw ? parseState(raw) : migrateLegacy(storage.getItem(LEGACY_COLLAPSED_KEY));
      } catch (_) {}
    }
    const usedIds = new Set();
    const groups = new Map();

    function saveState() {
      if (!storage) return;
      try { storage.setItem(STATE_KEY, JSON.stringify(state)); } catch (_) {}
    }
    function isSearching() {
      return Boolean(settingsSheet && settingsSheet.classList.contains("is-searching"));
    }

    function resolveGroupId(groupEl, titleText) {
      if (groupEl.dataset.fwSgId) return groupEl.dataset.fwSgId;
      let id = groupEl.id ? String(groupEl.id) : "sg-" + slugifyTitle(titleText);
      if (!groupEl.id && usedIds.has(id)) {
        let n = 2;
        while (usedIds.has(id + "-" + n)) n++;
        id = id + "-" + n;
      }
      usedIds.add(id);
      groupEl.dataset.fwSgId = id;
      return id;
    }

    function makeEl(tag, className, text) {
      const el = doc.createElement(tag);
      if (className) el.className = className;
      if (text != null) el.textContent = text;
      return el;
    }

    function addSubtitle(headRow, labelEl, groupEl) {
      const text = String(groupEl.dataset.settingsSubtitle || "").trim();
      if (!text || headRow.querySelector(".fw-sec-sub")) return;
      let host = labelEl && labelEl.parentElement;
      if (!labelEl || host === headRow) {
        host = makeEl("div", "fw-sec-titles");
        headRow.insertBefore(host, labelEl || headRow.firstChild);
        if (labelEl) host.appendChild(labelEl);
      } else if (!host.classList.contains("fw-sec-titles") && host.parentElement === headRow) {
        const titles = makeEl("div", "fw-sec-titles");
        headRow.insertBefore(titles, host);
        titles.appendChild(host);
        host = titles;
      }
      host.appendChild(makeEl("div", "fw-sec-sub", text));
    }

    function decorateFoldCard(groupEl) {
      if (groupEl.dataset.fwSecDecorated === "1") return;
      const text = String(groupEl.dataset.settingsSubtitle || "").trim();
      const summary = groupEl.querySelector("details > summary");
      if (!text || !summary) return;
      groupEl.dataset.fwSecDecorated = "1";
      summary.appendChild(makeEl("span", "fw-sec-sub", text));
    }

    function buildHeadRow(groupEl) {
      const firstEl = groupEl.firstElementChild;
      if (groupEl.id === "settingsEngineSafetyGroup") {
        const details = groupEl.querySelector("#fwxSafetyHooksDetails");
        const summary = details ? details.querySelector(":scope > summary") : null;
        const summaryLbl = summary ? summary.querySelector(".setting-group-label") : null;
        const hooksTag = summary ? summary.querySelector("#uthHooksSummaryTag") : null;
        if (details) details.open = true;
        const title = (summaryLbl && summaryLbl.textContent.trim()) || "Safety & Hooks";
        const headRow = makeEl("div", "setting-row fw-sg-head");
        const lbl = makeEl("div", "setting-group-label", title);
        const right = makeEl("div", "fw-sg-head-right");
        if (hooksTag) right.appendChild(hooksTag);
        headRow.append(lbl, right);
        groupEl.insertBefore(headRow, groupEl.firstChild);
        return { headRow, labelEl: lbl, title };
      }
      if (firstEl && firstEl.classList.contains("setting-row")) {
        firstEl.classList.add("fw-sg-head");
        const labelEl = firstEl.querySelector(LABEL_SELECTOR);
        let right = firstEl.querySelector(".fw-sg-head-right");
        if (!right) {
          right = makeEl("div", "fw-sg-head-right");
          Array.from(firstEl.children).slice(1).forEach((child) => right.appendChild(child));
          firstEl.appendChild(right);
        }
        return { headRow: firstEl, labelEl, title: (labelEl && labelEl.textContent.trim()) || DEFAULT_TITLE };
      }
      if (firstEl && (firstEl.classList.contains("setting-group-label") || firstEl.classList.contains("setting-title"))) {
        const headRow = makeEl("div", "setting-row fw-sg-head");
        groupEl.insertBefore(headRow, firstEl);
        headRow.append(firstEl, makeEl("div", "fw-sg-head-right"));
        return { headRow, labelEl: firstEl, title: firstEl.textContent.trim() || DEFAULT_TITLE };
      }
      const found = groupEl.querySelector(LABEL_SELECTOR);
      const title = (found && found.textContent.trim()) || DEFAULT_TITLE;
      const headRow = makeEl("div", "setting-row fw-sg-head");
      const lbl = makeEl("div", "setting-group-label", title);
      headRow.append(lbl, makeEl("div", "fw-sg-head-right"));
      groupEl.insertBefore(headRow, groupEl.firstChild);
      return { headRow, labelEl: lbl, title };
    }

    function apply(entry, collapsed) {
      entry.group.classList.toggle("is-collapsed", collapsed);
      entry.button.setAttribute("aria-expanded", String(!collapsed));
      entry.button.setAttribute("aria-label", (collapsed ? "Expand " : "Collapse ") + entry.title);
      entry.bodyWrap.inert = collapsed && !isSearching();
    }

    function setCollapsed(id, collapsed, persist) {
      const entry = groups.get(id);
      if (!entry) return false;
      apply(entry, collapsed);
      if (persist) {
        state[id] = collapsed ? CLOSED : OPEN;
        saveState();
      }
      return true;
    }

    function enhance(groupEl) {
      if (isFoldCard(groupEl)) { decorateFoldCard(groupEl); return; }
      if (!isEnhanceable(groupEl, settingsBody)) return;
      groupEl.dataset.fwCollapsibleWired = "1";
      const { headRow, labelEl, title } = buildHeadRow(groupEl);
      addSubtitle(headRow, labelEl, groupEl);
      const id = resolveGroupId(groupEl, title);
      const button = makeEl("button", "fw-sg-chevron-btn");
      button.type = "button";
      button.innerHTML = CHEVRON_SVG;
      (headRow.querySelector(".fw-sg-head-right") || headRow).appendChild(button);
      const bodyWrap = makeEl("div", "fw-sg-body");
      const bodyInner = makeEl("div", "fw-sg-body-inner");
      bodyInner.id = id + BODY_ID_SUFFIX;
      button.setAttribute("aria-controls", bodyInner.id);
      let node = headRow.nextSibling;
      while (node) {
        const next = node.nextSibling;
        bodyInner.appendChild(node);
        node = next;
      }
      bodyWrap.appendChild(bodyInner);
      groupEl.appendChild(bodyWrap);
      const entry = { group: groupEl, button, bodyWrap, title };
      groups.set(id, entry);
      apply(entry, resolveCollapsed(id, groupEl.hasAttribute("data-settings-open"), state));
      const toggle = () => setCollapsed(id, !groupEl.classList.contains("is-collapsed"), true);
      button.addEventListener("click", (e) => { e.preventDefault(); e.stopPropagation(); toggle(); });
      headRow.addEventListener("click", (e) => {
        if (e.target && e.target.closest && e.target.closest(INTERACTIVE_SELECTOR)) return;
        toggle();
      });
    }

    function enhanceAll() {
      settingsBody.querySelectorAll(".setting-group").forEach(enhance);
    }

    /* Expand a card (by element or id) without changing the stored default. */
    function reveal(target) {
      const el = typeof target === "string" ? doc.getElementById(target) : target;
      const group = el && el.closest ? el.closest(".setting-group") : null;
      if (!group) return false;
      if (group.tagName === "DETAILS") { group.open = true; return true; }
      const fold = group.querySelector(":scope > details.settings-fold");
      if (fold) { fold.open = true; return true; }
      return setCollapsed(group.dataset.fwSgId, false, false);
    }

    enhanceAll();
    const openEditor = mountDirectory(doc, reveal);
    if (typeof win.MutationObserver === "function") {
      let raf = 0;
      new win.MutationObserver(() => {
        if (!win.requestAnimationFrame) { enhanceAll(); return; }
        if (raf) return;
        raf = win.requestAnimationFrame(() => { raf = 0; enhanceAll(); });
      }).observe(settingsBody, { childList: true, subtree: true });
      if (settingsSheet) {
        new win.MutationObserver(() => {
          for (const entry of groups.values()) apply(entry, entry.group.classList.contains("is-collapsed"));
        }).observe(settingsSheet, { attributes: true, attributeFilter: ["class"] });
      }
    }
    return { reveal, openEditor, setCollapsed, groups };
  }

  let mounted = null;
  return {
    CATEGORIES,
    INDEX,
    openEditor(title) { return mounted?.openEditor(title, true) ?? false; },    findEditor,
    STATE_KEY,
    LEGACY_COLLAPSED_KEY,
    slugifyTitle,
    parseState,
    migrateLegacy,
    resolveCollapsed,
    isEnhanceable,
    mount(doc) { mounted = mount(doc); return mounted; },
    reveal(target) { return mounted ? mounted.reveal(target) : false; },
  };
});
