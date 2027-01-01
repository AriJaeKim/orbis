  /* ═════════════════════════ 3b. Burn Time Goals (GET/PATCH /v1/toggles) ═════════════════════════ */

  var BURN_GOAL_TARGETS = ["codex", "claude", "gemini", "antigravity"];
  var BURN_GOAL_MODES = [["by_deadline", "By deadline"], ["to_on_pace", "To on pace"]];
  var BURN_GOAL_KEY_RE = /^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$/;

  async function patchToggles(update) {
    try {
      var res = await root.fetch(cfg.toggleUrl, {
        method: "PATCH", cache: "no-store", credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(update)
      });
      var body = await res.json().catch(function () { return null; });
      if (!res.ok) return { ok: false, error: (body && body.error && (body.error.code || body.error)) || ("HTTP " + res.status) };
      return body && body.ok
        ? { ok: true, toggles: body.toggles, burn_goals: body.burn_goals || (body.toggles && body.toggles.burn_goals) }
        : { ok: false, error: (body && body.error && (body.error.code || body.error)) || "bad_response" };
    } catch (_) { return { ok: false, error: "offline" }; }
  }

  function toLocalInputValue(rfc3339) {
    if (typeof rfc3339 !== "string" || !rfc3339.trim()) return "";
    var d = new Date(rfc3339);
    if (!Number.isFinite(d.getTime())) return "";
    var pad = function (n) { return String(n).padStart(2, "0"); };
    return d.getFullYear() + "-" + pad(d.getMonth() + 1) + "-" + pad(d.getDate()) +
      "T" + pad(d.getHours()) + ":" + pad(d.getMinutes());
  }

  function localInputToRfc3339(localStr) {
    if (typeof localStr !== "string" || !localStr.trim()) return null;
    var d = new Date(localStr);
    return Number.isFinite(d.getTime()) ? d.toISOString() : null;
  }

  function formatCountdown(secs) {
    if (typeof secs !== "number" || !Number.isFinite(secs) || secs <= 0) return "0m";
    var s = Math.floor(secs);
    var days = Math.floor(s / 86400);
    var hrs = Math.floor((s % 86400) / 3600);
    var mins = Math.floor((s % 3600) / 60);
    if (days > 0) return days + "d " + hrs + "h";
    if (hrs > 0) return hrs + "h " + mins + "m";
    return Math.max(1, mins) + "m";
  }

  function formatBurnGoalBadge(goal, st) {
    if (!goal || !goal.enabled) return { text: "Paused", cls: "fw4-label" };
    if (goal.mode === "by_deadline" && goal.target_reset_at) {
      var deadlineMs = Date.parse(goal.target_reset_at);
      if (Number.isFinite(deadlineMs) && Date.now() >= deadlineMs) {
        return { text: "Expired", cls: "fw4-warn" };
      }
    }
    if (!isObj(st)) return { text: "Unknown meter", cls: "fw4-warn" };
    if (st.status === "burning") {
      var parts = ["Burning"];
      if (goal.mode === "by_deadline" && goal.target_reset_at) {
        var remS = Math.max(0, Math.floor((Date.parse(goal.target_reset_at) - Date.now()) / 1000));
        parts.push(formatCountdown(remS) + " left");
      } else if (typeof st.remaining_secs === "number") {
        parts.push(formatCountdown(st.remaining_secs) + " left");
      }
      if (typeof st.required_pct_per_hour === "number" && Number.isFinite(st.required_pct_per_hour)) {
        parts.push(st.required_pct_per_hour.toFixed(1) + "%/h");
      }
      if (goal.mode === "to_on_pace" && typeof st.current_pct === "number" && typeof st.even_pace_pct === "number") {
        parts.push(st.current_pct + "% / " + st.even_pace_pct + "% pace");
      }
      return { text: parts.join(" · "), cls: "fw4-ok" };
    }
    if (st.status === "met") return { text: "Met", cls: "fw4-ok" };
    if (st.status === "expired") return { text: "Expired", cls: "fw4-warn" };
    if (st.status === "paused") return { text: "Paused", cls: "fw4-label" };
    return { text: "Unknown meter", cls: "fw4-warn" };
  }

  function mountBurnTimeGoals(container, initialGoals, initialStatuses, paceModels) {
    ensureStyle();
    var goals = isObj(initialGoals) ? Object.assign({}, initialGoals) : {};
    if (isDemo()) {
      var stored = lsGet("burn_goals", null);
      if (isObj(stored)) goals = Object.assign({}, goals, stored);
    }
    var statuses = isObj(initialStatuses) ? Object.assign({}, initialStatuses) : {};
    var editingKey = null;
    var busy = false;
    var uid = "fw4-bg-" + hashBase36(String(Math.random()));

    var targetOptions = BURN_GOAL_TARGETS.slice();
    var seenTargets = new Set(targetOptions);
    (Array.isArray(paceModels) ? paceModels : []).forEach(function (row) {
      var m = row && typeof row.model === "string" ? row.model.trim() : "";
      if (m && !seenTargets.has(m)) { seenTargets.add(m); targetOptions.push(m); }
    });
    MODEL_CATALOG.forEach(function (m) {
      if (m && !seenTargets.has(m)) { seenTargets.add(m); targetOptions.push(m); }
    });

    var datalist = h("datalist", { id: uid + "-targets" }, targetOptions.map(function (id) {
      return h("option", { value: id });
    }));
    var targetInput = h("input", {
      type: "text", class: "fw4-input", id: uid + "-target", list: uid + "-targets",
      placeholder: "codex, gemini, claude, or model ID", style: "max-width:220px"
    });
    var modeSelect = h("select", { class: "fw4-select", id: uid + "-mode", style: "max-width:160px" },
      BURN_GOAL_MODES.map(function (m) { return h("option", { value: m[0], text: m[1] }); })
    );
    var deadlineInput = h("input", {
      type: "datetime-local", class: "fw4-input", id: uid + "-deadline", style: "max-width:210px"
    });
    var deadlineLabel = h("span", { class: "fw4-label", text: "Target reset (local)" });
    var deadlineWrap = h("label", { class: "fw4-stack", style: "gap:4px", for: uid + "-deadline" }, [
      deadlineLabel, deadlineInput
    ]);
    var targetPctInput = h("input", {
      type: "number", class: "fw4-input fw4-num", id: uid + "-pct",
      min: "1", max: "100", step: "0.5", props: { value: "95" }
    });
    var noteInput = h("input", {
      type: "text", class: "fw4-input", id: uid + "-note", maxlength: "120",
      placeholder: "Optional note (e.g. banked reset)", style: "max-width:240px"
    });
    var saveBtn = h("button", { type: "submit", class: "fw4-btn fw4-sm fw4-primary", text: "Add Goal" });
    var cancelBtn = h("button", { type: "button", class: "fw4-btn fw4-sm", text: "Cancel", hidden: true });
    var feedback = h("div", { class: "fw4-status fw4-label", role: "status", "aria-live": "polite" });
    var listEl = h("div", { class: "fw4-stack" });

    function syncModeVisibility() {
      var byDeadline = modeSelect.value === "by_deadline";
      var hasOptionalDeadline = !byDeadline && Boolean(deadlineInput.value.trim());
      deadlineWrap.hidden = !byDeadline && !hasOptionalDeadline;
      deadlineInput.required = byDeadline;
      deadlineLabel.textContent = byDeadline ? "Target reset (local)" : "Optional deadline (local)";
    }
    modeSelect.addEventListener("change", syncModeVisibility);
    syncModeVisibility();

    function resetForm() {
      editingKey = null;
      targetInput.value = "";
      targetInput.disabled = false;
      modeSelect.value = "by_deadline";
      deadlineInput.value = "";
      targetPctInput.value = "95";
      noteInput.value = "";
      saveBtn.textContent = "Add Goal";
      cancelBtn.hidden = true;
      syncModeVisibility();
    }
    cancelBtn.addEventListener("click", resetForm);

    async function refreshStatusFromPacing() {
      if (isDemo()) return;
      try {
        var routes = root.V1_ROUTES || (await import("/assets/generated/v1-routes.js")).V1_ROUTES;
        if (!routes || !routes.getPacing) return;
        var res = await root.fetch(routes.getPacing, { cache: "no-store", credentials: "same-origin" });
        if (!res.ok) return;
        var body = await res.json().catch(function () { return null; });
        if (isObj(body && body.pacing && body.pacing.burn_goal_status)) {
          statuses = Object.assign({}, body.pacing.burn_goal_status);
          renderList();
        }
      } catch (_) { /* keep existing status */ }
    }

    async function commitPatch(patchMap, nextLocal, successMsg) {
      if (busy) return;
      busy = true;
      saveBtn.disabled = true;
      feedback.className = "fw4-status fw4-label";
      feedback.textContent = "Saving…";
      try {
        if (isDemo()) {
          goals = nextLocal;
          lsSet("burn_goals", goals);
          feedback.className = "fw4-status fw4-ok";
          feedback.textContent = successMsg + " (demo — live telemetry unavailable).";
          renderList();
          return true;
        }
        var res = await patchToggles({ burn_goals: patchMap });
        if (!res.ok) {
          feedback.className = "fw4-status fw4-bad";
          feedback.textContent = "Not saved — " + (res.error || "error");
          return false;
        }
        goals = isObj(res.burn_goals) ? Object.assign({}, res.burn_goals) : nextLocal;
        feedback.className = "fw4-status fw4-ok";
        feedback.textContent = successMsg;
        renderList();
        refreshStatusFromPacing();
        return true;
      } finally {
        busy = false;
        saveBtn.disabled = false;
      }
    }

    function renderList() {
      clear(listEl);
      var keys = Object.keys(goals).sort();
      if (!keys.length) {
        listEl.appendChild(h("div", { class: "fw4-label", text: "No burn time goals configured." }));
        return;
      }
      keys.forEach(function (key) {
        var g = goals[key];
        if (!isObj(g)) return;
        var badge = formatBurnGoalBadge(g, statuses[key]);
        var modeLabel = g.mode === "to_on_pace" ? "To on pace" : "By deadline";
        var meta = [modeLabel, (Number.isFinite(g.target_pct) ? g.target_pct : 95) + "% target"];
        if (g.target_reset_at) {
          var d = new Date(g.target_reset_at);
          if (Number.isFinite(d.getTime())) {
            meta.push((g.mode === "to_on_pace" ? "until " : "by ") + d.toLocaleString([], { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" }));
          }
        }
        if (g.note) meta.push(g.note);

        var toggleBtn = h("button", {
          type: "button", class: "fw4-btn fw4-sm", text: g.enabled ? "Pause" : "Resume",
          on: {
            click: function () {
              var next = Object.assign({}, goals, { [key]: Object.assign({}, g, { enabled: !g.enabled }) });
              commitPatch({ [key]: { enabled: !g.enabled } }, next, g.enabled ? "Goal paused." : "Goal resumed.");
            }
          }
        });
        var editBtn = h("button", {
          type: "button", class: "fw4-btn fw4-sm", text: "Edit",
          on: {
            click: function () {
              editingKey = key;
              targetInput.value = key;
              targetInput.disabled = true;
              modeSelect.value = g.mode === "to_on_pace" ? "to_on_pace" : "by_deadline";
              deadlineInput.value = toLocalInputValue(g.target_reset_at);
              targetPctInput.value = String(Number.isFinite(g.target_pct) ? g.target_pct : 95);
              noteInput.value = typeof g.note === "string" ? g.note : "";
              saveBtn.textContent = "Update Goal";
              cancelBtn.hidden = false;
              syncModeVisibility();
              feedback.textContent = "Editing " + key + ".";
            }
          }
        });
        var removeBtn = h("button", {
          type: "button", class: "fw4-btn fw4-sm", text: "Remove",
          on: {
            click: async function () {
              var next = Object.assign({}, goals);
              delete next[key];
              var removed = await commitPatch({ [key]: null }, next, "Goal removed.");
              if (removed && editingKey === key) resetForm();
            }
          }
        });
        listEl.appendChild(h("div", { class: "fw4-row", style: "justify-content:space-between;padding:6px 0;border-top:1px solid var(--fw4-bd)" }, [
          h("div", { class: "fw4-stack", style: "gap:2px" }, [
            h("div", { class: "fw4-row" }, [
              h("strong", { text: key }),
              h("span", { class: "fw4-status " + badge.cls, text: badge.text })
            ]),
            h("div", { class: "fw4-label", text: meta.join(" · ") })
          ]),
          h("div", { class: "fw4-row" }, [toggleBtn, editBtn, removeBtn])
        ]));
      });
    }

    var form = h("form", { class: "fw4-stack" }, [
      datalist,
      h("div", { class: "fw4-row", style: "align-items:end" }, [
        h("label", { class: "fw4-stack", style: "gap:4px", for: uid + "-target" }, [
          h("span", { class: "fw4-label", text: "Provider / Model" }), targetInput
        ]),
        h("label", { class: "fw4-stack", style: "gap:4px", for: uid + "-mode" }, [
          h("span", { class: "fw4-label", text: "Mode" }), modeSelect
        ]),
        deadlineWrap,
        h("label", { class: "fw4-stack", style: "gap:4px", for: uid + "-pct" }, [
          h("span", { class: "fw4-label", text: "Target %" }), targetPctInput
        ]),
        h("label", { class: "fw4-stack", style: "gap:4px", for: uid + "-note" }, [
          h("span", { class: "fw4-label", text: "Note" }), noteInput
        ]),
        saveBtn, cancelBtn
      ]),
      feedback
    ]);

    form.addEventListener("submit", async function (ev) {
      ev.preventDefault();
      var key = (editingKey || targetInput.value).trim();
      if (!key || !BURN_GOAL_KEY_RE.test(key) || key.indexOf("..") >= 0 || /^[.:]|[.:]$/.test(key)) {
        feedback.className = "fw4-status fw4-bad";
        feedback.textContent = "Enter a valid provider or model ID (e.g. codex, gemini, gpt-6.3-astra).";
        return;
      }
      var mode = modeSelect.value === "to_on_pace" ? "to_on_pace" : "by_deadline";
      var targetPct = Number(targetPctInput.value);
      if (!Number.isFinite(targetPct) || targetPct < 1 || targetPct > 100) {
        feedback.className = "fw4-status fw4-bad";
        feedback.textContent = "Target % must be between 1 and 100.";
        return;
      }
      var existingGoal = editingKey && isObj(goals[editingKey]) ? goals[editingKey] : null;
      var rawDeadline = deadlineInput.value.trim();
      var rfc3339;
      if (!rawDeadline) {
        rfc3339 = null;
      } else if (existingGoal && existingGoal.target_reset_at && rawDeadline === toLocalInputValue(existingGoal.target_reset_at)) {
        rfc3339 = existingGoal.target_reset_at;
      } else {
        rfc3339 = localInputToRfc3339(rawDeadline);
      }
      if (mode === "by_deadline" && !rfc3339) {
        feedback.className = "fw4-status fw4-bad";
        feedback.textContent = "Pick a valid target reset date and time.";
        return;
      }
      var note = noteInput.value.trim();
      if (note.length > 120 || CONTROL_RE.test(note)) {
        feedback.className = "fw4-status fw4-bad";
        feedback.textContent = "Note must be 120 characters or fewer with no control characters.";
        return;
      }
      var entry = {
        enabled: editingKey && goals[editingKey] ? !!goals[editingKey].enabled : true,
        mode: mode,
        target_reset_at: rfc3339,
        target_pct: targetPct,
        note: note || null
      };
      var next = Object.assign({}, goals, { [key]: entry });
      var saved = await commitPatch({ [key]: entry }, next, editingKey ? "Goal updated." : "Goal saved.");
      if (saved) resetForm();
    });

    var card = h("div", { class: "fw4 fw4-card fw4-stack" }, [
      h("div", { class: "fw4-stack", style: "gap:2px" }, [
        h("strong", { text: "Burn Time Goals" }),
        h("div", { class: "fw4-label", text: "Auto-burn a provider or model until a reset deadline or back to even pace. Disengages automatically when met or expired." })
      ]),
      form,
      listEl
    ]);
    clear(container);
    container.appendChild(card);
    renderList();

    var tickMs = 30000;
    var stopTimer = null;
    function onBurnGoalTick() {
      if (!card.isConnected) {
        if (stopTimer) { stopTimer(); stopTimer = null; }
        return;
      }
      if (root.document && root.document.hidden) return;
      if (Object.keys(goals).length) renderList();
    }
    var startVisibleInterval = typeof root.fwVisibleInterval === "function" ? root.fwVisibleInterval
      : (typeof fwVisibleInterval === "function" ? fwVisibleInterval : null);
    var stopVisibleInterval = typeof root.fwStopInterval === "function" ? root.fwStopInterval
      : (typeof fwStopInterval === "function" ? fwStopInterval : null);
    if (startVisibleInterval) {
      var handle = startVisibleInterval(onBurnGoalTick, tickMs);
      stopTimer = function () {
        if (stopVisibleInterval) stopVisibleInterval(handle);
      };
    } else {
      var timer = null;
      function scheduleNext() {
        if (!card.isConnected) return;
        timer = root.setTimeout(function () {
          timer = null;
          if (!card.isConnected) { teardown(); return; }
          onBurnGoalTick();
          if (!root.document || !root.document.hidden) scheduleNext();
        }, tickMs);
      }
      function onVisChange() {
        if (!card.isConnected) { teardown(); return; }
        if (root.document && root.document.hidden) {
          if (timer != null) { root.clearTimeout(timer); timer = null; }
        } else {
          if (timer != null) { root.clearTimeout(timer); timer = null; }
          onBurnGoalTick();
          scheduleNext();
        }
      }
      function teardown() {
        if (timer != null) { root.clearTimeout(timer); timer = null; }
        if (root.document && typeof root.document.removeEventListener === "function") {
          root.document.removeEventListener("visibilitychange", onVisChange);
        }
      }
      stopTimer = teardown;
      if (root.document && typeof root.document.addEventListener === "function") {
        root.document.addEventListener("visibilitychange", onVisChange);
      }
      if (!root.document || !root.document.hidden) scheduleNext();
    }

    return {
      el: card,
      update: function (nextGoals, nextStatuses) {
        if (isObj(nextGoals)) goals = Object.assign({}, nextGoals);
        if (isObj(nextStatuses)) statuses = Object.assign({}, nextStatuses);
        else if (nextStatuses === null) statuses = {};
        renderList();
      }
    };
  }
