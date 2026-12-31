  function fwsBuildDialog() {
    let dlg = $("fwSchedDialog");
    if (dlg) return dlg;
    dlg = document.createElement("dialog");
    dlg.id = "fwSchedDialog";
    dlg.className = "fws-dialog";
    const form = el("form", "fws-form");
    form.method = "dialog";
    form.noValidate = true;
    const head = el("div", "fws-dlg-head");
    const ttl = el("strong", "fws-dlg-title", "New Schedule");
    head.append(ttl, fwsBtn("Close", "", () => dlg.close(), "Close"));

    const name = el("input", "fws-input");
    name.type = "text"; name.maxLength = FWS.nameMax; name.required = true; name.placeholder = "e.g. Nightly repo health summary"; name.autocomplete = "off";

    const cadWrap = el("div", "fws-seg");
    cadWrap.setAttribute("role", "radiogroup");
    const cadBtns = {};
    ["interval", "cron"].forEach((c) => {
      const b = fwsBtn(c === "interval" ? "Interval" : "Cron (5-field)", "", () => setCadence(c));
      b.setAttribute("role", "radio");
      cadBtns[c] = b;
      cadWrap.appendChild(b);
    });

    const intRow = el("div", "fws-inline");
    const num = el("input", "fws-input fws-num");
    num.type = "number"; num.min = "1"; num.step = "1"; num.inputMode = "numeric"; num.value = "1";
    const unit = el("select", "fws-input");
    FWS.units.forEach(([lbl, secs]) => { const o = el("option", "", lbl); o.value = String(secs); unit.appendChild(o); });
    unit.value = "3600";
    intRow.append(el("span", "fws-label-inline", "Every"), num, unit);

    const cronRow = el("div", "fws-inline");
    const cron = el("input", "fws-input mono");
    cron.type = "text"; cron.placeholder = "min hour dom month dow  (e.g. 0 9 * * 1-5)"; cron.autocomplete = "off"; cron.spellcheck = false;
    const preset = el("select", "fws-input fws-preset");
    FWS.presets.forEach(([v, l]) => { const o = el("option", "", l); o.value = v; preset.appendChild(o); });
    preset.addEventListener("change", () => { if (preset.value) { cron.value = preset.value; preset.value = ""; schedulePreview(); } });
    cronRow.append(cron, preset);
    num.setAttribute("aria-label", "Interval amount");
    unit.setAttribute("aria-label", "Interval unit");
    cron.setAttribute("aria-label", "Cron expression (UTC)");
    preset.setAttribute("aria-label", "Cron presets");

    const preview = el("div", "fws-preview mono", "");
    const prompt = el("textarea", "fws-input fws-prompt");
    prompt.rows = 5; prompt.required = true; prompt.placeholder = "What should run on each tick?";
    const promptHint = el("span", "fws-hint mono", "");
    const provider = el("select", "fws-input");
    FWS.providers.forEach((p) => { const o = el("option", "", FWS.providerLabels[p] || p); o.value = p; provider.appendChild(o); });
    const modelSel = el("select", "fws-input");
    modelSel.setAttribute("aria-label", "Schedule model");
    function populateModels(prov, selectedModel) {
      modelSel.replaceChildren();
      const pinnedBonsai = mode.value === "console" && pinProvider.checked && prov.toLowerCase() === "bonsai";
      if (pinnedBonsai && /^qwen/i.test(selectedModel.trim())) selectedModel = "";
      const list = window.fwScheduleModels?.(prov) || new Map([["", "Auto"]]);
      list.forEach((lbl, val) => {
        if (pinnedBonsai && /^qwen/i.test(val)) return;
        const o = el("option", "", lbl);
        o.value = val;
        modelSel.appendChild(o);
      });
      if (selectedModel && !Array.from(modelSel.options).some((o) => o.value === selectedModel)) {
        const o = el("option", "", selectedModel);
        o.value = selectedModel;
        modelSel.appendChild(o);
      }
      modelSel.value = selectedModel || "";
    }
    provider.addEventListener("change", () => populateModels(provider.value, ""));
    const mode = el("select", "fws-input");
    for (const [value, label] of [["console", "Main Console"], ["delegate", "Subagent (Delegate)"], ["direct", "Direct CLI"]]) {
      const option = el("option", "", label);
      option.value = value;
      mode.appendChild(option);
    }
    const pinProvider = el("input");
    pinProvider.type = "checkbox";
    const pinWrap = el("label", "fws-check");
    pinWrap.append(pinProvider, el("span", "", "Use the schedule's provider and model"));
    let wasPinned = false;
    function syncScheduleProviders(selectedModel) {
      pinWrap.style.display = mode.value === "console" ? "" : "none";
      provider.disabled = modelSel.disabled = mode.value === "console" && !pinProvider.checked;
      for (const option of provider.options) {
        option.hidden = option.disabled = mode.value === "delegate" && ["bonsai", "ollama", "freehand"].includes(option.value.trim().toLowerCase());
        if (option.disabled && option.value === provider.value) {
          provider.value = "auto";
          selectedModel = "";
        }
      }
      populateModels(provider.value, selectedModel);
    }
    window.__fwRefreshScheduleModels = () => populateModels(provider.value, modelSel.value);
    mode.addEventListener("change", () => syncScheduleProviders(modelSel.value));
    pinProvider.addEventListener("change", () => syncScheduleProviders(modelSel.value));
    const targetThread = el("input", "fws-input");
    targetThread.placeholder = "dedicated work thread (auto)";
    targetThread.maxLength = 64;
    // Where each run goes; new schedules get their own thread so they never take over main-console.
    const route = el("select", "fws-input");
    for (const [value, label] of [["work_thread", "Dedicated Work Thread"], ["backlog", "Backlog (No AI run)"], ["thread", "Specific Thread (Legacy)"]]) {
      const option = el("option", "", label);
      option.value = value;
      route.appendChild(option);
    }
    const actions = el("select", "fws-input");
    for (const [value, label] of [["off", "Off"], ["backlog", "Materialize to Backlog"], ["review", "Queue for Review"]]) {
      actions.add(new Option(label, value));
    }
    const backlogRepo = el("input", "fws-input");
    backlogRepo.placeholder = "owner/repo";
    backlogRepo.maxLength = 256;
    const targetField = fwsField("Target Thread", targetThread);
    const repoField = fwsField("Backlog Repo", backlogRepo, el("span", "fws-hint", "Required for Backlog. For actions, set a repo to restrict the destination."));
    function syncRoute() {
      targetField.hidden = route.value !== "thread";
      actions.disabled = route.value === "backlog";
      repoField.hidden = !actions.disabled && actions.value === "off";
    }
    actions.addEventListener("change", syncRoute);
    route.addEventListener("change", syncRoute);
    const enabled = el("input");
    enabled.type = "checkbox"; enabled.checked = true;
    const enWrap = el("label", "fws-check");
    enWrap.append(enabled, el("span", "", "Enabled (runs automatically)"));

    const err = el("div", "fws-err", "");
    const foot = el("div", "fws-dlg-foot");
    const cancel = fwsBtn("Cancel", "", () => dlg.close());
    const save = el("button", "fws-btn is-accent", "Create");
    save.type = "submit";
    foot.append(cancel, save);

    const compute = globalThis.ScheduleCompute?.editor(document);
    const kept = globalThis.ScheduleState?.editor(document, fwsCall);
    form.append(head,
      fwsField("Title", name),
      fwsField("Cadence", cadWrap),
      intRow, cronRow,
      fwsField("Next 3 runs (Pacific)", preview),
      fwsField("Prompt", prompt, promptHint),
      fwsField("Provider", provider),
      fwsField("Model", modelSel),
      fwsField("Route", route),
      fwsField("Actions", actions),
      fwsField("Execution Mode", mode, el("span", "fws-hint", "Console follows the target thread's route by default.")), pinWrap, targetField, repoField,
      ...(compute ? [compute.element] : []), ...(kept ? [kept.element] : []), enWrap, err, foot);
    dlg.appendChild(form);
    document.body.appendChild(dlg);
    dlg.addEventListener("click", (ev) => { if (ev.target === dlg) dlg.close(); });

    let cadence = "interval";
    let loadedCadenceKey = null;
    function setCadence(c) {
      cadence = c;
      Object.entries(cadBtns).forEach(([k, b]) => { b.classList.toggle("is-accent", k === c); b.setAttribute("aria-checked", k === c ? "true" : "false"); });
      intRow.hidden = c !== "interval";
      cronRow.hidden = c !== "cron";
      schedulePreview();
    }
    function cadencePayload() {
      if (cadence === "cron") return { kind: "cron", expression: cron.value.trim() };
      const n = Math.floor(Number(num.value));
      return { kind: "interval", interval_secs: Number.isFinite(n) ? n * Number(unit.value) : 0 };
    }
    function cadenceSnapshotKey(c) {
      return JSON.stringify(c);
    }
    function updatePromptHint() {
      const bytes = new TextEncoder().encode(prompt.value.trim()).length;
      promptHint.textContent = bytes + " / " + FWS.promptMaxBytes + " bytes";
      promptHint.dataset.tone = bytes > FWS.promptMaxBytes ? "bad" : "";
    }
    function schedulePreview() {
      clearTimeout(FWS.previewTimer);
      FWS.previewTimer = setTimeout(runPreview, FWS.previewDebounceMs);
    }
    async function runPreview() {
      const seq = ++FWS.previewSeq;
      const body = cadencePayload();
      if (body.kind === "interval" && body.interval_secs < FWS.minEverySecs) { preview.textContent = "Interval must be at least 1 minute."; preview.dataset.tone = "bad"; return; }
      if (body.kind === "cron" && !body.expression) { preview.textContent = "Enter a 5-field cron expression."; preview.dataset.tone = ""; return; }
      preview.textContent = "…"; preview.dataset.tone = "";
      try {
        const res = await fwsCall("POST", "/preview", { cadence: body, time_zone: "America/Los_Angeles" });
        if (seq !== FWS.previewSeq) return;
        preview.replaceChildren();
        (res.occurrences || []).forEach(run => preview.appendChild(el("div", "", run.display)));
      } catch (e) {
        if (seq !== FWS.previewSeq) return;
        preview.textContent = "Invalid cadence: " + e.message;
        preview.dataset.tone = "bad";
      }
    }
    [num, unit, cron].forEach((n) => n.addEventListener("input", schedulePreview));
    unit.addEventListener("change", schedulePreview);
    prompt.addEventListener("input", updatePromptHint);

    form.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      err.textContent = "";
      const nextCadence = cadencePayload();
      const payload = { name: name.value.trim(), prompt: prompt.value.trim(), provider: provider.value, model: modelSel.value,
        execution_mode: mode.value, route: route.value,
        status: enabled.checked ? "active" : "paused" };
      if (!FWS.editing || cadenceSnapshotKey(nextCadence) !== loadedCadenceKey) {
        payload.cadence = nextCadence;
      }
      if (route.value === "thread") {
        const t = targetThread.value.trim();
        if (t && t.toLowerCase() !== "main-console") payload.target_thread_id = t;
      }
      payload.actions_mode = actions.disabled ? "off" : actions.value;
      if (!repoField.hidden) payload.backlog_repo = backlogRepo.value.trim();
      if (route.value === "backlog" && !payload.backlog_repo) { err.textContent = "Backlog repo is required."; backlogRepo.focus(); return; }
      if (route.value === "work_thread" && mode.value === "direct") { err.textContent = "A Dedicated Work Thread needs Main Console or Delegate mode."; mode.focus(); return; }
      const pinned = mode.value === "console" && pinProvider.checked;
      if (pinned && (!payload.provider || payload.provider.toLowerCase() === "auto")) {
        err.textContent = "Choose a specific provider to pin this schedule.";
        provider.focus();
        return;
      }
      if (compute && !compute.valid()) return;
      if (kept && !kept.valid()) return;
      compute?.apply(payload, !!FWS.editing);
      kept?.apply(payload);
      if (pinned || wasPinned) payload.use_schedule_provider = pinned;
      if (FWS.editing && mode.value === "console" && !pinned && !wasPinned) {
        // Another editor may have pinned this schedule since it was opened.
        delete payload.provider;
        delete payload.model;
      }
      if (!payload.name) { err.textContent = "Title is required."; name.focus(); return; }
      if (!payload.prompt) { err.textContent = "Prompt is required."; prompt.focus(); return; }
      if (new TextEncoder().encode(payload.prompt).length > FWS.promptMaxBytes) { err.textContent = "Prompt is over 8192 bytes."; prompt.focus(); return; }
      save.disabled = true;
      try {
        const editing = FWS.editing;
        if (editing) await fwsCall("PATCH", "/" + encodeURIComponent(editing), payload);
        else await fwsCall("POST", "", payload);
        dlg.close();
        fwsToast((editing ? "Saved “" : "Created “") + payload.name + "”", "ok");
        await fwsRefresh();
      } catch (e) {
        err.textContent = "Save failed: " + e.message;
      } finally {
        save.disabled = false;
      }
    });

    dlg.fwsLoad = function (s) {
      FWS.editing = s ? s.id : null;
      ttl.textContent = s ? "Edit Schedule" : "New Schedule";
      save.textContent = s ? "Save" : "Create";
      err.textContent = "";
      name.value = s ? String(s.name || "") : "";
      prompt.value = s ? String(s.prompt || "") : "";
      for (let i = provider.options.length - 1; i >= 0; i--) {
        const o = provider.options[i];
        if (o?.dataset?.customProvider === "1") {
          o.remove ? o.remove() : provider.options.splice(i, 1);
        }
      }
      const rawProv = s && typeof s.provider === "string" ? s.provider.trim() : "";
      if (rawProv && !FWS.providers.includes(rawProv)) {
        const o = el("option", "", rawProv);
        o.value = rawProv; o.dataset.customProvider = "1"; provider.appendChild(o);
      }
      provider.value = rawProv || "auto";
      mode.value = s?.execution_mode || "console";
      compute?.load(s?.compute);
      kept?.load(s);
      wasPinned = s?.use_schedule_provider === true;
      pinProvider.checked = wasPinned;
      syncScheduleProviders(s && s.model ? String(s.model) : "");
      targetThread.value = (s?.target_thread_id && String(s.target_thread_id).toLowerCase() !== "main-console") ? s.target_thread_id : "";
      route.value = s ? (s.route || "thread") : "work_thread";
      actions.value = s?.actions_mode || "off";
      backlogRepo.value = s?.backlog_repo || "";
      syncRoute();
      enabled.checked = s ? fwsEnabled(s) : true;
      cron.value = s?.cadence?.expression || s?.cron || "0 9 * * *";
      const secs = Number(s?.cadence?.interval_secs || s?.every_secs) || 3600;
      const best = FWS.units.slice().reverse().find(([, u]) => secs % u === 0) || FWS.units[0];
      unit.value = String(best[1]);
      num.value = String(Math.max(1, Math.round(secs / best[1])));
      updatePromptHint();
      setCadence((s?.cadence?.kind || s?.cadence) === "cron" ? "cron" : "interval");
      loadedCadenceKey = s ? cadenceSnapshotKey(cadencePayload()) : null;
    };
    return dlg;
  }
  function fwsShowDialog(s) {
    const dlg = fwsBuildDialog();
    dlg.fwsLoad(s);
    try { dlg.showModal(); } catch (_) { dlg.open = true; }
    const first = dlg.querySelector(".fws-input");
    if (first) setTimeout(() => first.focus(), 30);
  }
  // Live rows carry no prompt or monitor. Load the full record, or the editor opens blank.
  function fwsOpenDialog(s) {
    const seq = fwsOpenDialog.seq = (fwsOpenDialog.seq || 0) + 1;
    if (!s?.id || FWX_W4_DEMO) return fwsShowDialog(s || null);
    return fwsCall("GET", "/" + encodeURIComponent(s.id)).then(({ schedule }) => {
      if (seq !== fwsOpenDialog.seq) return;
      if (typeof schedule?.prompt !== "string") throw new Error("the schedule details are incomplete");
      fwsShowDialog(schedule);
    }).catch((err) => {
      if (seq === fwsOpenDialog.seq) fwsToast("Couldn't open the schedule: " + err.message, "bad");
    });
  }
  function initSched() {
    const fleet = $("tab-fleet");
    if (!fleet || $("fwW4Sched")) return;
    const card = el("div", "fw4-sched-card stack");
    card.id = "fwW4Sched";
    const head = el("div", "panel-head");
    const hw = el("div");
    hw.append(el("h2", "display-head fw4-h2", "Scheduled Tasks"), el("p", "section-sub", "FW-native recurring prompts you can create, edit, pause, run and delete, plus read-only T3 Code schedules."));
    const schedHeadRight = el("div", "fw-head-right");
    const schedJsonBtn = el("button", "mini-btn fw-json-mini-btn", "JSON");
    schedJsonBtn.type = "button";
    schedJsonBtn.setAttribute("data-json-subsystem", "schedules");
    schedJsonBtn.title = "View Schedules JSON";
    const schedCustomAddBtn = el("button", "mini-btn is-accent fw-cfg-add-btn", "+ New Custom Schedule");
    schedCustomAddBtn.type = "button";
    schedCustomAddBtn.id = "fwAddCustomScheduleBtn";
    schedCustomAddBtn.setAttribute("data-custom-config-add", "schedules");
    schedCustomAddBtn.title = "Create a custom schedule";
    schedHeadRight.append(schedJsonBtn, schedCustomAddBtn);
    head.append(hw, schedHeadRight);
    // FW-native schedules (interactive)
    const fwsSec = el("div", "fws-section");
    const fwsHead = el("div", "panel-head");
    const fwsHw = el("div");
    fwsHw.append(el("h3", "fws-h3", "FW Native Schedules"), el("p", "section-sub", "Schedules run in Main Console by default."));
    const fwsActs = el("div", "fws-head-actions");
    const fwsTag = el("span", "tag mono fws-tag", "loading…");
    fwsActs.append(fwsTag, fwsBtn("+ New Schedule", "is-accent", () => fwsOpenDialog(null), "Create a new FW schedule"));
    fwsHead.append(fwsHw, fwsActs);
    const fwsMsg = el("div", "fws-msg");
    fwsMsg.setAttribute("role", "status");
    fwsMsg.setAttribute("aria-live", "polite");
    fwsSec.append(fwsHead, fwsMsg, el("div", "stack fws-list"));
    // T3 Code schedules (read-only: the daemon exposes no write route)
    const t3Sec = el("div", "fws-t3-section");
    const t3Head = el("div", "panel-head");
    const t3Hw = el("div");
    t3Hw.append(el("h3", "fws-h3", "T3 Code Schedules"), el("p", "section-sub", "Recurring T3 agent tasks, shown read-only. Edit, pause or delete them in T3 Code."));
    const tag = el("span", "tag mono fw4-sched-tag", "loading…");
    t3Head.append(t3Hw, tag);
    const list = el("div", "stack fw4-sched-list");
    const t3Msg = el("div", "t3s-msg");
    t3Msg.setAttribute("role", "status");
    t3Msg.setAttribute("aria-live", "polite");
    t3Sec.append(t3Head, t3Msg, list);
    const customSchedSection = el("div", "fw-custom-cfg-section");
    customSchedSection.setAttribute("data-custom-config-list", "schedules");
    card.append(head, customSchedSection, fwsSec, t3Sec);
    const anchor = $("fleet-schedules");
    if (anchor) {
      card.style.marginTop = "14px";
      anchor.appendChild(card);
    } else {
      fleet.appendChild(card);
    }
    if (typeof window.__fwRenderCustomConfigs === "function") {
      try { window.__fwRenderCustomConfigs("schedules"); } catch (_) {}
    }
    if (FWX_W4_DEMO) renderSched(DEMO_TASKS);
    if (!FWX_W4_DEMO) fwsRefresh();
  }

  /* Live data: active-agent badge + scheduled tasks */
  function onLive(data) {
    if (!data || typeof data !== "object") return;
    if (data.scheduled_tasks && typeof data.scheduled_tasks === "object") renderSched(data.scheduled_tasks);
    else if (FWX_W4_DEMO) renderSched(DEMO_TASKS);
    if (data.fw_schedules && typeof data.fw_schedules === "object") renderFws(data.fw_schedules);
  }
  function hookLive() {
    const ux5 = window.fwUx5;
    if (!ux5 || ux5.__w4) return;
    ux5.__w4 = true;
    const orig = ux5.onLive;
    ux5.onLive = function (data) { try { if (typeof orig === "function") orig.call(ux5, data); } finally { safe(() => onLive(data), "live"); } };
  }

  function boot() {
    [["miro", initMiro], ["viz", initVisualizerLock], ["settings", initSettings], ["safety", initSafety], ["pacing", initPacing], ["install", initInstall], ["sched", initSched], ["live", hookLive]]
      .forEach(([n, fn]) => safe(fn, n));
    [800, 2500, 6000].forEach((ms) => setTimeout(() => [["miro", initMiro], ["safety", initSafety], ["move", moveGroups], ["install", initInstall], ["pacing", initPacing], [
      "sched", initSched], ["live", hookLive]].forEach(([n, fn]) => safe(fn, n)), ms));
    window.fwUxW4 = { demo: FWX_W4_DEMO, renderSched, renderFws, openFwSchedule: fwsOpenDialog };
  }
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", boot); else boot();
})();
