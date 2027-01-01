/*
 * Mirrors DOM state onto plain classes so stylesheets never need `:has()`.
 * `:has()` makes Chromium re-check ancestors on every DOM write; these classes
 * change only when the state they describe changes. Loaded synchronously in
 * <head> so parsed markup is classed before first paint.
 */
(() => {
  "use strict";
  const doc = document;
  const byId = id => doc.getElementById(id);
  const has = (el, selector) => el.querySelector(selector) !== null;
  // toggle(name, force) leaves the attribute untouched when nothing changes.
  const set = (el, name, on) => { if (el) el.classList.toggle(name, !!on); };
  const openWithin = className =>
    Array.from(doc.getElementsByClassName(className)).filter(el => el.classList.contains("is-open"));

  const MENU_HOSTS = ".card, .panel, .composer, .composer-card, #promptComposer, .composer-toolbar, "
    + ".composer-row, .composer-target-wrap, .composer-toggles-bar, .delegate-quick-wrap, "
    + "[data-overview-block], .overview-block, section";

  function updatePair(el) {
    const blocks = Array.from(el.children).filter(child => child.hasAttribute("data-overview-block"));
    set(el, "fw-pair-empty", has(el, ":scope > :empty"));
    set(el, "fw-pair-min", blocks.some(block => has(block, ".is-minimized")));
  }

  // [container selector, update]. A container is re-read when anything in it changes.
  const RULES = [
    [MENU_HOSTS, (el, menus) => {
      const inside = menu => menu !== el && el.contains(menu);
      const delegate = menus.delegate.some(inside);
      const target = menus.target.some(inside);
      set(el, "fw-has-delegate-menu", delegate);
      set(el, "fw-has-target-menu", target);
      set(el, "fw-has-menu", delegate || target);
    }],
    [".setting-row", el => {
      set(el, "fw-has-segmented", has(el, ".segmented"));
      set(el, "fw-has-select", has(el, "select"));
      set(el, "fw-has-control", has(el, ":scope > .setting-control, :scope > .setting-control-stack"));
    }],
    [".orb-mode-bar", el => set(el, "fw-has-flowchart", has(el, "#orb-mode-flowchart"))],
    [".composer-head", el => set(el, "fw-has-orch-open", has(el, ".orch-open:not([hidden])"))],
    ["[data-overview-block]", el => {
      set(el, "fw-has-minimized", has(el, ".is-minimized"));
      set(el, "fw-has-min-panel", has(el, ":scope > .panel.is-minimized, :scope > .panel.fw-minimized"));
    }],
    [".overview-quota-pair", updatePair],
    [".fw5-tile-body", el => {
      set(el, "fw-has-pulse", has(el, ":scope > .fw5-tile-pulse"));
      set(el, "fw-has-graph", has(el, ":scope > .fwx-graph"));
    }],
    [".fw-setup-steps li", el => set(el, "fw-has-step-done", has(el, ".fw-step-done"))],
    [".fw4-dd, .fw4-card, .fw-routing-rule-card",
      el => set(el, "fw-dd-open", has(el, ".fw4-dd-panel:not([hidden])"))],
  ];
  const ANY_CONTAINER = RULES.map(rule => rule[0]).join(", ");

  // Page-level state: a handful of ID and class lookups, re-read once per batch.
  function syncPage() {
    const body = doc.body;
    if (!body) return;
    const overview = byId("tab-overview");
    const active = !!overview && overview.classList.contains("is-active");
    const pill = byId("fwTailscaleReconnectPill");
    const connect = byId("fwConnectPanel");
    const toast = byId("toast");
    set(body, "fw-ov-inactive", overview && !active);
    set(body, "fw-inbox-open", byId("inboxBackdrop")?.classList.contains("is-open"));
    set(body, "fw-sheet-open", openWithin("sheet-backdrop").length);
    set(body, "fw-modal-open", openWithin("modal-backdrop").length);
    set(body, "fw-connect-open", connect && !connect.hidden);
    set(body, "fw-auth-open", byId("fwAuthLoginOverlay"));
    for (const main of doc.getElementsByClassName("app-main")) {
      set(main, "fw-ov-active", active && main.contains(overview));
    }
    for (const header of doc.getElementsByClassName("app-header")) {
      let next = header.nextElementSibling;
      while (next && !(next.classList.contains("app-main") && next.contains(overview))) next = next.nextElementSibling;
      set(header, "fw-ov-active", active && next);
    }
    for (const older of doc.getElementsByClassName("fw-thread-older-bar")) {
      let next = older.nextElementSibling;
      while (next && !next.classList.contains("fw-chat-window-bar")) next = next.nextElementSibling;
      set(older, "fw-before-window", next);
    }
    set(toast, "fw-before-pill", pill && !pill.hidden && toast?.nextElementSibling === pill);
    const stage = byId("orbStageShell");
    set(stage, "fw-has-viz-select", stage && has(stage, "#fw5VizModeSelect"));
  }

  function sync(records) {
    const dirty = new Set();
    const walked = new Set();
    for (const record of records) {
      // Ancestors of the change, including the changed node itself.
      for (let el = record.target; el && el.nodeType === 1 && !walked.has(el); el = el.parentElement) {
        walked.add(el);
        if (el.matches(ANY_CONTAINER)) dirty.add(el);
      }
      // Containers that arrived inside newly inserted markup.
      for (const node of record.addedNodes) {
        if (node.nodeType !== 1 || !node.firstElementChild) {
          if (node.nodeType === 1 && node.matches(ANY_CONTAINER)) dirty.add(node);
          continue;
        }
        if (node.matches(ANY_CONTAINER)) dirty.add(node);
        for (const el of node.querySelectorAll(ANY_CONTAINER)) dirty.add(el);
      }
    }
    if (dirty.size) {
      const menus = { delegate: openWithin("delegate-menu"), target: openWithin("composer-target-menu") };
      for (const el of dirty) {
        for (const [selector, update] of RULES) if (el.matches(selector)) update(el, menus);
      }
    }
    syncPage();
  }

  const syncAll = () => sync([{ target: doc.documentElement, addedNodes: [doc.documentElement] }]);
  function watch() {
    new MutationObserver(sync).observe(doc.documentElement, {
      subtree: true,
      childList: true,
      attributes: true,
      attributeFilter: ["class", "hidden", "data-overview-block"],
    });
    syncAll();
  }
  if (doc.readyState !== "loading") return watch();
  // Observing the parser costs about a second on a throttled phone. While the
  // page loads, refresh only the cheap lookups that shape visible layout.
  const perFrame = () => {
    if (doc.readyState !== "loading") return;
    syncPage();
    for (const pair of doc.getElementsByClassName("overview-quota-pair")) updatePair(pair);
    requestAnimationFrame(perFrame);
  };
  requestAnimationFrame(perFrame);
  doc.addEventListener("DOMContentLoaded", watch, { once: true });
})();
