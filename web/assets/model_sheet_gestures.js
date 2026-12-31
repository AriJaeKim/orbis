"use strict";
// Vertical drag while open and swipe up from the composer.
const wireModelSheetGestures = ({
  sheet, msPanel, provBar, searchEl, renderAll, readFromDom, closeModelSheet,
  cancelClose, suppressClickUntil
}) => {
  if (!msPanel) return;
  const CLOSE_DISTANCE_PX = 110;
  const CLOSE_HEIGHT_FRACTION = 0.28;
  const CLOSE_SPEED_PX_PER_MS = 0.45;
  const OPEN_DISTANCE_PX = 72;
  const OPEN_HEIGHT_FRACTION = 0.25;
  const OPEN_SPEED_PX_PER_MS = 0.42;
  const MIN_FLICK_DISTANCE_PX = 24;
  const SUPPRESS_CLICK_MS = 280;
  const FALLBACK_PANEL_HEIGHT_PX = 420;
  const msList = document.getElementById("fwMsList");
  const COMPOSER_UP_SEL = "#orchCompose, #promptComposer, .orch-compose-card, .orch-floating-bar, #orchTargetBtn, #composerTargetPill, #orbitModelSheetBtn, #orbitAutoPill, .orbit-prompter-controls";

  // A. Drag down while open to follow finger 1:1 & dismiss/snap
  let downTrack = null;
  msPanel.addEventListener("touchstart", (e) => {
    if (!sheet.classList.contains("is-open") || !e.touches || e.touches.length !== 1) return;
    const t = e.target;
    if (t && t.closest && t.closest(".fw-ms-head, .fw-ms-footer")) return;
    const inList = !!(msList && t && msList.contains(t));
    if (inList && msList.scrollTop > 0) return;
    downTrack = {
      sx: e.touches[0].clientX,
      sy: e.touches[0].clientY,
      startTime: Date.now(),
      lastDy: 0,
      inList: inList,
      dragging: false,
      cancelled: false
    };
  }, { passive: true });

  msPanel.addEventListener("touchmove", (e) => {
    if (!downTrack || downTrack.cancelled || !e.touches || e.touches.length !== 1) return;
    const dx = e.touches[0].clientX - downTrack.sx;
    const dy = e.touches[0].clientY - downTrack.sy;
    if (!downTrack.dragging) {
      if (downTrack.inList && msList && msList.scrollTop > 0) {
        downTrack.cancelled = true;
        return;
      }
      if (Math.abs(dx) > Math.abs(dy) && Math.abs(dx) > 10) {
        downTrack.cancelled = true;
        return;
      }
      if (dy < -6) {
        downTrack.cancelled = true;
        return;
      }
      if (dy > 8) {
        downTrack.dragging = true;
        sheet.classList.add("is-dragging");
        msPanel.style.setProperty("transition", "none", "important");
        sheet.style.setProperty("transition", "none", "important");
      } else {
        return;
      }
    }
    if (e.cancelable) e.preventDefault();
    const clamped = Math.max(0, dy);
    downTrack.lastDy = clamped;
    const panelH = msPanel.offsetHeight || FALLBACK_PANEL_HEIGHT_PX;
    const prog = Math.max(0, 1 - clamped / panelH);
    msPanel.style.transform = "translateY(" + clamped + "px)";
    sheet.style.opacity = String(Math.max(0.12, prog));
  }, { passive: false });

  function endDownDrag() {
    if (!downTrack) return;
    const st = downTrack;
    downTrack = null;
    if (!st.dragging) return;
    const elapsed = Math.max(1, Date.now() - st.startTime);
    const vel = st.lastDy / elapsed;
    const panelH = msPanel.offsetHeight || FALLBACK_PANEL_HEIGHT_PX;
    sheet.classList.remove("is-dragging");
    msPanel.style.removeProperty("transition");
    sheet.style.removeProperty("transition");
    void msPanel.offsetHeight;
    if (st.lastDy >= Math.min(CLOSE_DISTANCE_PX, panelH * CLOSE_HEIGHT_FRACTION)
        || (vel >= CLOSE_SPEED_PX_PER_MS && st.lastDy > MIN_FLICK_DISTANCE_PX)) {
      msPanel.style.transform = "translateY(100%)";
      sheet.style.opacity = "0";
      closeModelSheet();
    } else {
      msPanel.style.removeProperty("transform");
      sheet.style.removeProperty("opacity");
    }
  }
  msPanel.addEventListener("touchend", endDownDrag, { passive: true });
  msPanel.addEventListener("touchcancel", endDownDrag, { passive: true });

  // B. Swipe UP from bottom composer / Auto bar area to pull Auto sheet up 1:1
  let upTrack = null;
  function resetUpTrack() {
    document.removeEventListener("touchmove", onComposerMove, true);
    upTrack = null;
  }

  document.addEventListener("touchstart", (e) => {
    if (sheet.open || sheet.classList.contains("is-open") || !e.touches || e.touches.length !== 1) {
      resetUpTrack();
      return;
    }
    if (document.querySelector("dialog[open]:not(#fwModelSheet), #settingsBackdrop.is-open, .fw-mode-picker-backdrop:not([hidden]), .glossary-backdrop.is-open")) {
      resetUpTrack();
      return;
    }
    if (window.__fwOrbDragging || document.querySelector(".bottom-nav.is-dragging")) {
      resetUpTrack();
      return;
    }
    const tgt = e.target;
    if (!tgt || !tgt.closest) { resetUpTrack(); return; }
    if (tgt.closest("#fwModelSheet, .bottom-nav, #fwNavOrbToggle, #fwNavPillClose")) {
      resetUpTrack();
      return;
    }
    const inComposerArea = tgt.closest(COMPOSER_UP_SEL);
    if (!inComposerArea) {
      resetUpTrack();
      return;
    }
    const ta = tgt.closest("textarea");
    if (ta && ta.scrollHeight > ta.clientHeight + 4) {
      resetUpTrack();
      return;
    }
    document.addEventListener("touchmove", onComposerMove, { capture: true, passive: false });
    upTrack = {
      sx: e.touches[0].clientX,
      sy: e.touches[0].clientY,
      startTime: Date.now(),
      lastUp: 0,
      panelH: 480,
      dragging: false,
      cancelled: false
    };
  }, { capture: true, passive: true });

  function onComposerMove(e) {
    if (!upTrack || upTrack.cancelled || !e.touches || e.touches.length !== 1) return;
    if (window.__fwSwipeAxisLock === "h" || window.__fwOrbDragging) {
      if (!upTrack.dragging) { upTrack.cancelled = true; return; }
    }
    const dx = e.touches[0].clientX - upTrack.sx;
    const dy = e.touches[0].clientY - upTrack.sy;
    if (!upTrack.dragging) {
      if (Math.abs(dx) > Math.abs(dy) * 0.8 && Math.abs(dx) > 10) {
        upTrack.cancelled = true;
        return;
      }
      if (dy > 8) {
        upTrack.cancelled = true;
        return;
      }
      if (dy < -12 && Math.abs(dy) > Math.abs(dx) * 1.35) {
        upTrack.dragging = true;
        cancelClose();
        readFromDom();
        provBar.value = "";
        if (searchEl) searchEl.value = "";
        renderAll();
        sheet.classList.remove("is-closing");
        if (typeof sheet.showModal === "function" && !sheet.open) {
          try { sheet.showModal(); } catch (_) {}
        }
        sheet.classList.add("is-open", "is-dragging");
        sheet.setAttribute("aria-hidden", "false");
        msPanel.style.setProperty("transition", "none", "important");
        sheet.style.setProperty("transition", "none", "important");
        upTrack.panelH = msPanel.offsetHeight || Math.min(window.innerHeight * 0.8, 520);
      } else {
        return;
      }
    }
    if (e.cancelable) e.preventDefault();
    const up = Math.max(0, -dy);
    upTrack.lastUp = up;
    const ty = Math.max(0, upTrack.panelH - up);
    const prog = Math.max(0, Math.min(1, up / upTrack.panelH));
    msPanel.style.transform = "translateY(" + ty + "px)";
    sheet.style.opacity = String(Math.max(0.1, prog));
  }

  function endUpDrag() {
    if (!upTrack) return;
    const st = upTrack;
    resetUpTrack();
    if (!st.dragging) return;
    suppressClickUntil(Date.now() + SUPPRESS_CLICK_MS);
    const elapsed = Math.max(1, Date.now() - st.startTime);
    const vel = st.lastUp / elapsed;
    sheet.classList.remove("is-dragging");
    msPanel.style.removeProperty("transition");
    sheet.style.removeProperty("transition");
    void msPanel.offsetHeight;
    if (st.lastUp >= Math.min(OPEN_DISTANCE_PX, st.panelH * OPEN_HEIGHT_FRACTION)
        || (vel >= OPEN_SPEED_PX_PER_MS && st.lastUp >= MIN_FLICK_DISTANCE_PX)) {
      msPanel.style.removeProperty("transform");
      sheet.style.removeProperty("opacity");
      const targetBtn = document.getElementById("composerTargetPill");
      if (targetBtn) targetBtn.setAttribute("aria-expanded", "true");
      const orchBtn = document.getElementById("orchTargetBtn");
      if (orchBtn) orchBtn.setAttribute("aria-expanded", "true");
    } else {
      msPanel.style.transform = "translateY(100%)";
      sheet.style.opacity = "0";
      closeModelSheet();
    }
  }
  document.addEventListener("touchend", endUpDrag, { capture: true, passive: true });
  document.addEventListener("touchcancel", endUpDrag, { capture: true, passive: true });
};
