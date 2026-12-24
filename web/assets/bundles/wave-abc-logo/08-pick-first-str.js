  if (confirmRemoveBtn) {
    confirmRemoveBtn.addEventListener("click", async () => {
      confirmRemoveBtn.disabled = true;
      if (connStatus) connStatus.textContent = "Removing auto-updater via POST /v1/updater/remove…";
      try {
        const res = await apiJson("/v1/updater/remove", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({}) });
        if (res.ok) {
          applyUpdaterState(Object.assign({ removed: true }, (res.data && typeof res.data === "object") ? res.data : {}));
          if (connStatus) connStatus.textContent = "Auto-Updater completely removed — zero background network calls. Restore anytime.";
          toast("Auto-Updater removed");
        }
        else {
          if (removeConfirmBox) removeConfirmBox.hidden = true;
          const detail = updErr(res);
          if (connStatus) connStatus.textContent = "Remove failed (" + detail + ").";
          toast("Remove failed: " + detail);
        }
      } finally { confirmRemoveBtn.disabled = false; }
    });
  }
  if (restoreUpdBtn) {
    restoreUpdBtn.addEventListener("click", async () => {
      restoreUpdBtn.disabled = true;
      if (connStatus) connStatus.textContent = "Restoring auto-updater via POST /v1/updater/restore…";
      try {
        const res = await apiJson("/v1/updater/restore", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({}) });
        if (res.ok) {
          applyUpdaterState(Object.assign({ removed: false }, (res.data && typeof res.data === "object") ? res.data : {}));
          if (connStatus) connStatus.textContent = "Auto-Updater restored and active.";
          toast("Auto-Updater restored");
        }
        else { const detail = updErr(res); if (connStatus) connStatus.textContent = "Restore unavailable (" + detail + ")."; }
      } finally { restoreUpdBtn.disabled = false; }
    });
  }

  // ═══════════════════════════════════════════════════════════════
  // TRANSPARENCY: Backing File Info next to every Fleet JSON Button
  // ═══════════════════════════════════════════════════════════════
  function pickFirstStr(objs, keys) {
    for (let i = 0; i < objs.length; i++) {
      const o = objs[i];
      if (!o || typeof o !== "object") continue;
      for (let j = 0; j < keys.length; j++) {
        const v = o[keys[j]];
        if (typeof v === "string" && v.trim()) return v.trim();
      }
    }
    return "";
  }

  function basenameOf(p) {
    const clean = String(p || "").replace(/[\\/]+$/, "");
    const parts = clean.split(/[\\/]/);
    return parts[parts.length - 1] || clean;
  }

  function formatShortMtime(raw) {
    if (!raw) return "";
    if (typeof raw === "number" && isFinite(raw)) {
      const ms = raw > 1e12 ? raw : raw * 1000;
      const dt = new Date(ms);
      if (!isNaN(dt.getTime())) return dt.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
    }
    if (typeof raw === "string") {
      const dt = new Date(raw);
      if (!isNaN(dt.getTime())) return dt.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
      return raw.slice(0, 16);
    }
    return "";
  }

  function resolveBackingFileInfo(subKey, ld) {
    const d = (ld && typeof ld === "object") ? ld : null;
    const PATH_KEYS = ["path", "file", "file_path", "source_path", "config_path", "db_path", "store_path", "index_path", "backing_file", "backing_path"];
    const MTIME_KEYS = ["mtime", "updated_at", "modified_at", "last_modified", "generated_at"];

    let candidates = [];
    let statusTxt = "";

    if (d) {
      const bf = (d.backing_files && typeof d.backing_files === "object") ? d.backing_files[subKey] : null;
      if (bf) candidates.push(typeof bf === "string" ? { path: bf } : bf);

      if (subKey === "hooks") {
        candidates.push(d.hooks, d.toggles);
        statusTxt = d.hooks?.available ? "settings" : "unknown";
      } else if (subKey === "safety") {
        candidates.push(d.safety, d.toggles, d.hooks);
        if (d.safety && d.safety.status) statusTxt = String(d.safety.status);
        else statusTxt = d.hooks?.available ? "settings" : "unknown";
      } else if (subKey === "schedules") {
        candidates.push(d.fw_schedules, d.schedules, d.scheduled_tasks);
        const cnt = Array.isArray(d.scheduled_tasks) ? d.scheduled_tasks.length
          : (d.fw_schedules && Array.isArray(d.fw_schedules.schedules) ? d.fw_schedules.schedules.length : null);
        if (cnt != null) statusTxt = cnt + " jobs";
      } else if (subKey === "rag") {
        const firstStore = Array.isArray(d.local_stores) && d.local_stores.length ? d.local_stores[0] : null;
        candidates.push(d.rag, window.__fwLastLiveRag, firstStore);
        if (d.rag && d.rag.status) statusTxt = String(d.rag.status);
        else if (d.rag && typeof d.rag.online === "boolean") statusTxt = d.rag.online ? "online" : "offline";
      } else if (subKey === "token_mode") {
        candidates.push(d.token_economics, d.toggles);
        if (d.toggles && d.toggles.burn_mode) statusTxt = String(d.toggles.burn_mode);
      } else if (subKey === "pace") {
        candidates.push(d.team_gate, d.pacing, d.toggles);
        if (d.team_gate && d.team_gate.status) statusTxt = String(d.team_gate.status);
      } else if (subKey === "services") {
        candidates.push(d.services, d.providers && d.providers.daemon);
      } else if (subKey === "skills") {
        candidates.push(d.skills_meta, Array.isArray(d.skills) && d.skills[0]);
      }
    }

    const filePath = pickFirstStr(candidates, PATH_KEYS);
    const mtimeRaw = pickFirstStr(candidates.concat(d ? [d] : []), MTIME_KEYS);
    const mtimeShort = formatShortMtime(mtimeRaw);

    if (filePath) {
      const fname = basenameOf(filePath);
      const parts = [fname];
      if (statusTxt) parts.push(statusTxt);
      if (mtimeShort) parts.push(mtimeShort);
      return {
        known: true,
        text: parts.join(" · "),
        title: "Backing file: " + filePath + (statusTxt ? (" | status: " + statusTxt) : "") + (mtimeRaw ? (" | mtime: " + mtimeRaw) : "")
      };
    }

    const DEFAULT_REL_FILES = {
      schedules: "schedules.json",
      rag: "rag/index.json",
      hooks: "daemon/hooks_toggles.json",
      safety: "daemon/hooks_toggles.json",
      pace: "team_gate.json",
      token_mode: "toggles.json",
      services: "status.json",
      skills: "skills/"
    };
    const relName = DEFAULT_REL_FILES[subKey] || (subKey + ".json");
    const fallbackParts = [relName];
    if (statusTxt) fallbackParts.push(statusTxt);
    if (mtimeShort) fallbackParts.push(mtimeShort);
    return {
      known: true,
      text: fallbackParts.join(" · "),
      title: "Daemon store: " + relName + (mtimeRaw ? (" (synced " + mtimeRaw + ")") : "")
    };
  }

  (function wireMovableFleetTopButtons() {
    const bar = document.getElementById("fleetTopActionsBar");
    const moveBtn = document.getElementById("fleetMoveTopBtnsBtn");
    if (!bar || bar.dataset.movableWired === "1") return;
    bar.dataset.movableWired = "1";
    const ORDER_KEY = "fw.fleetTopBtnOrder";
    const DOCK_KEY = "fw.fleetTopBtnDock";
    const headRow = bar.closest(".fleet-head-row");
    const proStack = headRow ? headRow.parentElement : null;

    const applyOrder = () => {
      try {
        const saved = JSON.parse(localStorage.getItem(ORDER_KEY) || "null");
        if (Array.isArray(saved)) {
          saved.forEach((k) => {
            const el = bar.querySelector('[data-fleet-top-btn="' + k + '"]');
            if (el) bar.insertBefore(el, moveBtn);
          });
        }
      } catch (_) {}
    };
    const saveOrder = () => {
      const order = Array.from(bar.querySelectorAll("[data-fleet-top-btn]")).map((el) => el.getAttribute("data-fleet-top-btn"));
      try { localStorage.setItem(ORDER_KEY, JSON.stringify(order)); } catch (_) {}
    };
    const applyDock = () => {
      if (!proStack || !headRow) return;
      let dock = "top";
      try { dock = localStorage.getItem(DOCK_KEY) || "top"; } catch (_) {}
      if (dock === "bottom") {
        proStack.appendChild(bar);
        bar.style.marginTop = "12px";
      } else {
        headRow.appendChild(bar);
        bar.style.marginTop = "";
      }
    };
    applyOrder();
    applyDock();

    const isFullEdit = () => !!(document.body && document.body.classList.contains("fw-full-edit"));
    let dragEl = null;
    bar.querySelectorAll("[data-fleet-top-btn]").forEach((btn) => {
      btn.draggable = isFullEdit();
      btn.addEventListener("dragstart", (e) => {
        if (!isFullEdit()) { e.preventDefault(); dragEl = null; return; }
        dragEl = btn;
      });
      btn.addEventListener("dragover", (e) => {
        if (!isFullEdit()) return;
        e.preventDefault();
      });
      btn.addEventListener("drop", (e) => {
        if (!isFullEdit()) { dragEl = null; return; }
        e.preventDefault();
        if (!dragEl || dragEl === btn) return;
        const nodes = Array.from(bar.querySelectorAll("[data-fleet-top-btn]"));
        if (nodes.indexOf(dragEl) < nodes.indexOf(btn)) bar.insertBefore(dragEl, btn.nextSibling);
        else bar.insertBefore(dragEl, btn);
        saveOrder();
      });
    });
    // Touch/pen long-press swaps a button to the front (mobile has no drag-and-drop).
    // The release click is swallowed so the button's own action does not also run.
    window.__fwCreatePressHold({
      root: bar,
      holdMs: 420,
      slopPx: 10,
      pointerTypes: ["touch", "pen"],
      find: (target) => (isFullEdit() && target && typeof target.closest === "function" ? target.closest("[data-fleet-top-btn]") : null),
      onHold: (btn) => {
        if (!isFullEdit() || !bar.contains(btn)) return;
        const others = Array.from(bar.querySelectorAll("[data-fleet-top-btn]")).filter((x) => x !== btn);
        if (!others.length) return;
        const first = bar.querySelector("[data-fleet-top-btn]");
        if (first === btn) bar.insertBefore(others[0], btn);
        else bar.insertBefore(btn, first);
        saveOrder();
        if (typeof showToast === "function") showToast("Button order swapped");
      },
    });

    if (moveBtn) {
      moveBtn.addEventListener("click", () => {
        let dock = "top";
        try { dock = localStorage.getItem(DOCK_KEY) || "top"; } catch (_) {}
        const next = dock === "bottom" ? "top" : "bottom";
        try { localStorage.setItem(DOCK_KEY, next); } catch (_) {}
        applyDock();
        if (typeof showToast === "function") showToast(next === "bottom" ? "Moved buttons to bottom of Fleet" : "Moved buttons to top of Fleet");
      });
    }
  })();

  function ensureBackingFileChips() {
    document.querySelectorAll(".fw-json-mini-btn[data-json-subsystem]").forEach((btn) => {
      const subKey = btn.getAttribute("data-json-subsystem");
      if (!subKey) return;
      const parent = btn.parentElement;
      if (!parent) return;
      const existing = parent.querySelector('.fw-backing-file-info[data-backing-subsystem="' + subKey + '"]');
      if (!existing) {
        const chip = document.createElement("span");
        chip.className = "fw-backing-file-info mono";
        chip.setAttribute("data-backing-subsystem", subKey);
        chip.textContent = "path unavailable";
        parent.insertBefore(chip, btn);
      }
    });
  }

  const BACKING_INFO_MUTATION_BATCH_MS = 150;
  const BACKING_INFO_POLL_MS = 5000;
  let refreshingBackingInfo = false;
  function refreshBackingFileInfo() {
    if (refreshingBackingInfo) return;
    refreshingBackingInfo = true;
    try {
      ensureBackingFileChips();
      const ld = window.liveData || window.__fwLiveSnapshot || null;
      document.querySelectorAll(".fw-backing-file-info[data-backing-subsystem]").forEach((el) => {
        const subKey = el.getAttribute("data-backing-subsystem");
        if (!subKey) return;
        const info = resolveBackingFileInfo(subKey, ld);
        if (el.textContent !== info.text) el.textContent = info.text;
        if (el.title !== info.title) el.title = info.title;
        el.classList.toggle("is-known", info.known);
      });
    } finally {
      refreshingBackingInfo = false;
    }
  }

  // Observe dynamic renders in #tab-fleet (e.g. Schedules / Services / Skills list re-renders)
  const fleetRoot = document.getElementById("tab-fleet");
  let obsTimer = 0;
  let obsRafId = 0;
  if (fleetRoot && typeof MutationObserver === "function") {
    const mo = new MutationObserver(() => {
      if (refreshingBackingInfo || obsTimer || obsRafId) return;
      obsTimer = window.setTimeout(() => {
        obsTimer = 0;
        obsRafId = requestAnimationFrame(() => {
          obsRafId = 0;
          refreshBackingFileInfo();
        });
      }, BACKING_INFO_MUTATION_BATCH_MS);
    });
    mo.observe(fleetRoot, { childList: true, subtree: true });
  }

  // Reload Settings data that failed to load live whenever the sheet opens or the network
  // returns, and tell the iOS shell so it hides its native gear, which otherwise sits on top
  // of the sheet's Close button (web z-index cannot reach a native view).
  function reloadOfflineSettingsData() {
    if (ragEngineShown && !ragEngineLive) loadRagEngine();
    if (!loopsCatalogLive) loadLoopsCatalog();
  }
  const settingsSheetBackdrop = document.getElementById("settingsBackdrop");
  if (settingsSheetBackdrop && typeof window.MutationObserver === "function") {
    let settingsSheetOpen = settingsSheetBackdrop.classList.contains("is-open");
    new MutationObserver(() => {
      const open = settingsSheetBackdrop.classList.contains("is-open");
      if (open === settingsSheetOpen) return;
      settingsSheetOpen = open;
      if (open) reloadOfflineSettingsData();
      const nativeChrome = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.fwChrome;
      if (nativeChrome) {
        try { nativeChrome.postMessage({ settingsOpen: open }); } catch (_) { /* native shell gone */ }
      }
    }).observe(settingsSheetBackdrop, { attributes: true, attributeFilter: ["class"] });
  }
  window.addEventListener("online", reloadOfflineSettingsData);

  // Initial hydration
  loadCustomProviders();
  window.fwWhenShown(["tab-fleet", "fwEngineRagEngineGroup"], () => {
    ragEngineShown = true;
    loadRagEngine();
  });
  loadLoopsCatalog();
  window.fwWhenShown(["fwUpdaterMetaPanel", "settingsCoreBundledStatus", "coreBundledStatus"], refreshUpdaterStatus);
  refreshBackingFileInfo();
  fwVisibleInterval(() => {
    if (document.hidden) return;
    if (fleetRoot && !fleetRoot.classList.contains("is-active")) return;
    refreshBackingFileInfo();
  }, BACKING_INFO_POLL_MS);
  window.addEventListener("fw-tab-change", (ev) => {
    if (ev && ev.detail && ev.detail.tab === "fleet") refreshBackingFileInfo();
  });
})();
