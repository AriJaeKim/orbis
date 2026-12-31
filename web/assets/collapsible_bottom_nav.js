(function initBottomNav() {
  "use strict";
  const nav = document.querySelector(".bottom-nav");
  if (!nav) return;

  // Reuse the dashboard's bound buttons and route IDs, including restored tabs.
  const surfaces = [
    ["Now", ["home", "now"]],
    ["Chat", ["chats", "chat", "overview"]],
    ["Work", ["work", "quotas", "project"]],
    ["System", ["system", "fleet", "usage", "monitor", "constellation"]],
  ];
  const buttons = Array.from(nav.querySelectorAll(".bottom-tab[data-tab]"));
  const tabs = surfaces.map(([label, routes]) => {
    const button = routes.map(route => buttons.find(b => b.dataset.tab === route)).find(Boolean);
    if (button) {
      const caption = button.querySelector("span");
      if (caption) caption.textContent = label;
      else button.textContent = label;
      button.setAttribute("aria-label", label);
    }
    return button;
  });
  nav.querySelectorAll(".bottom-orb-action").forEach(button => button.remove());
  if (tabs.every(Boolean)) {
    const selected = buttons.find(button => button.classList.contains("is-active"));
    nav.replaceChildren(...tabs);
    nav.classList.add("fw-flat-nav");
    function select(route) {
      const active = surfaces.findIndex(([, routes]) => routes.includes(route));
      if (active < 0) return;
      tabs.forEach((button, i) => {
        button.classList.toggle("is-active", i === active);
        if (i === active) button.setAttribute("aria-current", "page");
        else button.removeAttribute("aria-current");
      });
    }
    select(selected?.dataset.tab || "home");
    window.addEventListener("fw-tab-change", event => select(event.detail?.tab));

    // Older theme sheets force the collapsed bar to a 50px circle and hide all
    // tabs. Scope overrides to mobile so desktop keeps its existing visibility.
    const mobile = window.matchMedia?.("(max-width: 1023px)");
    const layout = {
      display: "grid", "grid-template-columns": "repeat(4, minmax(0, 1fr))",
      left: "0", right: "0", bottom: "0", width: "auto", height: "auto",
      "border-radius": "0", "padding-bottom": "env(safe-area-inset-bottom, 0px)",
      "touch-action": "auto", cursor: "default",
    };
    const main = document.querySelector(".app-main");
    const chat = document.querySelector("#tab-overview .fw-chats-main");
    function reserveSpace() {
      const height = mobile.matches ? Math.ceil(nav.getBoundingClientRect().height) : 0;
      nav.ownerDocument.documentElement.style.setProperty("--fw-bottom-nav-height", height + "px");
    }
    function applyLayout() {
      const set = (node, prop, value) => {
        if (mobile.matches) node.style.setProperty(prop, value, "important");
        else node.style.removeProperty(prop);
      };
      for (const [prop, value] of Object.entries(layout)) set(nav, prop, value);
      for (const button of tabs) {
        set(button, "display", "flex");
        set(button, "min-height", "48px");
      }
      // The docked chat fills the viewport independently of the page scroll.
      // Reserve the actual bar height, including menu scale and safe area.
      if (main) set(main, "padding-bottom", "var(--fw-bottom-nav-height)");
      if (chat) {
        set(chat, "box-sizing", "border-box");
        set(chat, "padding-bottom", "calc(var(--fw-bottom-nav-height) + var(--fw-status-height, 0px))");
        set(chat, "--fw-nav-orb-clearance", "0px");
      }
      reserveSpace();
    }
    if (mobile) {
      applyLayout();
      mobile.addEventListener?.("change", applyLayout);
      if (typeof ResizeObserver === "function") new ResizeObserver(reserveSpace).observe(nav);
    }
  }

  // The composer minimizer and height tracking are independent of navigation.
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
  }
  composeMinBtn?.addEventListener("click", () => setComposeCollapsed(true, true));
  composePill?.addEventListener("click", () => setComposeCollapsed(false, true));
  try {
    if (localStorage.getItem(COMPOSE_COLLAPSED_KEY) === "1") setComposeCollapsed(true, false);
  } catch {}
  syncComposerHeight();
  if (compose && typeof ResizeObserver === "function") {
    const ro = new ResizeObserver(syncComposerHeight);
    ro.observe(compose);
  }
  if (compose && typeof MutationObserver === "function") {
    new MutationObserver(syncComposerHeight).observe(compose, {
      attributes: true, attributeFilter: ["hidden", "class", "style"], childList: true, subtree: true,
    });
  }

  function clearStaleComposerFocus() {
    if (document.activeElement?.id !== "orchDraft") document.body.classList.remove("fw-composer-focused");
  }
  function recoverNav() {
    clearStaleComposerFocus();
    if (window.innerWidth <= 1023) nav.classList.remove("is-scroll-hidden");
  }
  for (const event of ["resize", "orientationchange", "pageshow", "fw-ui-scale-change"]) {
    window.addEventListener(event, () => { recoverNav(); syncComposerHeight(); });
  }
  window.addEventListener("fw-tab-change", recoverNav);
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

  document.addEventListener("focusin", (ev) => {
    if (window.innerWidth <= 1023 && ev.target && ev.target.id === "orchDraft") {
      document.body.classList.add("fw-composer-focused");
    }
  });
  document.addEventListener("focusout", (ev) => {
    if (ev.target?.id === "orchDraft") setTimeout(clearStaleComposerFocus, 120);
  });
})();
