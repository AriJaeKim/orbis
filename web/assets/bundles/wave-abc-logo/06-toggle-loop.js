  async function toggleLoop(loopId, nextEnabled) {
    const existing = findLoopById(loopId);
    const label = (existing && existing.name) || loopId;
    const schedId = existing && existing.schedule_id ? existing.schedule_id : "";
    setBothLoopBanners("Updating loop \"" + label + "\"…", "");

    let res;
    if (isScheduleBackedId(schedId)) {
      res = await apiJson("/v1/schedules/" + encodeURIComponent(schedId), {
        method: "PATCH",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ status: nextEnabled ? "active" : "paused" })
      });
    } else {
      res = await apiJson("/v1/loops/toggle", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ id: loopId, enabled: Boolean(nextEnabled) })
      });
    }

    const store = readLoopOverrides();
    if (res.ok) {
      loopsBackendAvailable = true;
      const updatedFromDaemon = (res.data && res.data.loop && typeof res.data.loop === "object") ? res.data.loop : null;
      const mergedLive = Object.assign(
        {},
        loopsLiveMap[loopId] || { id: loopId },
        updatedFromDaemon || {},
        { enabled: Boolean(nextEnabled) }
      );
      loopsLiveMap[loopId] = mergedLive;
      const syncList = (arr) => {
        for (let i = 0; i < arr.length; i++) {
          if (arr[i] && String(arr[i].id) === String(loopId)) {
            arr[i] = Object.assign({}, arr[i], mergedLive);
          }
        }
      };
      syncList(catalogImprovement);
      syncList(catalogAutopilot);
      if (isScheduleBackedId(schedId) && nativeSchedulesById[schedId]) {
        nativeSchedulesById[schedId] = Object.assign({}, nativeSchedulesById[schedId], {
          enabled: Boolean(nextEnabled),
          status: nextEnabled ? "active" : "paused"
        });
      }
      const cached = store.overrides[loopId] || store.custom[loopId];
      if (cached) {
        cached.pending_fields = pendingLoopFields(cached).filter(key => key !== "enabled");
        cached.pending_sync = cached.pending_fields.length > 0;
        cached.enabled = Boolean(nextEnabled);
        writeLoopOverrides(store);
      }
      const dres = res.data && typeof res.data === "object" ? res.data : {};
      if (dres.scheduler && typeof dres.scheduler === "object") loopsScheduler = dres.scheduler;
      const eff = [updatedFromDaemon, dres].find((o) => o && typeof o.effective_active === "boolean");
      const idle = nextEnabled && ((eff && eff.effective_active === false) || loopsNotRunning()), saved = "Saved to daemon · \"" + label + "\" ";
      const sc = loopsScheduler || {}, why = String((eff && eff.inactive_reason) || sc.reason || sc.mode || "inactive");
      setBothLoopBanners(idle ? saved + "enabled but NOT running (" + why.replace(/_/g, " ") + ")." : saved + (nextEnabled ? "active" : "paused") + ".", idle ? "is-warn" : "is-ok");
      toast("Saved to daemon: " + label);
      renderAllLoops();
      return;
    }

    if (isWaveBUnavailableStatus(res.status) || res.status === 0 || res.status === LOOP_HTTP_UNAUTHORIZED || res.status === LOOP_HTTP_FORBIDDEN) {
      const targetBucket = (existing && existing.isCustom) ? store.custom : store.overrides;
      targetBucket[loopId] = Object.assign({}, targetBucket[loopId] || {}, {
        id: loopId,
        enabled: Boolean(nextEnabled),
        pending_sync: true,
        pending_fields: [...new Set([...pendingLoopFields(targetBucket[loopId]), "enabled"])],
        updated_at: new Date().toISOString()
      });
      writeLoopOverrides(store);
      setBothLoopBanners("Saved locally — daemon unreachable (\"" + label + "\" " + (nextEnabled ? "active" : "paused") + ").", "is-warn");
      toast("Saved locally (daemon unreachable)");
      renderAllLoops();
      return;
    }

    const detail = formatLoopApiError(res);
    setBothLoopBanners("Toggle failed for " + label + ": " + detail, "is-err");
    renderAllLoops();
  }

  function toDaemonScheduleCategory(category) {
    return normalizeLoopCategory(category, LOOP_CAT_IMPROVEMENT) === LOOP_CAT_AUTOPILOT
      ? "autopilot"
      : "custom";
  }

  function buildDaemonCreateSchedulePayload(opts) {
    const parsedCadence = parseCadencePayload(opts.cadenceRaw);
    const payload = {
      name: opts.name,
      prompt: opts.prompt,
      cadence: parsedCadence.cadenceObj,
      category: toDaemonScheduleCategory(opts.category),
      status: opts.enabled ? "active" : "paused"
    };
    if (opts.provider) payload.provider = opts.provider;
    return { payload, parsedCadence };
  }

  function buildDaemonPatchSchedulePayload(opts) {
    const result = buildDaemonCreateSchedulePayload(opts);
    result.payload.provider = opts.provider;
    loopCompute?.apply(result.payload, true);
    return result;
  }

  function extractScheduleIdFromResponse(data) {
    if (!data || typeof data !== "object") return "";
    return String(
      (data.schedule && data.schedule.id)
      || data.schedule_id
      || data.id
      || ""
    ).trim();
  }

  async function saveLoopFromEditor() {
    const name = String(loopEditName && loopEditName.value || "").trim();
    const category = normalizeLoopCategory(loopEditCategory && loopEditCategory.value, LOOP_CAT_IMPROVEMENT);
    const cadenceRaw = String(loopEditCadence && loopEditCadence.value || "").trim() || "hourly";
    const provider = normalizeProviderValue(loopEditProvider && loopEditProvider.value);
    const prompt = String(loopEditPrompt && loopEditPrompt.value || "").trim();
    const enabled = loopEditStatusToggle?.hidden ? undefined :
      loopEditStatusToggle?.getAttribute("aria-checked") === "true";

    if (!name) {
      setStatus(loopEditStatusBanner, "Loop Name / Title is required.", "is-err");
      if (loopEditName) loopEditName.focus();
      return;
    }
    if (name.length > LOOP_NAME_MAX_LEN) {
      setStatus(loopEditStatusBanner, "Loop Name must be " + LOOP_NAME_MAX_LEN + " characters or fewer.", "is-err");
      if (loopEditName) loopEditName.focus();
      return;
    }
    if (!prompt) {
      setStatus(loopEditStatusBanner, "Prompt / Instructions cannot be empty.", "is-err");
      if (loopEditPrompt) loopEditPrompt.focus();
      return;
    }
    if (prompt.length > LOOP_PROMPT_MAX_LEN) {
      setStatus(loopEditStatusBanner, "Prompt exceeds " + LOOP_PROMPT_MAX_LEN + " character limit.", "is-err");
      if (loopEditPrompt) loopEditPrompt.focus();
      return;
    }

    const isNew = !activeEditingLoop;
    const baseSlug = slugify(name).slice(0, LOOP_ID_SLUG_MAX_LEN) || "custom-loop";
    const loopId = isNew ? ("custom-" + baseSlug + "-" + Date.now().toString(36)) : activeEditingLoop.id;
    let scheduleId = (!isNew && activeEditingLoop.schedule_id) ? String(activeEditingLoop.schedule_id) : "";
    if (loopCompute && !loopCompute.valid()) return;
    const opts = { name, category, cadenceRaw, provider, prompt, enabled };
    const { payload: createSchedulePayload, parsedCadence } = buildDaemonCreateSchedulePayload(opts);
    const { payload: patchSchedulePayload } = buildDaemonPatchSchedulePayload(opts);
    if (enabled === undefined) delete patchSchedulePayload.status;
    const pendingFields = new Set(activeEditingLoop?.pendingFields);
    if (activeEditingLoop) {
      // A cached field is writable only if the user edited it or it is still pending.
      const values = { name, category, prompt, cadence: cadenceRaw, provider, enabled };
      for (const [field, value] of Object.entries(values)) {
        if (value !== undefined && activeEditingLoop[field] !== value) pendingFields.add(field);
        if (!pendingFields.has(field)) delete patchSchedulePayload[field === "enabled" ? "status" : field];
      }
      if (pendingFields.has("compute") && loopCompute) patchSchedulePayload.compute = loopCompute.read();
      if ("compute" in patchSchedulePayload) pendingFields.add("compute");
      if (pendingFields.has("prompt")) pendingFields.add("desc");
    }
    loopCompute?.apply(createSchedulePayload, false);
    const desc = deriveShortDesc(prompt, !isNew && activeEditingLoop.desc && prompt === activeEditingLoop.prompt ? activeEditingLoop.desc : "");

    if (activeEditingLoop && pendingFields.size === 0) {
      const msg = "No changes to save for \"" + name + "\".";
      setStatus(loopEditStatusBanner, msg, "is-ok");
      toast("No changes to save");
      closeLoopEditor();
      return;
    }
    if (loopEditSaveBtn) loopEditSaveBtn.disabled = true;
    setStatus(loopEditStatusBanner, "Saving \"" + name + "\"…", "");

    let daemonSaved = false;
    let daemonErrorDetail = "";
    let daemonUnavailable = false;

    try {
      let res;
      if (isScheduleBackedId(scheduleId)) {
        res = await apiJson("/v1/schedules/" + encodeURIComponent(scheduleId), {
          method: "PATCH",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(patchSchedulePayload)
        });
      } else if (isNew) {
        res = await apiJson("/v1/schedules", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(createSchedulePayload)
        });
        if (res.ok) {
          const createdId = extractScheduleIdFromResponse(res.data);
          if (createdId) scheduleId = createdId;
        }
      } else {
        res = await apiJson("/v1/loops/toggle", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            id: loopId, compute: patchSchedulePayload.compute,
            cadence: pendingFields.has("cadence") ? (parsedCadence.invalid ? parsedCadence.label :
              (parsedCadence.cron || (parsedCadence.every_secs + "s"))) : undefined,
            provider: patchSchedulePayload.provider,
            enabled: pendingFields.has("enabled") ? enabled : undefined,
            name: patchSchedulePayload.name,
            prompt: patchSchedulePayload.prompt,
            category: pendingFields.has("category") ? category : undefined
          })
        });
        if (res.ok) {
          const linkedId = extractScheduleIdFromResponse(res.data);
          if (linkedId) scheduleId = linkedId;
        } else if (loopId !== CALIBRATION_LOOP_ID && isWaveBUnavailableStatus(res.status)) {
          res = await apiJson("/v1/schedules", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify(createSchedulePayload)
          });
          if (res.ok) {
            const createdId = extractScheduleIdFromResponse(res.data);
            if (createdId) scheduleId = createdId;
          }
        }
      }

      if (res.ok) {
        daemonSaved = true;
        loopsBackendAvailable = true;
        const savedLive = Object.assign({}, loopsLiveMap[loopId] || {}, {
          id: loopId,
          schedule_id: scheduleId, compute: loopCompute?.read(),
          name,
          category,
          cadence: parsedCadence.label,
          provider,
          prompt,
          desc,
          enabled
        });
        loopsLiveMap[loopId] = savedLive;
        [catalogImprovement, catalogAutopilot].forEach((arr) => {
          for (let i = 0; i < arr.length; i++) {
            if (arr[i] && String(arr[i].id) === String(loopId)) {
              arr[i] = Object.assign({}, arr[i], savedLive);
            }
          }
        });
        if (isScheduleBackedId(scheduleId)) {
          nativeSchedulesById[scheduleId] = Object.assign({}, nativeSchedulesById[scheduleId] || {}, patchSchedulePayload, { id: scheduleId }, res.data?.schedule);
        }
      } else if (isWaveBUnavailableStatus(res.status) || res.status === 0 || res.status === LOOP_HTTP_UNAUTHORIZED || res.status === LOOP_HTTP_FORBIDDEN) {
        daemonUnavailable = true;
      } else {
        daemonErrorDetail = formatLoopApiError(res);
      }

      // Always persist resilient localStorage copy under fw_loop_overrides_v1
      const store = readLoopOverrides();
      const record = {
        id: loopId,
        schedule_id: scheduleId, compute: loopCompute?.read(),
        name,
        category,
        cadence: parsedCadence.label,
        provider,
        prompt,
        desc,
        enabled,
        is_custom: Boolean(isNew || (activeEditingLoop && activeEditingLoop.isCustom)),
        pending_sync: !daemonSaved,
        pending_fields: daemonSaved ? [] : isNew ? undefined : [...pendingFields],
        updated_at: new Date().toISOString()
      };
      if (record.is_custom) {
        store.custom[loopId] = record;
        delete store.overrides[loopId];
      } else {
        store.overrides[loopId] = record;
      }
      writeLoopOverrides(store);

      renderAllLoops();

      if (daemonSaved) {
        const msg = "Saved to daemon · \"" + name + "\" updated.";
        setBothLoopBanners(msg, "is-ok");
        setStatus(loopEditStatusBanner, msg, "is-ok");
        toast("Saved to daemon");
        closeLoopEditor();
      } else if (daemonUnavailable) {
        const msg = "Saved locally — daemon unavailable (\"" + name + "\").";
        setBothLoopBanners(msg, "is-warn");
        setStatus(loopEditStatusBanner, msg, "is-warn");
        toast("Saved locally (daemon unavailable)");
        closeLoopEditor();
      } else {
        const msg = "Saved locally (daemon returned: " + daemonErrorDetail + ").";
        setBothLoopBanners(msg, "is-warn");
        setStatus(loopEditStatusBanner, msg, "is-warn");
        toast("Saved locally");
        closeLoopEditor();
      }
    } finally {
      if (loopEditSaveBtn) loopEditSaveBtn.disabled = false;
    }
  }

  function scheduleItemUrl(id) {
    return "/v1/schedules/" + encodeURIComponent(id);
  }

  async function runLoopNowFromEditor() {
    if (!activeEditingLoop) return;
    const loopId = activeEditingLoop.id;
    let schedId = String(activeEditingLoop.schedule_id || "").trim();
    const name = String((loopEditName && loopEditName.value) || activeEditingLoop.name || loopId).trim();
    const category = normalizeLoopCategory((loopEditCategory && loopEditCategory.value) || activeEditingLoop.category, LOOP_CAT_IMPROVEMENT);
    const cadenceRaw = String((loopEditCadence && loopEditCadence.value) || activeEditingLoop.cadence || "hourly").trim() || "hourly";
    const provider = normalizeProviderValue((loopEditProvider && loopEditProvider.value) || activeEditingLoop.provider);
    const prompt = String((loopEditPrompt && loopEditPrompt.value) || activeEditingLoop.prompt || activeEditingLoop.desc || "").trim();
    const label = name || loopId;

    let temporary = false;
    const editing = activeEditingLoop;
    const key = schedId || loopId;
    if (ScheduleRun.inFlight.has(key)) return;
    ScheduleRun.inFlight.add(key);
    if (loopEditRunNowBtn) loopEditRunNowBtn.disabled = true;
    try {
      if (!isScheduleBackedId(schedId)) {
        if (!name || !prompt) {
          setStatus(loopEditStatusBanner, "Loop Name and Prompt are required before registering and running.", "is-err");
          toast("Name and prompt required");
          return;
        }
        setStatus(loopEditStatusBanner, "Registering \"" + label + "\" in daemon via POST /v1/schedules…", "");
        if (loopCompute && !loopCompute.valid()) return;
        const { payload: createSchedulePayload } = buildDaemonCreateSchedulePayload({
          name: LOOP_RUN_NOW_PREFIX + loopId, category, cadenceRaw, provider, prompt, enabled: false
        });
        loopCompute?.apply(createSchedulePayload, false);
        // Manual runs must never enroll the loop or replace its saved schedule.
        createSchedulePayload.max_iterations = LOOP_SINGLE_RUN;
        createSchedulePayload.auto_retire = true;
        if (loopId === CALIBRATION_LOOP_ID) createSchedulePayload.category = "model_calibration";
        const regRes = await apiJson("/v1/schedules", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(createSchedulePayload)
        });
        if (!regRes.ok) {
          const detail = formatLoopApiError(regRes);
          setStatus(loopEditStatusBanner, "Could not register schedule before Run Now: " + detail, "is-err");
          toast("Schedule registration failed");
          return;
        }
        const createdId = extractScheduleIdFromResponse(regRes.data);
        if (!isScheduleBackedId(createdId)) {
          setStatus(loopEditStatusBanner, "Daemon created schedule but returned no sched-* ID.", "is-err");
          toast("Invalid schedule ID returned");
          return;
        }
        schedId = createdId;
        temporary = true;
      }

      setStatus(loopEditStatusBanner, "Triggering POST /v1/schedules/" + schedId + "/run…", "");
      const res = await apiJson("/v1/schedules/" + encodeURIComponent(schedId) + "/run", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({})
      });
      const report = (status, reason) => {
        const msg = ScheduleRun.message(label, status, reason);
        const tone = status === "succeeded" ? "is-ok" : reason ? "is-err" : "is-warn";
        if (editing === activeEditingLoop) setStatus(loopEditStatusBanner, msg, tone);
        setBothLoopBanners(msg, tone);
        toast(msg);
      };
      if (!res.ok) {
        const msg = (res.status ? "Run Now failed · " : "Run result unconfirmed · ") + formatLoopApiError(res);
        setStatus(loopEditStatusBanner, msg, "is-err");
        setBothLoopBanners(msg, "is-err");
        toast(msg);
        return;
      }
      await ScheduleRun.track(res.data, async () => {
        const detail = await apiJsonLive(scheduleItemUrl(schedId));
        if (!detail.ok) throw new Error(formatLoopApiError(detail));
        return detail.data?.schedule;
      }, report, temporary);
    } catch (err) {
      const msg = "Run result unconfirmed · " + err.message;
      if (editing === activeEditingLoop) setStatus(loopEditStatusBanner, msg, "is-warn");
      setBothLoopBanners(msg, "is-warn");
      toast(msg);
    } finally {
      // Retirement belongs to the daemon. A user may have adopted this schedule.
      ScheduleRun.inFlight.delete(key);
      if (editing === activeEditingLoop && loopEditRunNowBtn) loopEditRunNowBtn.disabled = false;
    }
  }

