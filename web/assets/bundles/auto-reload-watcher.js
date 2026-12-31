
(() => {
  const UI_VERSION_POLL_INTERVAL_MS = 15000;
  const AUTO_RELOAD_TOUCH_COOLDOWN_MS = 5000;
  let touching = false;
  let lastTouchAt = -Infinity;
  function trackTouch(ev) {
    touching = ev.touches.length > 0;
    lastTouchAt = Date.now();
  }
  for (const type of ["touchstart", "touchend", "touchcancel"]) {
    window.addEventListener(type, trackTouch, { capture: true, passive: true });
  }

  let initialEtag = "";
  let reloadPending = false;

  async function fetchCurrentEtag() {
    const headers = initialEtag ? { "If-None-Match": initialEtag } : {};
    const resp = await fetch("/", {
      method: "HEAD",
      cache: "no-store",
      credentials: "same-origin",
      headers
    });
    if (!resp) return "";
    if (resp.status === 304) return initialEtag;
    if (!resp.ok) return "";
    return String(resp.headers.get("etag") || "").trim();
  }

  function isSafeToAutoReload() {
    if (document.hidden || touching || Date.now() - lastTouchAt < AUTO_RELOAD_TOUCH_COOLDOWN_MS) return false;
    if (window.__fwHasOpenOverlay()) return false;
    if (typeof window.__fwOrchIsRunning === "function" && window.__fwOrchIsRunning()) return false;
    const draftEl = document.getElementById("orchDraft");
    if (draftEl && String(draftEl.value || "").trim().length > 0) return false;
    if (Array.isArray(window.__fwPendingOfflinePrompts) && window.__fwPendingOfflinePrompts.length > 0) return false;
    return true;
  }

  function triggerHardReload() {
    if (reloadPending) return;
    reloadPending = true;
    const url = new URL(window.location.href);
    if (url.searchParams.has("_fw_v")) {
      url.searchParams.delete("_fw_v");
      window.location.replace(url.toString());
      return;
    }
    window.location.reload();
  }

  async function pollUiVersion() {
    if (reloadPending || document.hidden) return;
    try {
      const etag = await fetchCurrentEtag();
      if (!etag) return;
      if (!initialEtag) {
        initialEtag = etag;
        return;
      }
      if (etag !== initialEtag && isSafeToAutoReload()) {
        triggerHardReload();
      }
    } catch (_) {}
  }

  pollUiVersion();
  fwVisibleInterval(pollUiVersion, UI_VERSION_POLL_INTERVAL_MS, 60000);
})();
