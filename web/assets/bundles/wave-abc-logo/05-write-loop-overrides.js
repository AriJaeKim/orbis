  function writeLoopOverrides(store) {
    try {
      localStorage.setItem(LOOP_OVERRIDES_STORAGE_KEY, JSON.stringify({
        overrides: (store && store.overrides) || {},
        custom: (store && store.custom) || {}
      }));
      return true;
    } catch (_) {
      return false;
    }
  }

  function normalizeLoopCategory(raw, fallback) {
    const clean = String(raw || "").trim().toLowerCase();
    if (clean === LOOP_CAT_AUTOPILOT || clean === "24/7 autopilot" || clean === "24/7") return LOOP_CAT_AUTOPILOT;
    if (clean === LOOP_CAT_IMPROVEMENT || clean === "continuous improvement") return LOOP_CAT_IMPROVEMENT;
    return fallback === LOOP_CAT_AUTOPILOT ? LOOP_CAT_AUTOPILOT : LOOP_CAT_IMPROVEMENT;
  }

  function normalizeProviderValue(raw) {
    const str = String(raw || "").trim();
    if (!str) return "auto";
    const lowered = str.toLowerCase();
    if (LOOP_PROVIDER_ALIASES[lowered]) return LOOP_PROVIDER_ALIASES[lowered];
    return str;
  }

  function providerDisplayLabel(val) {
    const norm = normalizeProviderValue(val);
    const builtIn = LOOP_BUILTIN_PROVIDERS.find((p) => p.value === norm);
    if (builtIn) return builtIn.label;
    const custom = waveACustomProviders.find((p) => p && (String(p.id) === norm || String(p.name) === norm));
    if (custom) return String(custom.name || custom.id);
    return norm;
  }

  function formatScheduleCadence(rawCadence, fallbackCron, fallbackEverySecs) {
    if (typeof rawCadence === "string" && rawCadence.trim()) {
      const low = rawCadence.trim().toLowerCase();
      if (low === "cron" && fallbackCron) return String(fallbackCron).trim();
      if (low === "interval" && Number(fallbackEverySecs) > 0) {
        const secs = Math.round(Number(fallbackEverySecs));
        if (secs % LOOP_SECONDS_PER_DAY === 0) {
          const days = secs / LOOP_SECONDS_PER_DAY;
          return days === 1 ? "daily" : ("every " + days + "d");
        }
        if (secs % LOOP_SECONDS_PER_HOUR === 0) {
          const hrs = secs / LOOP_SECONDS_PER_HOUR;
          return hrs === 1 ? "hourly" : ("every " + hrs + "h");
        }
        if (secs % LOOP_SECONDS_PER_MINUTE === 0) {
          return "every " + (secs / LOOP_SECONDS_PER_MINUTE) + "m";
        }
        return "every " + secs + "s";
      }
      return rawCadence.trim();
    }
    if (rawCadence && typeof rawCadence === "object") {
      if (rawCadence.expression || rawCadence.cron) return String(rawCadence.expression || rawCadence.cron).trim();
      if (Number(rawCadence.every_minutes) > 0) return "every " + Number(rawCadence.every_minutes) + "m";
      if (Number(rawCadence.every_hours) > 0) return Number(rawCadence.every_hours) === 1 ? "hourly" : ("every " + Number(rawCadence.every_hours) + "h");
      if (Number(rawCadence.interval_secs) > 0) return formatScheduleCadence("interval", "", Number(rawCadence.interval_secs));
    }
    if (fallbackCron) return String(fallbackCron).trim();
    if (Number(fallbackEverySecs) > 0) return formatScheduleCadence("interval", "", Number(fallbackEverySecs));
    return "hourly";
  }

  function matchCadencePreset(cadenceText) {
    const clean = String(cadenceText || "").trim().toLowerCase();
    if (clean === "every 1h" || clean === "1h" || clean === "every 60m") return "hourly";
    if (clean === "every 24h" || clean === "every 1d" || clean === "1d") return "daily";
    const found = LOOP_CADENCE_PRESETS.find((p) => p.value === clean);
    return found ? found.value : "custom";
  }

  function parseCadencePayload(rawCadence) {
    const clean = String(rawCadence || "").trim() || "hourly";
    const low = clean.toLowerCase();
    const preset = LOOP_CADENCE_PRESETS.find((p) => p.value === low);
    if (preset) {
      return {
        label: preset.value,
        cadence: "interval",
        every_secs: preset.everySecs,
        cadenceObj: { kind: "interval", interval_secs: preset.everySecs }
      };
    }
    const dailyTime = /^daily\s+(\d{1,2}):(\d{2})$/i.exec(clean);
    if (dailyTime) {
      const hh = Math.min(23, Math.max(0, Number(dailyTime[1])));
      const mm = Math.min(59, Math.max(0, Number(dailyTime[2])));
      const expr = mm + " " + hh + " * * *";
      return {
        label: clean,
        cadence: "cron",
        cron: expr,
        cadenceObj: { kind: "cron", expression: expr }
      };
    }
    const intervalMatch = /^(?:every\s+)?(\d+)\s*(s|sec|secs|m|min|mins|h|hr|hrs|hour|hours|d|day|days)$/i.exec(low);
    if (intervalMatch) {
      const amt = Math.max(1, Number(intervalMatch[1]));
      const unit = intervalMatch[2];
      let mult = LOOP_SECONDS_PER_MINUTE;
      if (unit.startsWith("s")) mult = 1;
      else if (unit.startsWith("h")) mult = LOOP_SECONDS_PER_HOUR;
      else if (unit.startsWith("d")) mult = LOOP_SECONDS_PER_DAY;
      const secs = Math.max(LOOP_MIN_INTERVAL_SECS, amt * mult);
      return {
        label: clean,
        cadence: "interval",
        every_secs: secs,
        cadenceObj: { kind: "interval", interval_secs: secs }
      };
    }
    const cronParts = clean.split(/\s+/).filter(Boolean);
    if (cronParts.length === LOOP_CRON_FIELD_COUNT) {
      return {
        label: clean,
        cadence: "cron",
        cron: clean,
        cadenceObj: { kind: "cron", expression: clean }
      };
    }
    return {
      label: clean,
      invalid: true,
      cadence: "interval",
      every_secs: LOOP_DEFAULT_INTERVAL_SECS,
      cadenceObj: { kind: "interval", interval_secs: LOOP_DEFAULT_INTERVAL_SECS }
    };
  }

  function deriveShortDesc(promptText, fallbackDesc) {
    if (fallbackDesc && String(fallbackDesc).trim()) return String(fallbackDesc).trim().slice(0, LOOP_DESC_MAX_LEN);
    const firstLine = String(promptText || "").trim().split(/\r?\n/)[0] || "";
    return firstLine.slice(0, LOOP_DESC_MAX_LEN);
  }

  function setBothLoopBanners(msg, tone) {
    setStatus(loopsBanner, msg, tone);
    setStatus(engLoopsBanner, msg, tone);
  }

  function populateLoopProviderSelect(selectedVal) {
    if (!loopEditProvider) return;
    const normSel = normalizeProviderValue(selectedVal);
    loopEditProvider.replaceChildren();

    const builtinGroup = document.createElement("optgroup");
    builtinGroup.label = "Built-in Providers";
    const calibrating = activeEditingLoop?.id === CALIBRATION_LOOP_ID;
    LOOP_BUILTIN_PROVIDERS.forEach((p) => {
      if (calibrating && !CALIBRATION_PROVIDERS.has(p.value)) return;
      const opt = document.createElement("option");
      opt.value = p.value;
      opt.textContent = p.label;
      builtinGroup.appendChild(opt);
    });
    loopEditProvider.appendChild(builtinGroup);

    const seen = new Set(LOOP_BUILTIN_PROVIDERS.map((p) => p.value));

    if (!calibrating && Array.isArray(waveACustomProviders) && waveACustomProviders.length) {
      const customGroup = document.createElement("optgroup");
      customGroup.label = "Custom Wave A Providers";
      waveACustomProviders.forEach((p) => {
        if (!p) return;
        const val = String(p.id || p.name || "").trim();
        if (!val || seen.has(val)) return;
        seen.add(val);
        const opt = document.createElement("option");
        opt.value = val;
        opt.textContent = String(p.name || val) + (p.default_model ? (" (" + p.default_model + ")") : "");
        customGroup.appendChild(opt);
      });
      if (customGroup.childElementCount > 0) loopEditProvider.appendChild(customGroup);
    }

    if (normSel && !seen.has(normSel)) {
      const extraOpt = document.createElement("option");
      extraOpt.value = normSel;
      extraOpt.textContent = normSel;
      loopEditProvider.appendChild(extraOpt);
    }
    loopEditProvider.value = normSel || "auto";
  }

  function updateLoopEditStatusUi(isActive) {
    const unknown = typeof isActive !== "boolean";
    if (loopEditStatusToggle) loopEditStatusToggle.hidden = unknown;
    if (unknown) {
      loopEditStatusToggle?.removeAttribute("aria-checked");
      if (loopEditStatusLabel) loopEditStatusLabel.textContent = "Unknown";
      return;
    }
    if (loopEditStatusToggle) {
      loopEditStatusToggle.setAttribute("aria-checked", isActive ? "true" : "false");
    }
    if (loopEditStatusLabel) {
      loopEditStatusLabel.textContent = isActive
        ? "Active — runs automatically on schedule"
        : "Paused — saved configuration, will not tick until enabled";
    }
  }

  function updateLoopPromptMeta() {
    if (!loopEditPrompt || !loopEditPromptMeta) return;
    const len = loopEditPrompt.value.length;
    loopEditPromptMeta.textContent = len + " / " + LOOP_PROMPT_MAX_LEN + " chars";
    loopEditPromptMeta.className = "fw-le-meta mono" + (len > LOOP_PROMPT_MAX_LEN ? " is-err" : "");
  }

  function pendingLoopFields(record) {
    if (!record?.pending_sync) return [];
    // Older locally saved drafts predate field tracking.
    return Array.isArray(record.pending_fields) ? record.pending_fields :
      ["name", "category", "prompt", "cadence", "desc", "provider", "enabled", "compute"]
        .filter(key => Object.hasOwn(record, key));
  }

  function resolveMergedLoops() {
    const store = readLoopOverrides();
    const overrides = store.overrides || {};
    const customMap = store.custom || {};
    const liveCombined = {};

    catalogImprovement.forEach((it) => {
      if (it && it.id) liveCombined[String(it.id)] = Object.assign({ category: LOOP_CAT_IMPROVEMENT }, it);
    });
    catalogAutopilot.forEach((it) => {
      if (it && it.id) liveCombined[String(it.id)] = Object.assign({ category: LOOP_CAT_AUTOPILOT }, it);
    });
    Object.keys(loopsLiveMap).forEach((k) => {
      liveCombined[k] = Object.assign({}, liveCombined[k] || {}, loopsLiveMap[k]);
    });

    const linkedSchedules = new Set(
      [overrides, customMap, liveCombined].flatMap(
        entries => Object.values(entries).map(loop => loop.schedule_id || loop.id)
      )
    );
    Object.entries(nativeSchedulesById).forEach(([id, schedule]) => {
      if (id === schedule.id && !linkedSchedules.has(id)
          && ["custom", "custom_loop_improvement", "custom_loop_autopilot", LOOP_CAT_AUTOPILOT].includes(schedule.category)
          && !schedule.auto_retire && !schedule.name?.startsWith(LOOP_RUN_NOW_PREFIX)) {
        const category = schedule.category === "custom_loop_autopilot" ? LOOP_CAT_AUTOPILOT : schedule.category;
        liveCombined[id] = { ...schedule, category };
      }
    });

    const orderedIds = [];
    const seen = new Set();
    const addId = (id) => {
      const k = String(id || "").trim();
      if (!k || seen.has(k)) return;
      seen.add(k);
      orderedIds.push(k);
    };

    ALL_CURATED_LOOPS.forEach((c) => addId(c.id));
    Object.keys(liveCombined).forEach((id) => addId(id));
    Object.keys(customMap).forEach((id) => addId(id));

    const improvement = [];
    const autopilot = [];

    orderedIds.forEach((id) => {
      const curated = CURATED_LOOP_BY_ID[id] || null;
      const live = liveCombined[id] || null;
      const custom = customMap[id] || null;
      const ov = overrides[id] || null;
      const isCustom = !curated && Boolean(custom || live);

      const candidateSchedId = String(
        (ov && ov.schedule_id)
        || (custom && custom.schedule_id)
        || (live && (live.schedule_id || (isScheduleBackedId(live.id) ? live.id : "")))
        || (isScheduleBackedId(id) ? id : "")
        || ""
      ).trim();
      const nativeSched = candidateSchedId && nativeSchedulesById[candidateSchedId]
        ? nativeSchedulesById[candidateSchedId]
        : (nativeSchedulesById[id] || null);
      const effectiveSchedId = candidateSchedId || (nativeSched && nativeSched.id ? String(nativeSched.id) : "");

      const defaultCat = curated ? curated.category
        : (live ? normalizeLoopCategory(live.category, LOOP_CAT_IMPROVEMENT) : LOOP_CAT_IMPROVEMENT);
      const draft = ov?.pending_sync ? ov : custom;
      const pendingFields = pendingLoopFields(draft);
      const pending = Object.fromEntries(pendingFields.map(key => [key, draft[key]]));
      const daemonCategory = nativeSched?.category === "custom_loop_autopilot" ? LOOP_CAT_AUTOPILOT :
        nativeSched?.category === "custom_loop_improvement" ? LOOP_CAT_IMPROVEMENT : nativeSched?.category;
      const category = normalizeLoopCategory(
        pending.category || daemonCategory || live?.category || ov?.category || custom?.category,
        defaultCat
      );

      const sources = [pending, nativeSched, live, ov, custom, curated].filter(Boolean);
      const name = String(sources.find(source => source.name)?.name || id).trim();
      const promptSource = sources.find(source => source.prompt != null || source.instructions != null);
      const prompt = String(promptSource?.prompt ?? promptSource?.instructions ?? "");

      const rawDesc = pending.desc ?? nativeSched?.description ?? nativeSched?.desc
        ?? live?.description ?? live?.desc ?? (nativeSched?.prompt != null || live?.prompt != null
          ? "" : ov?.desc ?? custom?.desc ?? curated?.desc);
      const desc = deriveShortDesc(prompt, rawDesc);

      const timing = sources.find(source => source.cadence || source.cron || source.every_secs);
      const cadence = formatScheduleCadence(timing?.cadence, timing?.cron, timing?.every_secs);
      const provider = normalizeProviderValue(sources.find(source => source.provider)?.provider);

      const nativeEnabled = nativeSched?.status === "active" ? true :
        nativeSched?.status === "paused" ? false : nativeSched?.enabled;
      const enabled = pending?.enabled ?? (nativeSched ? nativeEnabled :
        live ? live.opted_in ?? live.enabled : ov?.enabled ?? custom?.enabled) ?? null;

      const item = {
        id,
        schedule_id: effectiveSchedId,
        compute: pendingFields.includes("compute") ? pending.compute : (nativeSched || live || ov || custom)?.compute,
        category,
        name,
        desc,
        prompt,
        cadence,
        provider,
        enabled,
        opted_in: enabled,
        runs: live && typeof live.effective_active === "boolean" ? live.effective_active : null,
        whyOff: (live && live.inactive_reason) || "",
        isCustom,
        hasOverride: Boolean(ov),
        pendingFields,
        pendingSync: pendingFields.length > 0
      };

      if (category === LOOP_CAT_AUTOPILOT) autopilot.push(item);
      else improvement.push(item);
    });

    return { improvement, autopilot };
  }

  function findLoopById(loopId) {
    const merged = resolveMergedLoops();
    return merged.improvement.concat(merged.autopilot).find((it) => it.id === loopId) || null;
  }

  function openLoopEditor(item) {
    if (!loopEditDlg) return;
    const isNew = !item;
    activeEditingLoop = isNew ? null : Object.assign({}, item);

    if (loopEditTitle) loopEditTitle.textContent = isNew ? "New Autonomous Loop" : ("Edit Loop · " + item.name);
    if (loopEditLed) loopEditLed.className = "led " + (isNew ? "accent" : (item.opted_in === true ? "ok" : "accent"));
    if (loopEditModeTag) {
      loopEditModeTag.textContent = isNew
        ? "Custom Loop"
        : (isScheduleBackedId(item.schedule_id) ? item.schedule_id : (item.isCustom ? "Custom" : "Catalog"));
    }
    loopCompute?.load(item?.compute);
    if (loopEditName) loopEditName.value = isNew ? "" : String(item.name || "");
    if (loopEditCategory) loopEditCategory.value = isNew ? LOOP_CAT_IMPROVEMENT : normalizeLoopCategory(item.category, LOOP_CAT_IMPROVEMENT);

    const cadenceVal = isNew ? "hourly" : String(item.cadence || "hourly");
    if (loopEditCadence) loopEditCadence.value = cadenceVal;
    if (loopEditCadencePreset) loopEditCadencePreset.value = matchCadencePreset(cadenceVal);

    populateLoopProviderSelect(isNew ? "auto" : item.provider);

    if (loopEditPrompt) loopEditPrompt.value = isNew ? "" : String(item.prompt || item.desc || "");
    updateLoopPromptMeta();

    const initialActive = isNew ? true : item.opted_in;
    updateLoopEditStatusUi(initialActive);

    if (loopEditRunNowBtn) {
      const hasSched = !isNew && isScheduleBackedId(item.schedule_id);
      loopEditRunNowBtn.hidden = isNew;
      loopEditRunNowBtn.disabled = false;
      loopEditRunNowBtn.title = hasSched
        ? ("Trigger immediate run via POST /v1/schedules/" + item.schedule_id + "/run")
        : "Run once without enabling a recurring schedule";
    }

    if (loopEditDeleteBtn) {
      if (!isNew && item.isCustom) {
        loopEditDeleteBtn.hidden = false;
        loopEditDeleteBtn.textContent = "Delete Loop";
      } else if (!isNew && item.hasOverride) {
        loopEditDeleteBtn.hidden = false;
        loopEditDeleteBtn.textContent = "Reset Override";
      } else {
        loopEditDeleteBtn.hidden = true;
      }
    }

    if (loopEditSaveBtn) loopEditSaveBtn.textContent = isNew ? "Create Loop" : "Save Loop";

    if (isNew) {
      setStatus(loopEditStatusBanner, "Create a custom Continuous Improvement or 24/7 Autopilot loop.", "");
    } else if (isScheduleBackedId(item.schedule_id)) {
      setStatus(loopEditStatusBanner, "Backed by native daemon schedule " + item.schedule_id + " (PATCH /v1/schedules/" + item.schedule_id + ").", "is-ok");
    } else if (item.pendingSync) {
      setStatus(loopEditStatusBanner, "Saved locally — not yet synced to the daemon.", "is-warn");
    } else {
      setStatus(loopEditStatusBanner, "Edits persist to daemon when available, with automatic localStorage fallback.", "");
    }

    if (!loopEditDlg.open) {
      try { loopEditDlg.showModal(); } catch (_) { loopEditDlg.open = true; }
    }
    if (loopEditName) loopEditName.focus();
  }

  function closeLoopEditor() {
    if (!loopEditDlg) return;
    try { loopEditDlg.close(); } catch (_) { loopEditDlg.open = false; }
  }

