
(function () {
  "use strict";
  const sheet = document.getElementById("settingsSheet");
  const input = document.getElementById("settingsSearchInput");
  const count = document.getElementById("settingsSearchCount");
  const body = document.getElementById("settingsSheetBody");
  if (!sheet || !input || !body) return;

  // Count cards and standalone controls once. Pages and provider wrappers only
  // inherit visibility from their children, including the inactive subpane.
  const containers = ".settings-page, #fwxProvShell, .fwx-pane, .fwx-subtabs, .stack";
  const chrome = ".fw-settings-tier-head, .fwx-grid-bar, .fwx-reset-foot, .fw-grid-drop-preview";
  const normalize = text => String(text || "").trim().replace(/\s+/g, " ").toLowerCase();
  function filterItem(item, q) {
    let hits = 0;
    if (item.matches(containers)) {
      for (const child of item.children) hits += filterItem(child, q);
    } else if (q && !item.hidden && !item.matches(chrome) && normalize(item.textContent).includes(q)) {
      hits = 1;
    }
    if (item.matches("[data-fwx-subtab]")) {
      // An inactive tab can be the only result. Keep it keyboard reachable.
      item.tabIndex = q ? (hits ? 0 : -1) : (item.getAttribute("aria-selected") === "true" ? 0 : -1);
    }
    item.classList.toggle("is-search-hidden", !!q && !hits);
    return hits;
  }

  function applyFilter() {
    const q = normalize(input.value);
    sheet.classList.toggle("is-searching", !!q);
    let shown = 0;
    for (const page of body.querySelectorAll(".settings-page")) shown += filterItem(page, q);
    for (const fold of body.querySelectorAll("details.settings-fold, details.setting-group, details.core-connect-card")) {
      if (q && !fold.closest(".is-search-hidden")) {
        if (!fold.open) {
          fold.open = true;
          fold.dataset.fwSearchOpened = "1";
        }
      } else if (fold.dataset.fwSearchOpened === "1") {
        fold.open = false;
        delete fold.dataset.fwSearchOpened;
      }
    }
    if (count) {
      count.hidden = !q;
      count.textContent = q ? shown + (shown === 1 ? " match" : " matches") : "";
    }
  }

  // Provider and drawer controls can mount after the user has started typing.
  const observer = new MutationObserver(applyFilter);
  function searchChanged() {
    observer.disconnect();
    applyFilter();
    body.scrollTop = 0;
    if (normalize(input.value)) observer.observe(body, { childList: true, subtree: true });
  }
  input.addEventListener("input", searchChanged);
  body.addEventListener("click", event => {
    // The provider shell selects the subtab first. Reveal its normal pane.
    if (!sheet.classList.contains("is-searching") || !event.target.closest("[data-fwx-subtab]")) return;
    input.value = "";
    searchChanged();
    document.getElementById("settingsTabProviders").click();
  });
})();
