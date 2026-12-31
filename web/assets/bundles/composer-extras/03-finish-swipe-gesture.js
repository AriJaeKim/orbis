  function finishSwipeGesture() {
    window.removeEventListener("touchmove", onDrawerMove, true);
    if (!tracking || !dragMode) {
      resetSwipeState();
      return;
    }
    suppressDrawerHandleClickUntil = Date.now() + 260;
    const prefs = gesturePrefs;
    const sens = SWIPE_SENS_PRESETS[prefs.sensitivity] || SWIPE_SENS_PRESETS.low;
    const elapsed = Math.max(1, Date.now() - startTime);
    const velocity = Math.abs(lastDx) / elapsed;
    const mode = dragMode;
    const dx = lastDx;
    const drawerW = activeDrawerW || 300;

    sx = null;
    sy = null;
    startTime = 0;
    lastDx = 0;
    tracking = false;
    axisLock = null;
    dragMode = null;
    window.__fwSwipeAxisLock = null;

    // Restore CSS transitions cleanly before clearing inline transform/opacity so snap animates from finger position
    if (mode === "open-left" || mode === "close-left") {
      if (sidebar) {
        sidebar.classList.remove("is-dragging");
        sidebar.style.removeProperty("transition");
        void sidebar.offsetWidth;
      }
      if (backdrop) {
        backdrop.classList.remove("is-dragging");
        backdrop.style.removeProperty("transition");
        void backdrop.offsetWidth;
      }
    } else {
      if (inboxBd) {
        inboxBd.classList.remove("is-dragging");
        inboxBd.style.removeProperty("transition");
        void inboxBd.offsetWidth;
      }
      if (rightDrawerEl) {
        rightDrawerEl.style.removeProperty("transition");
        void rightDrawerEl.offsetWidth;
      }
    }

    const passed = (d) => (drawerW > 0 && d / drawerW >= 0.35) || d >= sens.distPx || (d >= sens.velMinPx && velocity >= sens.velThresh);

    if (mode === "open-right") {
      clearRightDragStyles();
      if (passed(-dx)) {
        setInboxOpen(true);
      } else {
        if (inboxBd) inboxBd.classList.remove("is-open");
        rightCloseTimer = window.setTimeout(() => {
          rightCloseTimer = null;
          restoreFromOverlay(inboxBd, _ibOrig);
        }, 270);
      }
    } else if (mode === "close-right") {
      clearRightDragStyles();
      if (passed(dx)) {
        setInboxOpen(false);
      } else {
        setInboxOpen(true);
      }
    } else if (mode === "open-left") {
      clearLeftDragStyles();
      if (passed(dx)) {
        openDrawer(true);
      } else {
        if (sidebar) sidebar.classList.remove("is-open");
        if (backdrop) {
          backdrop.classList.add("is-closing");
          leftCloseTimer = window.setTimeout(() => {
            leftCloseTimer = null;
            backdrop.classList.remove("is-closing");
            backdrop.hidden = true;
          }, 260);
        }
      }
    } else if (mode === "close-left") {
      clearLeftDragStyles();
      if (passed(-dx)) {
        if (sidebar) sidebar.classList.remove("is-open");
        if (backdrop) {
          backdrop.classList.add("is-closing");
          leftCloseTimer = window.setTimeout(() => {
            leftCloseTimer = null;
            backdrop.classList.remove("is-closing");
            backdrop.hidden = true;
            if (window.innerWidth > 1023) {
              restoreFromOverlay(backdrop, _bdOrig);
              restoreFromOverlay(sidebar, _sbOrig);
            }
          }, 260);
        }
      } else {
        openDrawer(true);
      }
    }
  }

  window.addEventListener("touchend", finishSwipeGesture, { capture: true, passive: true });
  window.addEventListener("touchcancel", resetSwipeState, { capture: true, passive: true });
})();
