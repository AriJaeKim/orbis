  async function deleteOrResetLoopFromEditor() {
    const item = activeEditingLoop;
    if (!item || loopEditDeleteBtn?.disabled) return;
    const loopId = item.id;
    const label = item.name || loopId;
    if (item.isCustom && item.schedule_id) {
      const id = item.schedule_id;
      if (!isScheduleBackedId(id)) {
        setStatus(loopEditStatusBanner, "Invalid schedule ID. Refresh before deleting.", "is-err");
        return;
      }
      if (!ScheduleRun.confirmDelete(label)) return;
      if (loopEditDeleteBtn) loopEditDeleteBtn.disabled = true;
      try {
        const res = await apiJson(scheduleItemUrl(id), { method: "DELETE" });
        if (!res.ok || res.data?.deleted !== true || res.data.id !== id) {
          const detail = res.ok ? "Daemon did not confirm deletion" : formatLoopApiError(res);
          setStatus(loopEditStatusBanner, "Delete failed: " + detail, "is-err");
          toast("Delete failed: " + detail);
          return;
        }
        delete nativeSchedulesById[id];
        delete nativeSchedulesById[loopId];
      } finally {
        if (loopEditDeleteBtn) loopEditDeleteBtn.disabled = false;
      }
    }
    const store = readLoopOverrides();
    if (item.isCustom) {
      delete loopsLiveMap[loopId];
      catalogImprovement = catalogImprovement.filter(loop => loop.id !== loopId);
      catalogAutopilot = catalogAutopilot.filter(loop => loop.id !== loopId);
      delete store.custom[loopId];
      delete store.overrides[loopId];
      if (!writeLoopOverrides(store)) {
        const msg = item.schedule_id
          ? "Schedule deleted from the daemon, but this browser could not remove its saved loop."
          : "Could not remove the loop from this browser's storage.";
        renderAllLoops();
        setStatus(loopEditStatusBanner, msg, "is-warn");
        setBothLoopBanners(msg, "is-warn");
        toast(msg);
        return;
      }
      setBothLoopBanners("Removed custom loop \"" + label + "\".", "is-ok");
      toast("Deleted custom loop");
    } else {
      delete store.overrides[loopId];
      writeLoopOverrides(store);
      setBothLoopBanners("Reset local override for \"" + label + "\" to catalog defaults.", "is-ok");
      toast("Reset loop override");
    }
    renderAllLoops();
    if (activeEditingLoop === item) closeLoopEditor();
  }

  function loopStateControl(item) {
    if (typeof item.enabled !== "boolean") {
      const label = document.createElement("span");
      label.className = "tag mono";
      label.textContent = "Unknown";
      return label;
    }
    const sw = document.createElement("button");
    sw.type = "button";
    sw.className = "hw-toggle";
    sw.setAttribute("role", "switch");
    sw.setAttribute("aria-checked", item.enabled === true ? "true" : "false");
    sw.setAttribute("aria-label", "Toggle " + item.name);
    sw.setAttribute("data-loop-id", item.id);
    sw.addEventListener("click", () => {
      const next = item.enabled !== true;
      sw.setAttribute("aria-checked", next ? "true" : "false");
      sw.disabled = true;
      toggleLoop(item.id, next).catch(() => renderAllLoops());
    });

    return sw;
  }

  function buildLoopCard(item) {
    const card = document.createElement("div");
    card.className = "fw-loop-card" + (item.enabled === true ? " is-enabled" : "");
    card.setAttribute("data-loop-card-id", item.id);
    const main = document.createElement("div");
    main.className = "fw-loop-main";

    const name = document.createElement("div");
    name.className = "fw-loop-name";
    name.textContent = item.name;
    const desc = document.createElement("div");
    desc.className = "fw-loop-desc";
    desc.textContent = item.desc;

    const pills = document.createElement("div");
    pills.className = "fw-loop-pills";
    const cad = document.createElement("span");
    cad.className = "tag mono";
    cad.textContent = item.cadence || "—";
    const prov = document.createElement("span");
    prov.className = "tag accent mono";
    prov.textContent = providerDisplayLabel(item.provider);
    pills.append(cad, prov);
    if (item.enabled === true && item.runs === false) {
      const idle = document.createElement("span"); idle.className = "tag mono amber"; idle.textContent = "Not running · " + String(item.whyOff || "inactive").replace(/_/g, " "); pills.append(idle);
    }
    if (item.id === CALIBRATION_LOOP_ID) {
      const measurement = document.createElement("span");
      measurement.className = "tag mono";
      measurement.textContent = calibrationStatus?.measured_at
        ? (calibrationStatus.fresh ? "Fresh" : "Stale") + " · " + new Date(calibrationStatus.measured_at).toLocaleString()
        : "Last measured · unknown";
      pills.appendChild(measurement);
    }

    if (isScheduleBackedId(item.schedule_id)) {
      const schedTag = document.createElement("span");
      schedTag.className = "tag ok mono";
      schedTag.textContent = item.schedule_id;
      pills.appendChild(schedTag);
    }
    if (item.isCustom) {
      const custTag = document.createElement("span");
      custTag.className = "tag accent mono";
      custTag.textContent = "Custom";
      pills.appendChild(custTag);
    } else if (item.pendingSync) {
      const ovTag = document.createElement("span");
      ovTag.className = "tag amber mono";
      ovTag.textContent = "Local";
      pills.appendChild(ovTag);
    }

    main.append(name, desc, pills);

    const actions = document.createElement("div");
    actions.className = "fw-loop-card-actions";

    const editBtn = document.createElement("button");
    editBtn.type = "button";
    editBtn.className = "mini-btn fw-loop-edit-btn";
    editBtn.textContent = "Edit";
    editBtn.setAttribute("data-loop-edit-id", item.id);
    editBtn.setAttribute("aria-label", "Edit " + item.name);
    editBtn.addEventListener("click", () => openLoopEditor(item));

    actions.append(editBtn, loopStateControl(item));
    card.append(main, actions);
    return card;
  }

  function buildLoopMiniRow(item) {
    const row = document.createElement("div");
    row.className = "fw-loop-mini-row";
    row.setAttribute("data-loop-mini-id", item.id);
    const meta = document.createElement("div");
    meta.className = "fw-loop-mini-meta";
    const title = document.createElement("div");
    title.className = "fw-loop-mini-title";
    title.textContent = item.name;
    const sub = document.createElement("div");
    sub.className = "fw-loop-mini-sub mono";
    sub.textContent = (item.cadence || "—") + " · " + providerDisplayLabel(item.provider)
      + (item.isCustom ? " · Custom" : (item.pendingSync ? " · Local" : "")) + (item.enabled === true && item.runs === false ? " · not running" : "");
    meta.append(title, sub);

    const actions = document.createElement("div");
    actions.className = "fw-loop-mini-actions";

    const editBtn = document.createElement("button");
    editBtn.type = "button";
    editBtn.className = "mini-btn fw-loop-edit-btn";
    editBtn.textContent = "Edit";
    editBtn.setAttribute("data-loop-edit-id", item.id);
    editBtn.setAttribute("aria-label", "Edit " + item.name);
    editBtn.addEventListener("click", () => openLoopEditor(item));

    actions.append(editBtn, loopStateControl(item));
    row.append(meta, actions);
    return row;
  }

  function renderAllLoops() {
    const merged = resolveMergedLoops();
    const impItems = merged.improvement;
    const autoItems = merged.autopilot;

    if (impGrid) {
      impGrid.replaceChildren();
      impItems.forEach((it) => impGrid.appendChild(buildLoopCard(it)));
    }
    if (autoGrid) {
      autoGrid.replaceChildren();
      autoItems.forEach((it) => autoGrid.appendChild(buildLoopCard(it)));
    }
    if (engImpList) {
      engImpList.replaceChildren();
      impItems.forEach((it) => engImpList.appendChild(buildLoopMiniRow(it)));
    }
    if (engAutoList) {
      engAutoList.replaceChildren();
      autoItems.forEach((it) => engAutoList.appendChild(buildLoopMiniRow(it)));
    }

    if (impCountTag) impCountTag.textContent = impItems.length + (impItems.length === 1 ? " loop" : " loops");
    if (autoCountTag) autoCountTag.textContent = autoItems.length + (autoItems.length === 1 ? " loop" : " loops");

    const allItems = impItems.concat(autoItems);
    const total = allItems.length;
    const activeCount = loopsNotRunning() ? 0 : allItems.filter((x) => x.enabled === true && x.runs !== false).length;
    const hasLocalState = allItems.some((x) => x.enabled !== null);
    const idleSched = loopsBackendAvailable && loopsNotRunning(), badgeOk = loopsBackendAvailable && !idleSched;
    const badgeTxt = ((loopsBackendAvailable || hasLocalState) ? (activeCount + "/" + total + " active") : (total + " editable"))
      + (idleSched ? " · scheduler " + String(loopsScheduler.mode).replace(/_/g, " ") : "");
    if (loopsStatusTag) { loopsStatusTag.textContent = badgeTxt; loopsStatusTag.className = "tag mono" + (badgeOk ? " ok" : (hasLocalState || idleSched ? " accent" : "")); }
    if (engLoopsTag) { engLoopsTag.textContent = badgeTxt; engLoopsTag.className = "tag mono" + (badgeOk ? " ok" : (hasLocalState || idleSched ? " accent" : "")); }
    if (loopsLed) loopsLed.className = "led " + (badgeOk ? "ok" : "accent");
  }

  var loopsCatalogLive = false;
  var loopsCatalogLoad = null;
  function loadLoopsCatalog() {
    if (!loopsCatalogLoad) loopsCatalogLoad = fetchLoopsCatalog().finally(() => { loopsCatalogLoad = null; });
    return loopsCatalogLoad;
  }

  async function fetchLoopsCatalog() {
    const [res, schedRes] = await Promise.all([
      apiJsonLive("/v1/loops/catalog"),
      apiJsonLive("/v1/schedules")
    ]);
    loopsCatalogLive = !!res.ok;
    calibrationStatus = res.ok ? res.data?.calibration : null;

    nativeSchedulesById = {};
    if (schedRes.ok && schedRes.data) {
      const sList = Array.isArray(schedRes.data.items)
        ? schedRes.data.items
        : (Array.isArray(schedRes.data.schedules) ? schedRes.data.schedules : (Array.isArray(schedRes.data) ? schedRes.data : []));
      sList.forEach((s) => {
        if (!s || typeof s !== "object") return;
        const sid = String(s.id || s.schedule_id || "").trim();
        if (sid) nativeSchedulesById[sid] = s;
        if (s.loop_id) nativeSchedulesById[String(s.loop_id)] = Object.assign({ id: sid }, s);
      });
    }

    loopsScheduler = (res.ok && res.data && res.data.scheduler) || null;
    if (res.ok && res.data && typeof res.data === "object") {
      loopsBackendAvailable = true;
      loopsLiveMap = {};
      const groups = (res.data.groups && typeof res.data.groups === "object") ? res.data.groups : {};
      const imp = Array.isArray(groups.improvement) ? groups.improvement
        : (Array.isArray(res.data.improvement) ? res.data.improvement
          : (Array.isArray(res.data.improvement_loops) ? res.data.improvement_loops : []));
      const auto = Array.isArray(groups.autopilot) ? groups.autopilot
        : (Array.isArray(res.data.autopilot) ? res.data.autopilot
          : (Array.isArray(res.data.autopilot_loops) ? res.data.autopilot_loops : []));
      const flat = Array.isArray(res.data.loops) ? res.data.loops : [];
      imp.concat(auto, flat).forEach((item) => {
        if (item && item.id) loopsLiveMap[String(item.id)] = item;
      });
      catalogImprovement = imp.length ? imp : flat.filter((x) => x && x.category === LOOP_CAT_IMPROVEMENT);
      catalogAutopilot = auto.length ? auto : flat.filter((x) => x && x.category === LOOP_CAT_AUTOPILOT);
      // Prune legacy ghost localStorage overrides from pre-fix mismatched IDs
      const store = readLoopOverrides();
      let pruned = false;
      LEGACY_GHOST_LOOP_IDS.forEach((gid) => {
        if (store.overrides[gid]) { delete store.overrides[gid]; pruned = true; }
        if (store.custom[gid]) { delete store.custom[gid]; pruned = true; }
      });
      if (pruned) writeLoopOverrides(store);
      if (loopsNotRunning()) setBothLoopBanners("Loops are saved but NOT running: scheduler is " + loopsScheduler.mode + ". " + (loopsScheduler.reason || ""), "is-warn");
      else setBothLoopBanners("Synced live loop catalog from /v1/loops/catalog.", "is-ok");
    } else {
      loopsBackendAvailable = false;
      catalogImprovement = [];
      catalogAutopilot = [];
      const msg = isWaveBUnavailableStatus(res.status)
        ? "All loops editable locally · daemon endpoint /v1/loops/catalog unavailable (HTTP " + res.status + ")."
        : ("Loop catalog offline (HTTP " + (res.status || "offline") + ") · local edits enabled.");
      setBothLoopBanners(msg, "is-warn");
    }
    renderAllLoops();
  }

  // Wire Loop Editor controls
  if (addCustomLoopBtn) addCustomLoopBtn.addEventListener("click", () => openLoopEditor(null));
  if (engAddCustomLoopBtn) engAddCustomLoopBtn.addEventListener("click", () => openLoopEditor(null));
  if (loopEditCloseBtn) loopEditCloseBtn.addEventListener("click", closeLoopEditor);
  if (loopEditCancelBtn) loopEditCancelBtn.addEventListener("click", closeLoopEditor);
  if (loopEditDlg) {
    loopEditDlg.addEventListener("click", (ev) => {
      if (ev.target === loopEditDlg) closeLoopEditor();
    });
  }
  if (loopEditCadencePreset && loopEditCadence) {
    loopEditCadencePreset.addEventListener("change", () => {
      if (loopEditCadencePreset.value && loopEditCadencePreset.value !== "custom") {
        loopEditCadence.value = loopEditCadencePreset.value;
      } else {
        loopEditCadence.focus();
      }
    });
    loopEditCadence.addEventListener("input", () => {
      loopEditCadencePreset.value = matchCadencePreset(loopEditCadence.value);
    });
  }
  if (loopEditPrompt) {
    loopEditPrompt.addEventListener("input", updateLoopPromptMeta);
  }
  if (loopEditStatusToggle) {
    loopEditStatusToggle.addEventListener("click", () => {
      const next = loopEditStatusToggle.getAttribute("aria-checked") !== "true";
      updateLoopEditStatusUi(next);
    });
  }
  if (loopEditForm) {
    loopEditForm.addEventListener("submit", (ev) => {
      ev.preventDefault();
      saveLoopFromEditor();
    });
  }
  if (loopEditRunNowBtn) {
    loopEditRunNowBtn.addEventListener("click", runLoopNowFromEditor);
  }
  if (loopEditDeleteBtn) {
    loopEditDeleteBtn.addEventListener("click", deleteOrResetLoopFromEditor);
  }

  if (loopsRefreshBtn) loopsRefreshBtn.addEventListener("click", loadLoopsCatalog);
  if (engLoopsOpenFleetBtn) {
    engLoopsOpenFleetBtn.addEventListener("click", () => {
      const closeBtn = document.getElementById("closeSettingsBtn");
      if (closeBtn) closeBtn.click();
      const fleetTab = document.querySelector(".desktop-nav [data-tab='fleet'], .bottom-nav [data-tab='fleet']");
      if (fleetTab) fleetTab.click();
      const loopsSub = document.querySelector("[data-fleet-sub='loops']");
      if (loopsSub) loopsSub.click();
    });
  }

  // ═══════════════════════════════════════════════════════════════
  // WAVE C: GitHub Repo Auto-Updater + 1-Button Complete Removal
  // ═══════════════════════════════════════════════════════════════
  const checkUpdBtn = document.getElementById("fwCheckUpdatesBtn");
  const connStatus = document.getElementById("fwAppConnStatus");
  const updCurrentTag = document.getElementById("fwUpdaterCurrentTag");
  const updLatestTag = document.getElementById("fwUpdaterLatestTag");
  const updShaTag = document.getElementById("fwUpdaterShaTag");
  const updRollbackTag = document.getElementById("fwUpdaterRollbackTag");
  const updStateTag = document.getElementById("fwUpdaterStateTag");
  const removeUpdBtn = document.getElementById("fwRemoveUpdaterBtn");
  const restoreUpdBtn = document.getElementById("fwRestoreUpdaterBtn");
  const removeConfirmBox = document.getElementById("fwUpdaterRemoveConfirm");
  const confirmRemoveBtn = document.getElementById("fwConfirmRemoveUpdaterBtn");
  const cancelRemoveBtn = document.getElementById("fwCancelRemoveUpdaterBtn");
  const currentOrigin = (window.location && window.location.origin) ? window.location.origin : "";

  const fmtVer = (v) => { const s = String(v || "").trim(); return s ? "v" + s.replace(/^[vV]/, "") : null; };
  const normVer = (v) => String(v || "").trim().replace(/^[vV]/, "");
  const updErr = (res) => {
    const e = res?.data?.error;
    return (e && typeof e === "object" ? (e.message || e.code) : e) ||
      res?.data?.detail || res?.error || (res?.status ? "HTTP " + res.status : "unreachable");
  };
  function syncCoreVersion(ver) {
    const v = fmtVer(ver);
    if (!v) return;
    if (updCurrentTag) updCurrentTag.textContent = v;
    ["settingsCoreBundledStatus", "coreBundledStatus"].forEach((id) => {
      const el = document.getElementById(id);
      if (el) el.textContent = "Bundled Rust Core (fw-core " + v + ") · Local IPC unverified · Cloud relay unknown";
    });
  }
  function applyUpdaterState(d) {
    if (!d || typeof d !== "object") return;
    const cur = fmtVer(d.current_tag || d.current_version || d.current), latest = fmtVer(d.latest_tag || d.latest_version || d.latest_release || d.release_tag);
    const sha = d.sha256 || null;
    const shaStatus = d.sha256_status || (d.sha256_verified === true ? "Verified" : (d.sha256_verified === false ? "Mismatch" : (sha ? String(sha).slice(0, 12) + "…" : null)));
    const rollback = d.rollback_sha || d.previous_sha || d.rollback_binary_sha256 || null, removed = Boolean(d.removed === true || d.state === "removed" || d.enabled === false);
    if (cur) syncCoreVersion(cur);
    if (updLatestTag) {
      const hasUpdate = typeof d.update_available === "boolean" ? d.update_available : Boolean(latest && cur && normVer(latest) !== normVer(cur));
      updLatestTag.textContent = latest || "—"; updLatestTag.className = "tag mono" + (latest ? (hasUpdate ? " accent" : " ok") : "");
    }
    if (updShaTag) { updShaTag.textContent = shaStatus ? String(shaStatus) : "—"; updShaTag.className = "tag mono" + (shaStatus === "Verified" ? " ok" : (shaStatus === "Mismatch" ? " amber" : "")); }
    if (updRollbackTag) { updRollbackTag.textContent = rollback ? String(rollback).slice(0, 12) : "—"; updRollbackTag.title = rollback ? String(rollback) : ""; }
    if (updStateTag) { updStateTag.textContent = removed ? "Removed (0 bg calls)" : "Active"; updStateTag.className = "tag mono " + (removed ? "amber" : "ok"); }
    if (removeUpdBtn) removeUpdBtn.hidden = removed;
    if (restoreUpdBtn) restoreUpdBtn.hidden = !removed;
    if (removed && removeConfirmBox) removeConfirmBox.hidden = true;
    return shaStatus;
  }
  async function refreshUpdaterStatus() {
    const res = await apiJson("/v1/updater/status");
    let hasVer = false;
    if (res.ok && res.data && typeof res.data === "object") { applyUpdaterState(res.data); hasVer = Boolean(res.data.current_tag || res.data.current_version || res.data.current); }
    else if (updStateTag) updStateTag.textContent = "—";
    if (!hasVer) {
      const { V1_ROUTES } = await import("/assets/generated/v1-routes.js");
      const h = await apiJson(V1_ROUTES.getHealth);
      if (h.ok && h.data?.version) syncCoreVersion(h.data.version);
    }
  }
  if (checkUpdBtn) {
    checkUpdBtn.addEventListener("click", async () => {
      checkUpdBtn.disabled = true;
      if (connStatus) connStatus.textContent = "Checking GitHub releases via POST /v1/updater/check…";
      try {
        const v1 = await apiJson("/v1/updater/check", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({}) });
        if (v1.ok && v1.data && typeof v1.data === "object") {
          const shaStatus = applyUpdaterState(v1.data);
          const cur = fmtVer(v1.data.current_tag || v1.data.current_version) || (updCurrentTag && updCurrentTag.textContent !== "—" ? updCurrentTag.textContent : "unknown");
          const lat = fmtVer(v1.data.latest_tag || v1.data.latest_version);
          const matches = lat && normVer(cur) === normVer(lat);
          const hasUpdate = v1.data.update_available === true;
          const message = !lat ? "Current " + cur + " · No GitHub release found"
            : hasUpdate ? "Update available: " + cur + " → " + lat
            : matches ? "Current " + cur + " matches GitHub release " + lat
            : "Current " + cur + " · GitHub release " + lat + (v1.data.update_available === false ? " · No update available" : "");
          if (connStatus) connStatus.textContent = message + (lat && shaStatus ? " · SHA256: " + shaStatus : "");
          toast(message);
          return;
        }
        if (v1.status === 404 || v1.status === 501) {
          const mf = await apiJson("/download/fleet-watch.json");
          if (mf.ok && mf.data && mf.data.version) {
            const ver = String(mf.data.version), apk = String(mf.data.apk || "fleet-watch.apk");
            if (updLatestTag) updLatestTag.textContent = "APK v" + ver;
            if (updShaTag) updShaTag.textContent = mf.data.sha256 ? String(mf.data.sha256).slice(0, 12) + "…" : "—";
            if (connStatus) {
              const link = document.createElement("a"); link.href = "/download/" + encodeURIComponent(apk); link.textContent = "Install / Download"; link.style.color = "var(--gem-accent, #8ab4f8)";
              connStatus.replaceChildren(document.createTextNode("APK manifest v" + ver + " (" + apk + ") · "), link);
            }
            toast("Latest APK manifest: v" + ver);
            return;
          }
        }
        const reason = updErr(v1);
        if (connStatus) connStatus.textContent = "Update check failed (" + reason + ") on " + (currentOrigin || "this host");
        toast("Update check failed: " + reason);
      } finally { checkUpdBtn.disabled = false; }
    });
  }
  if (removeUpdBtn && removeConfirmBox) removeUpdBtn.addEventListener("click", () => { removeConfirmBox.hidden = false; });
  if (cancelRemoveBtn && removeConfirmBox) cancelRemoveBtn.addEventListener("click", () => { removeConfirmBox.hidden = true; });
