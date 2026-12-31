
(function () {
  if (window.__fwUiPolishPass2Wired) return;
  window.__fwUiPolishPass2Wired = true;

  function byId(id) {
    return document.getElementById(id);
  }

  // 1. Auto-open Projects Directory if user clicks filter pills, sort, or + New Project
  function wireProjectDirectoryAutoOpen() {
    var dirDetails = byId("fwProjDirectoryDetails");
    if (!dirDetails) return;
    var filterWrap = byId("fwProjFilterPills");
    if (filterWrap) {
      filterWrap.addEventListener("click", function (ev) {
        if (ev.target && ev.target.closest("[data-proj-filter]")) {
          dirDetails.open = true;
        }
      });
    }
    var sortSel = byId("fwProjSortSelect");
    if (sortSel) {
      sortSel.addEventListener("change", function () {
        dirDetails.open = true;
      });
    }
  }

  // 2. Mirror live pill/count text into collapsed <details> summaries so glanceable status stays live
  function syncMirrorPills() {
    var pairs = [
      ["fwProjectsAllCount", "fwProjDirectoryCountPill", "Browse"],
      ["regressionReceiptsSummaryTag", "fwProjRegMirrorPill", "Receipts"],
      ["liveSwimlaneEtaPill", "fwProjEtaMirrorPill", "ETAs"],
      ["proGuidePill", "fwMonGuideMirrorPill", "LIVE"],
      ["pipelineWtCountTag", "fwMonWtMirrorPill", "—"],
      ["fwRagEngineActiveTag", "fwFleetRagEngineMirrorPill", "Configure"],
      ["safetyGranularHooksTag", "fwSafetyHooksMirrorPill", "Hooks"],
      ["auditCountTag", "fwSafetyAuditMirrorPill", "Events"]
    ];
    for (var i = 0; i < pairs.length; i++) {
      var src = byId(pairs[i][0]);
      var dst = byId(pairs[i][1]);
      if (src && dst) {
        var txt = (src.textContent || "").trim();
        var next = txt && txt !== "—" ? txt : pairs[i][2];
        if (dst.textContent !== next) dst.textContent = next;
      }
    }
    var dirTitle = document.querySelector("#orbDirectoryPanel .orb-panel-title");
    var orbDirPill = byId("fwOrbDirCountPill");
    if (dirTitle && orbDirPill) {
      var m = (dirTitle.textContent || "").match(/\d+/);
      if (m && orbDirPill.textContent !== m[0] + " nodes") orbDirPill.textContent = m[0] + " nodes";
    }
    // Hide noisy "path unavailable" backing-file chips while keeping real paths visible
    var chips = document.querySelectorAll(".fw-backing-file-info");
    for (var j = 0; j < chips.length; j++) {
      var t = (chips[j].textContent || "").trim().toLowerCase();
      chips[j].classList.toggle("is-unavailable", !t || t === "path unavailable");
    }
  }

  function initPass2() {
    wireProjectDirectoryAutoOpen();
    syncMirrorPills();
    const MIRROR_PILLS_SYNC_MS = 3500;
    fwVisibleInterval(syncMirrorPills, MIRROR_PILLS_SYNC_MS, 15000);
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", initPass2, { once: true });
  } else {
    initPass2();
  }
})();
