
(function initOrbisKpiCompactObserver() {
  "use strict";
  function syncKpiCompact() {
    const grid = document.querySelector("#tab-constellation .orb-kpi-grid");
    if (!grid) return;
    const w = grid.getBoundingClientRect().width;
    if (w > 0) {
      if (w < 440 || window.innerWidth < 640) grid.setAttribute("data-orb-kpi-compact", "1");
      else grid.removeAttribute("data-orb-kpi-compact");
    }
  }
  syncKpiCompact();
  window.addEventListener("resize", syncKpiCompact, { passive: true });
  window.addEventListener("fw-tab-change", () => requestAnimationFrame(syncKpiCompact));
  const kpiEl = document.querySelector("#tab-constellation .orb-kpi-grid");
  if (kpiEl && typeof window.ResizeObserver === "function") {
    new window.ResizeObserver(syncKpiCompact).observe(kpiEl);
  }
})();
