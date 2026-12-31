
(function () {
  "use strict";
  const LEFT_KEY = "fw.leftDrawerW.v1";
  const RIGHT_KEY = "fw.rightDrawerW.v1";
  const LEFT_MIN = 220, LEFT_MAX = 520, LEFT_DEF = 276;
  const RIGHT_MIN = 320, RIGHT_MAX = 760, RIGHT_DEF = 440;
  const mq = window.matchMedia("(min-width: 1024px)");
  const clamp = (v, lo, hi) => Math.max(lo, Math.min(hi, Math.round(v)));

  function readStored(key, lo, hi) {
    try {
      const raw = localStorage.getItem(key);
      if (raw == null || raw === "") return null;
      const n = Number(raw);
      return Number.isFinite(n) ? clamp(n, lo, hi) : null;
    } catch (_) { return null; }
  }
  function saveStored(key, val) {
    try {
      if (val == null) localStorage.removeItem(key);
      else localStorage.setItem(key, String(val));
    } catch (_) {}
  }

  function enableKeyboardResize(handle, pane, min, max, reset, apply, direction) {
    handle.tabIndex = 0;
    handle.setAttribute("aria-controls", pane.id);
    handle.setAttribute("aria-valuemin", min);
    handle.setAttribute("aria-valuemax", max);
    const update = () => {
      if (pane.offsetWidth) handle.setAttribute("aria-valuenow", pane.offsetWidth);
    };
    new ResizeObserver(update).observe(pane);
    update();
    handle.addEventListener("keydown", ev => {
      const widths = { Home: min, End: max, Enter: reset, ArrowLeft: pane.offsetWidth - direction * 16, ArrowRight: pane.offsetWidth + direction * 16 };
      if (!Object.hasOwn(widths, ev.key)) return;
      ev.preventDefault();
      handle.setAttribute("aria-valuenow", apply(widths[ev.key], true));
    });
  }
  function applyLeftWidth(px, persist) {
    const w = clamp(px, LEFT_MIN, Math.min(LEFT_MAX, Math.max(LEFT_MIN, window.innerWidth - 360)));
    document.documentElement.style.setProperty("--fw-left-drawer-w", w + "px");
    if (persist) saveStored(LEFT_KEY, w);
    return w;
  }
  function applyRightWidth(px, persist) {
    const w = clamp(px, RIGHT_MIN, Math.min(RIGHT_MAX, Math.max(RIGHT_MIN, window.innerWidth - 48)));
    document.documentElement.style.setProperty("--fw-right-drawer-w", w + "px");
    if (persist) saveStored(RIGHT_KEY, w);
    return w;
  }

  function resetDrawerWidths() {
    document.documentElement.style.removeProperty("--fw-left-drawer-w");
    document.documentElement.style.removeProperty("--fw-right-drawer-w");
    saveStored(LEFT_KEY, null);
    saveStored(RIGHT_KEY, null);
  }
  window.__fwResetDrawerWidths = resetDrawerWidths;

  function init() {
    const savedL = readStored(LEFT_KEY, LEFT_MIN, LEFT_MAX);
    if (savedL != null) applyLeftWidth(savedL, false);
    const savedR = readStored(RIGHT_KEY, RIGHT_MIN, RIGHT_MAX);
    if (savedR != null) applyRightWidth(savedR, false);

    const sidebar = document.getElementById("fwChatsSidebar");
    const shell = document.getElementById("fwChatsShell");
    if (sidebar && !document.getElementById("fwLeftDrawerResizer")) {
      const h = document.createElement("div");
      h.id = "fwLeftDrawerResizer";
      h.className = "fw-drawer-resizer fw-drawer-resizer-left";
      h.setAttribute("role", "separator");
      h.setAttribute("aria-orientation", "vertical");
      h.setAttribute("aria-label", "Resize Chats sidebar");
      h.title = "Drag to resize sidebar (double-click to reset)";
      sidebar.appendChild(h);
      enableKeyboardResize(h, sidebar, LEFT_MIN, LEFT_MAX, LEFT_DEF, applyLeftWidth, 1);

      h.addEventListener("dblclick", (e) => {
        if (!mq.matches) return;
        e.preventDefault();
        e.stopPropagation();
        applyLeftWidth(LEFT_DEF, true);
      });

      h.addEventListener("pointerdown", (e) => {
        if (!mq.matches || e.button !== 0) return;
        e.preventDefault();
        e.stopPropagation();
        h.setPointerCapture(e.pointerId);
        const startX = e.clientX;
        const startW = sidebar.getBoundingClientRect().width || LEFT_DEF;
        let lastW = startW;
        h.classList.add("is-dragging");
        document.body.classList.add("fw-drawer-resizing");
        if (shell) shell.classList.add("is-drawer-resizing");

        const onMove = (ev) => {
          lastW = applyLeftWidth(startW + (ev.clientX - startX), false);
        };
        const onEnd = (commit) => {
          h.classList.remove("is-dragging");
          document.body.classList.remove("fw-drawer-resizing");
          if (shell) shell.classList.remove("is-drawer-resizing");
          h.removeEventListener("pointermove", onMove);
          h.removeEventListener("pointerup", onUp);
          h.removeEventListener("pointercancel", onCancel);
          h.removeEventListener("lostpointercapture", onCancel);
          if (commit) saveStored(LEFT_KEY, lastW);
          else applyLeftWidth(startW, false);
          try { if (h.hasPointerCapture(e.pointerId)) h.releasePointerCapture(e.pointerId); } catch (_) {}
        };
        const onUp = () => onEnd(true);
        const onCancel = () => onEnd(false);
        h.addEventListener("pointermove", onMove);
        h.addEventListener("pointerup", onUp);
        h.addEventListener("pointercancel", onCancel);
        h.addEventListener("lostpointercapture", onCancel);
      });
    }

    const rdrawer = document.getElementById("fwRightDrawer");
    if (rdrawer && !document.getElementById("fwRightDrawerResizer")) {
      const h = document.createElement("div");
      h.id = "fwRightDrawerResizer";
      h.className = "fw-drawer-resizer fw-drawer-resizer-right";
      h.setAttribute("role", "separator");
      h.setAttribute("aria-orientation", "vertical");
      h.setAttribute("aria-label", "Resize right drawer");
      h.title = "Drag to resize drawer (double-click to reset)";
      rdrawer.appendChild(h);
      enableKeyboardResize(h, rdrawer, RIGHT_MIN, RIGHT_MAX, RIGHT_DEF, applyRightWidth, -1);

      h.addEventListener("dblclick", (e) => {
        if (!mq.matches) return;
        e.preventDefault();
        e.stopPropagation();
        applyRightWidth(RIGHT_DEF, true);
      });

      h.addEventListener("pointerdown", (e) => {
        if (!mq.matches || e.button !== 0) return;
        e.preventDefault();
        e.stopPropagation();
        h.setPointerCapture(e.pointerId);
        const startX = e.clientX;
        const startW = rdrawer.getBoundingClientRect().width || RIGHT_DEF;
        let lastW = startW;
        h.classList.add("is-dragging");
        document.body.classList.add("fw-drawer-resizing");

        const onMove = (ev) => {
          lastW = applyRightWidth(startW + (startX - ev.clientX), false);
        };
        const onEnd = (commit) => {
          h.classList.remove("is-dragging");
          document.body.classList.remove("fw-drawer-resizing");
          h.removeEventListener("pointermove", onMove);
          h.removeEventListener("pointerup", onUp);
          h.removeEventListener("pointercancel", onCancel);
          h.removeEventListener("lostpointercapture", onCancel);
          if (commit) saveStored(RIGHT_KEY, lastW);
          else applyRightWidth(startW, false);
          try { if (h.hasPointerCapture(e.pointerId)) h.releasePointerCapture(e.pointerId); } catch (_) {}
        };
        const onUp = () => onEnd(true);
        const onCancel = () => onEnd(false);
        h.addEventListener("pointermove", onMove);
        h.addEventListener("pointerup", onUp);
        h.addEventListener("pointercancel", onCancel);
        h.addEventListener("lostpointercapture", onCancel);
      });
    }

    document.addEventListener("click", (e) => {
      if (e.target && e.target.closest && e.target.closest('[data-settings-reset="all"]')) {
        resetDrawerWidths();
      }
    });
  }

  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", init);
  else init();
})();
