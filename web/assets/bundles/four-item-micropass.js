
(function initFwFourItemMicropass() {
  "use strict";

  // 1. Live desktop .app-header height measurement for zero-overlap clearance
  function syncDesktopHeaderClearance() {
    const header = document.querySelector(".app-header");
    if (!header) return;
    const inner = header.querySelector(".header-inner");
    const brand = header.querySelector(".brand");
    const controls = header.querySelector(".header-controls");
    const nav = header.querySelector(".desktop-nav");
    if (window.innerWidth >= 1024 && inner && brand && controls && nav) {
      const style = getComputedStyle(inner);
      const width = inner.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight);
      // Wrapped rows have a smaller scrollWidth. Measure the same single row in both layouts.
      const gap = parseFloat(getComputedStyle(brand).columnGap) || 0;
      const widths = Array.from(brand.children, child => child.getBoundingClientRect().width).filter(Boolean);
      const brandWidth = widths.reduce((sum, width) => sum + width, 0) + Math.max(0, widths.length - 1) * gap;
      const side = Math.max(brandWidth, controls.scrollWidth);
      const required = nav.scrollWidth + 2 * (side + (parseFloat(style.columnGap) || 0));
      inner.classList.toggle("fw-stack-nav", required > width);
    }
    const rect = header.getBoundingClientRect();
    if (rect.height > 0) {
      document.documentElement.style.setProperty("--fw-desktop-header-h", Math.ceil(rect.height) + "px");
    }
    if (window.innerWidth >= 1024 && document.body.classList.contains("fw-on-chats-tab") && window.scrollY !== 0) {
      window.scrollTo(0, 0);
    }
  }
  syncDesktopHeaderClearance();
  window.addEventListener("resize", syncDesktopHeaderClearance, { passive: true });
  window.addEventListener("fw-tab-change", () => window.requestAnimationFrame(syncDesktopHeaderClearance));
  const hdrEl = document.querySelector(".app-header");
  if (hdrEl && typeof window.ResizeObserver === "function") {
    const measure = new window.ResizeObserver(syncDesktopHeaderClearance);
    measure.observe(hdrEl);
    hdrEl.querySelectorAll(".header-inner,.brand,.header-controls,.desktop-nav").forEach(el => measure.observe(el));
  }

  // 2. Wire #orchDevicesBtn to open live Devices view on Monitor tab
  const orchDevicesBtn = document.getElementById("orchDevicesBtn");
  if (orchDevicesBtn && !orchDevicesBtn.__fwWired) {
    orchDevicesBtn.__fwWired = true;
    orchDevicesBtn.addEventListener("click", (e) => {
      e.preventDefault();
      const orchDlg = document.getElementById("orchPageOverlay");
      if (orchDlg && orchDlg.open && typeof orchDlg.close === "function") {
        try { orchDlg.close(); } catch (_) {}
      }
      if (typeof window.switchTab === "function") {
        window.switchTab("devices");
      } else {
        const monBtn = document.querySelector('[data-tab="usage"]');
        if (monBtn) monBtn.click();
      }
      if (typeof window.switchMonitorSub === "function") {
        window.switchMonitorSub("machines");
      }
      window.requestAnimationFrame(() => {
        const simpleMachines = document.getElementById("simpleFleetMachines");
        const simpleHeading = simpleMachines ? simpleMachines.previousElementSibling : null;
        const target = [
          document.getElementById("fleet-machines"),
          document.getElementById("defaultFleetHubPanel"),
          simpleMachines && simpleMachines.getBoundingClientRect().height > 0 ? simpleMachines : null,
          simpleHeading,
          document.getElementById("tab-monitor")
        ].find((el) => el && el.offsetParent !== null) || document.getElementById("tab-monitor");
        if (target) {
          try { target.scrollIntoView({ behavior: "smooth", block: "start" }); }
          catch (_) { target.scrollIntoView(); }
        }
      });
    });
  }

  // 4. Ensure Suggest toggle + empty-state chips are synced on startup
  if (typeof window.__fwApplySuggestPromptsState === "function" && typeof window.__fwIsSuggestPromptsOn === "function") {
    window.__fwApplySuggestPromptsState(window.__fwIsSuggestPromptsOn());
  }
})();
