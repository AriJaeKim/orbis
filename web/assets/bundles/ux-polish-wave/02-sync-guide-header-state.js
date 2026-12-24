  function syncGuideHeaderState() {
    let opened = false, dismissed = false;
    try {
      opened = localStorage.getItem(GUIDE_OPENED_KEY) === "1";
      dismissed = localStorage.getItem(GUIDE_DISMISSED_KEY) === "1";
    } catch (_) {}
    if (guideWrap) {
      guideWrap.classList.toggle("is-opened", opened);
      guideWrap.classList.toggle("is-dismissed", dismissed);
    }
    const mobWrap = document.getElementById("fwMobGuideWrap");
    if (mobWrap) {
      mobWrap.classList.toggle("is-opened", opened);
      mobWrap.classList.toggle("is-dismissed", dismissed);
    }
    if (aboutRestoreGuideBtn) {
      aboutRestoreGuideBtn.textContent = dismissed ? "Show Guide Button in Header" : "Hide Guide Button in Header";
    }
  }
  window.__fwSyncGuideDismissState = syncGuideHeaderState;

  if (guideBtn) {
    guideBtn.addEventListener("click", () => {
      try { localStorage.setItem(GUIDE_OPENED_KEY, "1"); } catch (_) {}
      syncGuideHeaderState();
    });
  }
  if (guideDismissBtn) {
    guideDismissBtn.addEventListener("click", (e) => {
      e.stopPropagation();
      try { localStorage.setItem(GUIDE_DISMISSED_KEY, "1"); } catch (_) {}
      syncGuideHeaderState();
      if (typeof showToast === "function") showToast("Guide hidden — find it anytime in Settings → About");
    });
  }
  if (aboutOpenGuideBtn) {
    aboutOpenGuideBtn.addEventListener("click", () => {
      const closeSet = document.getElementById("closeSettingsBtn");
      if (closeSet) closeSet.click();
      if (guideBtn) guideBtn.click();
    });
  }
  if (aboutRestoreGuideBtn) {
    aboutRestoreGuideBtn.addEventListener("click", () => {
      let dismissed = false;
      try { dismissed = localStorage.getItem(GUIDE_DISMISSED_KEY) === "1"; } catch (_) {}
      try { localStorage.setItem(GUIDE_DISMISSED_KEY, dismissed ? "0" : "1"); } catch (_) {}
      syncGuideHeaderState();
    });
  }
  syncGuideHeaderState();
})();
