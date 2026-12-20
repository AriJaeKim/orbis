/* Per-thread context lifecycle health, policy overrides, dry-run evaluation, bookmark, clear, and restore. */
(function (host) {
  "use strict";
  const {mount, el, button, request} = host.FWOperatorPanel;
  const BOOL_FIELDS = [
    ["auto_compact_enabled", "Auto-compact enabled"],
    ["auto_clear_enabled", "Auto-clear enabled"],
    ["auto_bookmark_enabled", "Auto-bookmark enabled"],
    ["auto_restore_enabled", "Auto-restore enabled"],
  ];
  const NUM_FIELDS = [
    ["auto_compact_threshold_pct", "Auto-compact threshold (%)", 1, 100],
    ["auto_compact_threshold_tokens", "Auto-compact threshold (tokens)", 1, 100000000],
    ["compact_rearm_pct", "Compact rearm hysteresis (%)", 0, 99],
    ["auto_clear_threshold_pct", "Auto-clear threshold (%)", 1, 100],
    ["auto_clear_threshold_tokens", "Auto-clear threshold (tokens)", 1, 100000000],
  ];
  const CLEAR_TRIGGERS = [
    ["", "Inherit"],
    ["after_task_handoff", "After task handoff"],
    ["at_95_full", "At 95% full"],
    ["manual_only", "Manual only"],
    ["after_idle_minutes", "After idle minutes"],
  ];

  function parseThreadKey(raw) {
    const value = String(raw || "").trim();
    if (!value) throw new Error("Thread key is required (orbis:<id> or t3:<id>)");
    if (value.startsWith("t3:")) {
      const inner = value.slice(3);
      if (!inner || inner.length > 256 || inner.includes("..") || value.includes("%")
          || !/^[a-zA-Z0-9][a-zA-Z0-9:_.-]*$/.test(inner)) {
        throw new Error("Invalid t3 thread key");
      }
      return {key: value, kind: "t3", nativeId: null};
    }
    const bare = value.startsWith("orbis:") ? value.slice(6) : value;
    if (!/^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$/.test(bare)) throw new Error("Invalid orbis thread key");
    return {key: "orbis:" + bare, kind: "orbis", nativeId: bare};
  }

  function initialThreadKey() {
    const active = typeof host.__fwActiveChatThreadId === "string" ? host.__fwActiveChatThreadId.trim() : "";
    if (!active) return "orbis:main-console";
    try { return parseThreadKey(active).key; } catch { return "orbis:main-console"; }
  }

  function makeInput(opts = {}) {
    const ctrl = el(opts.tag || "input", null, opts.type === "checkbox" ? undefined : "tool-select");
    for (const [k, v] of Object.entries(opts)) {
      if (k !== "tag" && v !== undefined) ctrl[k] = v;
    }
    return ctrl;
  }

  function makeSelect(name, items) {
    const select = el("select", null, "tool-select");
    if (name) select.name = name;
    for (const item of items) {
      const [val, text] = Array.isArray(item) ? item : [item, item];
      const opt = el("option", text);
      opt.value = val;
      select.append(opt);
    }
    return select;
  }

  function fieldWrap(labelText, control, fieldName) {
    const label = el("label", labelText);
    if (fieldName) label.dataset.field = fieldName;
    const tag = el("span", "", "setting-desc");
    label.append(" ", tag, control);
    return {label, tag, control};
  }

  const fmtPct = v => v == null ? "—" : v + "%";
  const fmtCount = v => v == null ? "—" : String(v);
  const splitList = raw => String(raw || "").split(/\r?\n|,/).map(s => s.trim()).filter(Boolean);
  const readTri = sel => sel.value === "true" ? true : sel.value === "false" ? false : null;
  const setTri = (sel, v) => { sel.value = v === true ? "true" : v === false ? "false" : ""; };

  function decodeTrigger(value) {
    if (typeof value === "string") return {mode: value, minutes: ""};
    if (value && typeof value === "object" && Number.isFinite(value.after_idle_minutes)) {
      return {mode: "after_idle_minutes", minutes: String(value.after_idle_minutes)};
    }
    return {mode: "", minutes: ""};
  }

  function encodeTrigger(mode, minutesRaw) {
    if (!mode) return null;
    if (mode === "after_idle_minutes") {
      const mins = Number(minutesRaw);
      if (!Number.isInteger(mins) || mins < 1) throw new Error("Idle minutes must be a positive integer");
      return {after_idle_minutes: mins};
    }
    return mode;
  }

  mount("contextLifecyclePanel", async (content, run) => {
    const { v1Route } = await import("./generated/v1-routes.js");
    let current = parseThreadKey(initialThreadKey()), latestProfile = null, threadLoaded = false, loadSeq = 0;
    const requireLoaded = () => {
      if (!threadLoaded) throw new Error("Load a thread before modifying lifecycle state");
    };

    // 1. Thread key bar
    const keyForm = el("form");
    const keyInput = makeInput({name: "thread_key", value: current.key, placeholder: "orbis:main-console or t3:<id>"});
    keyForm.append(fieldWrap("Thread key", keyInput).label, el("button", "Load thread", "tool-btn"));

    // 2. Health & ML-Isolation header
    const healthSection = el("section");
    const mlBadge = el("strong", "ML-Isolated (Claude Excluded)");
    mlBadge.hidden = true;
    const healthSummary = el("p", "Observed context: —");
    const healthWarnings = el("p", "Warnings: none");
    healthSection.append(el("strong", "Thread Health"), " ", mlBadge, healthSummary, healthWarnings);

    // 3. Profile threshold / rearm / hysteresis editor
    const profileSection = el("section");
    const profileError = el("p", "", "setting-desc");
    profileError.hidden = true;
    const profileForm = el("form");
    const fieldRows = {};
    for (const [name, label] of BOOL_FIELDS) {
      fieldRows[name] = fieldWrap(label, makeSelect(name, [["", "Inherit"], ["true", "Enabled"], ["false", "Disabled"]]), name);
      profileForm.append(fieldRows[name].label);
    }
    for (const [name, label, min, max] of NUM_FIELDS) {
      fieldRows[name] = fieldWrap(label, makeInput({type: "number", name, min: String(min), max: String(max)}), name);
      profileForm.append(fieldRows[name].label);
    }
    const triggerSelect = makeSelect("auto_clear_trigger", CLEAR_TRIGGERS);
    const idleInput = makeInput({type: "number", name: "auto_clear_idle_minutes", min: "1", placeholder: "Idle minutes", hidden: true});
    triggerSelect.addEventListener("change", () => { idleInput.hidden = triggerSelect.value !== "after_idle_minutes"; });
    fieldRows.auto_clear_trigger = fieldWrap("Auto-clear trigger", triggerSelect, "auto_clear_trigger");
    const customPathInput = makeInput({name: "custom_bookmark_md_path", placeholder: "Absolute .md path (blank to inherit)"});
    fieldRows.custom_bookmark_md_path = fieldWrap("Custom bookmark .md path", customPathInput, "custom_bookmark_md_path");
    profileForm.append(fieldRows.auto_clear_trigger.label, idleInput, fieldRows.custom_bookmark_md_path.label);

    const saveProfileBtn = el("button", "Save profile", "tool-btn");
    const resetBtn = button("Reset overrides", () => run(async () => {
      requireLoaded();
      profileError.hidden = true;
      try {
        const updated = await request(v1Route("patchThreadsIdProfile", current.key), "PATCH", {overrides: null});
        renderProfile(updated);
        await refreshHealth(updated);
        return "Overrides reset for " + current.key;
      } catch (err) {
        surfacePolicyError(err);
        throw err;
      }
    }));
    profileForm.append(saveProfileBtn, resetBtn);
    profileSection.append(el("strong", "Per-Thread Policy Overrides"), profileError, profileForm);

    // 4. Lifecycle dry-run evaluator
    const evalSection = el("section");
    const evalForm = el("form");
    const evalProvider = makeInput({value: "codex"});
    const evalModel = makeInput({value: "gpt-5"});
    const evalWindow = makeInput({type: "number", value: "200000"});
    const evalTokens = makeInput({type: "number", value: "150000"});
    const evalCache = makeSelect("cache_state", ["unknown", "warm", "cold"]);
    const evalUnavailable = makeInput({type: "checkbox"});
    const evalHandoff = makeInput({type: "checkbox"});
    evalForm.append(
      fieldWrap("Provider", evalProvider).label,
      fieldWrap("Model", evalModel).label,
      fieldWrap("Context window", evalWindow).label,
      fieldWrap("Current tokens", evalTokens).label,
      fieldWrap("Cache state", evalCache).label,
      fieldWrap("Bookmark unavailable", evalUnavailable).label,
      fieldWrap("Task handoff complete", evalHandoff).label,
      el("button", "Evaluate lifecycle", "tool-btn"),
    );
    const evalOutput = el("pre", "No evaluation run yet.");
    evalSection.append(el("strong", "Lifecycle Dry-Run Evaluator"), evalForm, evalOutput);

    // 5. Manual Bookmark, Clear, and Restore
    const actionSection = el("section");
    const bookmarkInfo = el("p", "No bookmark loaded.");
    const bookmarkPreview = el("pre", "");
    const bookmarkForm = el("form");
    const bookmarkSummary = makeInput({tag: "textarea", placeholder: "Bookmark summary", required: true});
    const bookmarkGoals = makeInput({placeholder: "Active goals (comma-separated)"});
    const bookmarkNext = makeInput({placeholder: "Next step"});
    const saveBookmarkBtn = el("button", "Save bookmark", "tool-btn");
    bookmarkForm.append(
      fieldWrap("Summary", bookmarkSummary).label,
      fieldWrap("Active goals", bookmarkGoals).label,
      fieldWrap("Next step", bookmarkNext).label,
      saveBookmarkBtn,
    );

    const clearNote = el("p", "", "setting-desc");
    const clearForm = el("form");
    const clearLastMsg = makeInput({placeholder: "Expected last message ID"});
    const clearHandoff = makeInput({tag: "textarea", placeholder: "Handoff summary for cleared thread"});
    const clearBtn = el("button", "Clear native thread", "tool-btn");
    clearForm.append(
      fieldWrap("Expected last message ID", clearLastMsg).label,
      fieldWrap("Handoff summary", clearHandoff).label,
      clearBtn,
    );

    const restoreForm = el("form");
    const restoreShaInput = makeInput({placeholder: "Expected SHA-256 (optional)"});
    const restorePromptBox = el("pre", "");
    const copyPromptBtn = button("Copy restore prompt", () => run(async () => {
      const text = restorePromptBox.textContent || "";
      if (!text) return "No restore prompt to copy";
      if (!host.navigator?.clipboard?.writeText) return "Clipboard unavailable";
      await host.navigator.clipboard.writeText(text);
      return "Restore prompt copied";
    }));
    const restoreBtn = el("button", "Restore bookmark", "tool-btn");
    copyPromptBtn.disabled = true;
    restoreForm.append(fieldWrap("Expected SHA-256", restoreShaInput).label, restoreBtn, copyPromptBtn);
    actionSection.append(
      el("strong", "Bookmark / Clear / Restore"),
      bookmarkInfo, bookmarkPreview, bookmarkForm,
      clearNote, clearForm,
      restoreForm, restorePromptBox,
    );

    content.append(keyForm, healthSection, profileSection, evalSection, actionSection);

    function surfacePolicyError(err) {
      const msg = String(err?.message || "");
      const status = err?.status;
      if (status === 409 || /\b409\b/.test(msg) || msg.includes("invalid_effective_policy")) {
        profileError.textContent = "Policy conflict (409 invalid_effective_policy): " + msg;
        profileError.hidden = false;
      } else if (status === 400 || /\b400\b/.test(msg) || msg.includes("invalid_")) {
        profileError.textContent = "Validation error (400): " + msg;
        profileError.hidden = false;
      }
    }

    function setControlsDisabled(disabled) {
      for (const row of Object.values(fieldRows)) row.control.disabled = disabled;
      idleInput.disabled = disabled;
      saveProfileBtn.disabled = resetBtn.disabled = disabled;
      bookmarkSummary.disabled = bookmarkGoals.disabled = bookmarkNext.disabled = saveBookmarkBtn.disabled = disabled;
      restoreShaInput.disabled = restoreBtn.disabled = disabled;
      if (disabled) clearBtn.disabled = clearLastMsg.disabled = clearHandoff.disabled = true;
      else updateClearAvailability();
    }

    function resetThreadState() {
      threadLoaded = false;
      latestProfile = null;
      profileError.hidden = mlBadge.hidden = idleInput.hidden = copyPromptBtn.disabled = true;
      healthSummary.textContent = "Observed context: —";
      healthWarnings.textContent = "Warnings: none";
      for (const [name] of BOOL_FIELDS) setTri(fieldRows[name].control, null);
      for (const [name] of NUM_FIELDS) {
        fieldRows[name].control.value = "";
        fieldRows[name].control.placeholder = "inherit";
      }
      triggerSelect.value = idleInput.value = customPathInput.value = "";
      for (const row of Object.values(fieldRows)) {
        row.label.dataset.overridden = "false";
        row.tag.textContent = "";
      }
      evalOutput.textContent = "No evaluation run yet.";
      bookmarkInfo.textContent = "No bookmark loaded.";
      bookmarkPreview.textContent = restorePromptBox.textContent = "";
      bookmarkSummary.value = bookmarkGoals.value = bookmarkNext.value = clearLastMsg.value = clearHandoff.value = restoreShaInput.value = "";
      setControlsDisabled(true);
    }

    function updateClearAvailability() {
      const isNative = current.kind === "orbis";
      clearBtn.disabled = clearLastMsg.disabled = clearHandoff.disabled = !isNative;
      clearNote.textContent = isNative
        ? "Native thread clear requires confirmation and preserves the handoff summary."
        : "Clear is disabled for t3:* threads (only native orbis:* threads can be cleared here).";
    }

    function renderHealth(health, profile) {
      const rt = health?.runtime || profile?.runtime || {};
      const mlExcluded = profile?.bindings?.ml_claude_excluded === true
        || health?.bindings?.ml_claude_excluded === true;
      mlBadge.hidden = !mlExcluded;
      const compactions = health?.compaction_count ?? rt.compaction_count ?? rt.prior_compactions;
      const clears = health?.clear_count ?? rt.clear_count ?? rt.generation;
      healthSummary.textContent = [
        "Observed context: " + fmtPct(rt.observed_context_pct),
        "Compactions: " + fmtCount(compactions),
        "Clears: " + fmtCount(clears),
        "Last clear blocked: " + (rt.last_clear_blocked_reason || "none"),
      ].join(" · ");
      const warnings = Array.isArray(health?.warnings) ? health.warnings : [];
      healthWarnings.textContent = "Warnings: " + (warnings.length ? warnings.join(", ") : "none");
    }

    function renderProfile(profile) {
      latestProfile = profile;
      const overrides = profile?.overrides || {}, effective = profile?.effective_policy || {};
      const overridden = new Set(Array.isArray(profile?.overridden_fields) ? profile.overridden_fields : []);
      for (const [name] of BOOL_FIELDS) setTri(fieldRows[name].control, overrides[name]);
      for (const [name] of NUM_FIELDS) {
        const val = overrides[name];
        fieldRows[name].control.value = val == null ? "" : String(val);
        fieldRows[name].control.placeholder = effective[name] == null ? "inherit" : "effective: " + effective[name];
      }
      const trig = decodeTrigger(overrides.auto_clear_trigger);
      triggerSelect.value = trig.mode;
      idleInput.value = trig.minutes;
      idleInput.hidden = trig.mode !== "after_idle_minutes";
      customPathInput.value = overrides.custom_bookmark_md_path || "";
      for (const [name, row] of Object.entries(fieldRows)) {
        const isOver = overridden.has(name);
        row.label.dataset.overridden = isOver ? "true" : "false";
        row.tag.textContent = isOver ? "[overridden]" : "";
      }
    }

    function renderBookmark(data) {
      const bm = data?.bookmark;
      const sha = data?.content_sha256 || bm?.content_sha256 || "";
      restoreShaInput.value = sha;
      if (!bm) {
        bookmarkInfo.textContent = "No bookmark saved for " + current.key + ".";
        bookmarkPreview.textContent = "";
        return;
      }
      const restore = data.restore_state || {};
      bookmarkInfo.textContent = [
        "Generation " + fmtCount(bm.generation),
        "SHA " + sha.slice(0, 12),
        restore.needs_restore ? "Needs restore" : "Restored/current",
        data.markdown_path || data.paths?.markdown_path || "",
      ].filter(Boolean).join(" · ");
      bookmarkPreview.textContent = data.markdown_preview || bm.summary || "";
    }

    async function refreshHealth(profile = latestProfile) {
      const health = await request(v1Route("getThreadsIdHealth", current.key));
      renderHealth(health, profile);
      return health;
    }

    async function loadAll() {
      const seq = ++loadSeq;
      const targetKey = current.key;
      resetThreadState();
      updateClearAvailability();
      clearBtn.disabled = clearLastMsg.disabled = clearHandoff.disabled = true;
      try {
        const [profile, health, bookmark] = await Promise.all([
          request(v1Route("getThreadsIdProfile", targetKey)),
          request(v1Route("getThreadsIdHealth", targetKey)),
          request(v1Route("getThreadsIdBookmark", targetKey)),
        ]);
        if (seq !== loadSeq) return "Superseded load for " + targetKey;
        renderProfile(profile);
        renderHealth(health, profile);
        renderBookmark(bookmark);
        threadLoaded = true;
        setControlsDisabled(false);
        return "Loaded lifecycle state for " + targetKey;
      } catch (err) {
        if (seq === loadSeq) resetThreadState();
        throw err;
      }
    }

    keyForm.addEventListener("submit", event => {
      event.preventDefault();
      run(() => {
        current = parseThreadKey(keyInput.value);
        keyInput.value = current.key;
        return loadAll();
      });
    });

    profileForm.addEventListener("submit", event => {
      event.preventDefault();
      run(async () => {
        requireLoaded();
        profileError.hidden = true;
        const overrides = {};
        for (const [name] of BOOL_FIELDS) overrides[name] = readTri(fieldRows[name].control);
        for (const [name] of NUM_FIELDS) {
          const raw = fieldRows[name].control.value.trim();
          overrides[name] = raw === "" ? null : Number(raw);
        }
        overrides.auto_clear_trigger = encodeTrigger(triggerSelect.value, idleInput.value.trim());
        overrides.custom_bookmark_md_path = customPathInput.value.trim() || null;
        try {
          const saved = await request(v1Route("patchThreadsIdProfile", current.key), "PATCH", {overrides});
          renderProfile(saved);
          await refreshHealth(saved);
          return "Saved profile for " + current.key;
        } catch (err) {
          surfacePolicyError(err);
          throw err;
        }
      });
    });

    evalForm.addEventListener("submit", event => {
      event.preventDefault();
      run(async () => {
        const obs = {
          provider: evalProvider.value.trim() || "codex",
          model: evalModel.value.trim() || "gpt-5",
          context_window: Number(evalWindow.value),
          current_tokens: Number(evalTokens.value),
          cache_state: evalCache.value || "unknown",
          cache_ttl_seconds: null,
          bookmark_unavailable: evalUnavailable.checked,
          task_handoff_complete: evalHandoff.checked,
        };
        const res = await request(v1Route("postThreadsIdLifecycleEvaluate", current.key), "POST", obs);
        const cost = res.cost_comparison || {};
        evalOutput.textContent = [
          "decision: " + res.decision,
          "trigger_hit: " + String(res.trigger_hit),
          "next_armed: " + String(res.next_armed),
          "rearm_tokens: " + fmtCount(res.rearm_tokens),
          "hard_clear_tokens: " + fmtCount(res.hard_clear_tokens),
          "reason_codes: " + (Array.isArray(res.reason_codes) && res.reason_codes.length ? res.reason_codes.join(", ") : "none"),
          "cost_comparison: compact=" + fmtCount(cost.compact_effective_tokens)
            + ", clear_restore=" + fmtCount(cost.clear_restore_effective_tokens)
            + ", savings=" + fmtCount(cost.estimated_savings_tokens)
            + " (" + fmtPct(cost.estimated_savings_pct) + ")",
        ].join("\n");
        return "Evaluated " + current.key + ": " + res.decision;
      });
    });

    bookmarkForm.addEventListener("submit", event => {
      event.preventDefault();
      run(async () => {
        requireLoaded();
        const summary = bookmarkSummary.value.trim();
        if (!summary) throw new Error("Bookmark summary is required");
        const saved = await request(v1Route("postThreadsIdBookmark", current.key), "POST", {
          source: "manual",
          summary,
          active_goals: splitList(bookmarkGoals.value),
          next_step: bookmarkNext.value.trim() || null,
        });
        renderBookmark(saved);
        await refreshHealth();
        return "Saved bookmark for " + current.key;
      });
    });

    clearForm.addEventListener("submit", event => {
      event.preventDefault();
      run(async () => {
        requireLoaded();
        if (current.kind !== "orbis" || !current.nativeId) {
          throw new Error("Clear is only available for native orbis:* threads");
        }
        const expectedLast = clearLastMsg.value.trim(), handoff = clearHandoff.value.trim();
        if (!expectedLast || !handoff) throw new Error("Expected last message ID and handoff summary are required");
        if (!host.confirm("Clear native thread " + current.key + " and keep only the handoff summary?")) {
          return "Clear canceled";
        }
        await request(v1Route("postThreadsIdClear", current.nativeId), "POST", {
          expected_last_message_id: expectedLast,
          handoff_summary: handoff,
        });
        await loadAll();
        return "Cleared " + current.key;
      });
    });

    restoreForm.addEventListener("submit", event => {
      event.preventDefault();
      run(async () => {
        requireLoaded();
        const expectedSha = restoreShaInput.value.trim();
        const bundle = await request(v1Route("postThreadsIdRestore", current.key), "POST",
          expectedSha ? {expected_sha256: expectedSha} : {});
        restorePromptBox.textContent = bundle.restore_prompt || "";
        copyPromptBtn.disabled = !restorePromptBox.textContent;
        await refreshHealth();
        return "Restored bookmark for " + current.key;
      });
    });

    setControlsDisabled(true);
    return loadAll;
  });
})(window);
