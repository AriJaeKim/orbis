  /* ═════════ 7a. T3 CODE SCHEDULES — pause / resume / edit / delete (writes T3's own scheduled_tasks rows) ═════════ */
  const T3S = {
    writable: false, /* daemon has no T3 schedule write route; /v1/live is read-only */
    roNote: "Read-only: this daemon has no T3 schedule write route. Edit, pause or delete in T3 Code.",
    liveApi: "/v1/live?refresh=1",
    titleMax: 200, promptMax: 32000, minEveryMs: 60000, maxEveryMs: 366 * 86400000,
    units: [["min", 60000], ["hours", 3600000], ["days", 86400000]],
    days: ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"],
    timingNote: "Pause takes effect at once. Resume and schedule changes reach T3's scheduler within 10 minutes.",
    sig: "", editing: null
  };
  function t3SchedLabel(s) {
    s = s || {};
    if (s.type === "fixed_time") return "daily at " + (s.time_of_day || "?");
    if (s.type === "once") return "once";
    if (s.type === "webhook") return "webhook trigger";
    return every(s.every_ms);
  }
  function t3Toast(msg, tone) {
    const card = $("fwW4Sched");
    const n = card && card.querySelector(".t3s-msg");
    if (!n) return;
    n.textContent = msg || "";
    n.dataset.tone = tone || "";
    clearTimeout(t3Toast.t);
    if (msg) t3Toast.t = setTimeout(() => { n.textContent = ""; n.dataset.tone = ""; }, 8000);
  }
  async function t3Call() { throw new Error(T3S.roNote); }
  function t3ErrText(code) {
    const map = {
      task_running: "This task is running right now. Try again when the run finishes.",
      concurrent_update: "T3 changed this task at the same moment. Refresh and try again.",
      t3_db_busy: "T3's database is busy. Try again in a few seconds.",
      prompt_contains_masked_secret: "The prompt still has a [redacted] mask in it. Put the real value back, or leave the prompt unchanged.",
      webhook_type_change_unsupported: "Webhook tasks can't switch schedule type here. Change it in T3 Code.",
      invalid_every_ms: "Interval must be between 1 minute and 366 days.",
      invalid_time_of_day: "Pick a valid time of day.",
      invalid_run_at: "Pick a valid date and time.",
      not_found: "That task no longer exists in T3."
    };
    return map[code] || code;
  }
  async function t3Refresh() {
    try {
      const res = await fetch(T3S.liveApi, { cache: "no-store" });
      const data = await res.json();
      if (data && data.scheduled_tasks) renderSched(data.scheduled_tasks, true);
    } catch (_) { /* next live tick re-renders */ }
  }
  async function t3Action(btn, method, id, body, okMsg) {
    if (btn) btn.disabled = true;
    try {
      await t3Call(method, id, body);
      t3Toast(okMsg, "ok");
      await t3Refresh();
      return true;
    } catch (err) {
      t3Toast(err.message, "bad");
      if (btn) btn.disabled = false;
      return false;
    }
  }
  function renderSched(st, force) {
    const card = $("fwW4Sched");
    if (!card) return;
    const list = card.querySelector(".fw4-sched-list");
    const tag = card.querySelector(".fw4-sched-tag");
    if (!list || !tag) return;
    const items = st && Array.isArray(st.items) ? st.items.slice(0, CFG.schedMax) : null;
    const sig = items ? JSON.stringify(items) : "none";
    if (!force && sig === T3S.sig && list.childElementCount) return; // keep buttons stable between identical ticks
    T3S.sig = sig;
    list.replaceChildren();
    if (!items) { tag.textContent = "unavailable"; tag.className = "tag mono fw4-sched-tag"; list.appendChild(el("div", "section-sub", "No scheduled-task data yet.")); return; }
    const total = typeof st.count === "number" ? st.count : items.length;
    const on = typeof st.enabled_count === "number" ? st.enabled_count : items.filter((i) => i && i.enabled).length;
    tag.textContent = on + "/" + total + " enabled";
    tag.className = "tag mono fw4-sched-tag " + (on ? "ok" : "");
    if (!items.length) { list.appendChild(el("div", "section-sub", "No T3 Code scheduled tasks.")); return; }
    items.forEach((it) => {
      if (!it || typeof it !== "object") return;
      const id = typeof it.task_id === "string" ? it.task_id : "";
      const name = String(it.title || id || "task");
      const running = it.last_run_status === "running";
      const stv = running ? ["amber", "RUNNING"] : !it.enabled ? ["", "PAUSED"] : it.last_run_status === "failed" ? ["bad", "FAILED"] : ["ok", "ACTIVE"];
      const sched = it.schedule || {};
      const row = el("div", "list-row fws-compact-row");
      row.setAttribute("role", "button");
      row.tabIndex = 0;
      const main = el("div", "list-row-main");
      main.appendChild(el("div", "list-row-title", name));
      const outThread = it.output_thread || (it.thread_mode === "new_thread" ? "New thread" : "Bound thread");
      main.appendChild(el("div", "list-row-sub mono",
        t3SchedLabel(sched) + " · → " + outThread + " · " + (it.enabled ? (it.next_run_at ? "next " + when(it.next_run_at) : "scheduled") : "paused")));
      const right = el("div", "fws-compact-right");
      right.appendChild(el("span", "tag mono " + stv[0], stv[1]));
      if (id && T3S.writable && !FWX_W4_DEMO) {
        const sw = document.createElement("button");
        sw.type = "button";
        sw.className = "hw-toggle";
        sw.setAttribute("role", "switch");
        sw.setAttribute("aria-checked", String(!!it.enabled));
        sw.setAttribute("aria-label", (it.enabled ? "Pause " : "Resume ") + name);
        if (running) sw.disabled = true;
        sw.addEventListener("click", (ev) => {
          ev.stopPropagation();
          t3Action(sw, "PATCH", id, { enabled: !it.enabled }, it.enabled ? "Paused “" + name + "”" : "Resumed “" + name + "” (T3 picks it up within 10 min)");
        });
        right.appendChild(sw);
      }
      row.append(main, right);
      wireScheduleRow(row, right, "t3", it, name);
      list.appendChild(row);
    });
  }
  function t3LocalInput(iso) {
    const t = Date.parse(iso || "");
    if (!Number.isFinite(t)) return "";
    const d = new Date(t);
    const p = (n) => String(n).padStart(2, "0");
    return d.getFullYear() + "-" + p(d.getMonth() + 1) + "-" + p(d.getDate()) + "T" + p(d.getHours()) + ":" + p(d.getMinutes());
  }
  function t3BuildDialog() {
    let dlg = $("fwT3SchedDialog");
    if (dlg) return dlg;
    dlg = document.createElement("dialog");
    dlg.id = "fwT3SchedDialog";
    dlg.className = "fws-dialog";
    const form = el("form", "fws-form");
    form.method = "dialog";
    form.noValidate = true;
    const head = el("div", "fws-dlg-head");
    head.append(el("strong", "fws-dlg-title", "Edit T3 Scheduled Task"), fwsBtn("Close", "", () => dlg.close(), "Close"));

    const name = el("input", "fws-input");
    name.type = "text"; name.maxLength = T3S.titleMax; name.autocomplete = "off";

    const kindWrap = el("div", "fws-seg");
    kindWrap.setAttribute("role", "radiogroup");
    const kindBtns = {};
    [["interval", "Interval"], ["fixed_time", "Daily time"], ["once", "Once"]].forEach(([k, lbl]) => {
      const b = fwsBtn(lbl, "", () => setKind(k));
      b.setAttribute("role", "radio");
      kindBtns[k] = b;
      kindWrap.appendChild(b);
    });
    const webhookNote = el("div", "fws-hint", "Webhook-triggered task. The trigger stays as it is; you can edit the title, prompt and enabled state.");

    const intRow = el("div", "fws-inline");
    const num = el("input", "fws-input fws-num");
    num.type = "number"; num.min = "1"; num.step = "1"; num.inputMode = "numeric";
    num.setAttribute("aria-label", "Interval amount");
    const unit = el("select", "fws-input");
    unit.setAttribute("aria-label", "Interval unit");
    T3S.units.forEach(([lbl, ms]) => { const o = el("option", "", lbl); o.value = String(ms); unit.appendChild(o); });
    intRow.append(el("span", "fws-label-inline", "Every"), num, unit);

    const timeRow = el("div", "stack t3s-time-row");
    const tod = el("input", "fws-input t3s-time");
    tod.type = "time"; tod.setAttribute("aria-label", "Time of day (this PC's local time)");
    const dayWrap = el("div", "t3s-days");
    const dayBoxes = T3S.days.map((d, i) => {
      const lab = el("label", "fws-check t3s-day");
      const cb = el("input");
      cb.type = "checkbox"; cb.value = String(i);
      lab.append(cb, el("span", "", d));
      dayWrap.appendChild(lab);
      return cb;
    });
    timeRow.append(tod, dayWrap);

    const onceRow = el("div", "fws-inline");
    const runAt = el("input", "fws-input");
    runAt.type = "datetime-local"; runAt.setAttribute("aria-label", "Run once at (local time)");
    onceRow.append(runAt);

    const prompt = el("textarea", "fws-input fws-prompt");
    prompt.rows = 8;
    const promptHint = el("span", "fws-hint mono", "");
    const enabled = el("input");
    enabled.type = "checkbox";
    const enWrap = el("label", "fws-check");
    enWrap.append(enabled, el("span", "", "Enabled (runs automatically)"));
    const note = el("div", "fws-hint", T3S.timingNote);
    const err = el("div", "fws-err", "");
    err.setAttribute("role", "alert");
    const foot = el("div", "fws-dlg-foot");
    const save = el("button", "fws-btn is-accent", "Save");
    save.type = "submit";
    foot.append(fwsBtn("Cancel", "", () => dlg.close()), save);

    const schedField = fwsField("Schedule", kindWrap);
    form.append(head, fwsField("Title", name), schedField, webhookNote, intRow, timeRow, onceRow,
      fwsField("Prompt", prompt, promptHint), enWrap, note, err, foot);
    dlg.appendChild(form);
    document.body.appendChild(dlg);
    dlg.addEventListener("click", (ev) => { if (ev.target === dlg) dlg.close(); });

    let kind = "interval";
    let orig = null;
    function setKind(k) {
      kind = k;
      Object.entries(kindBtns).forEach(([key, b]) => { b.classList.toggle("is-accent", key === k); b.setAttribute("aria-checked", key === k ? "true" : "false"); });
      const hook = k === "webhook";
      schedField.hidden = hook;
      webhookNote.hidden = !hook;
      intRow.hidden = k !== "interval";
      timeRow.hidden = k !== "fixed_time";
      onceRow.hidden = k !== "once";
    }
    function updateHint() {
      const n = prompt.value.length;
      promptHint.textContent = n + " / " + T3S.promptMax + " characters" + (orig && orig.prompt_masked ? " · secrets are masked; leave the prompt unchanged to keep them" : "");
      promptHint.dataset.tone = n > T3S.promptMax ? "bad" : "";
    }
    prompt.addEventListener("input", updateHint);
    function canonical(s) {
      if (!s || typeof s !== "object") return "";
      if (s.type === "interval") return JSON.stringify({ type: "interval", everyMs: s.everyMs });
      if (s.type === "fixed_time") {
        const days = Array.isArray(s.weekdays) ? Array.from(new Set(s.weekdays)).sort((a, b) => a - b) : [];
        const o = { type: "fixed_time", timeOfDay: s.timeOfDay };
        if (days.length && days.length < 7) o.weekdays = days;
        return JSON.stringify(o);
      }
      if (s.type === "once") { const t = Date.parse(s.runAt); return JSON.stringify({ type: "once", at: Number.isFinite(t) ? Math.floor(t / 60000) : null }); }
      return JSON.stringify({ type: s.type });
    }
    function buildSchedule() {
      if (kind === "interval") {
        const n = Math.floor(Number(num.value));
        const ms = Number.isFinite(n) ? n * Number(unit.value) : 0;
        if (ms < T3S.minEveryMs || ms > T3S.maxEveryMs) throw new Error("Interval must be between 1 minute and 366 days.");
        return { type: "interval", everyMs: ms };
      }
      if (kind === "fixed_time") {
        if (!/^\d{2}:\d{2}$/.test(tod.value)) throw new Error("Pick a time of day.");
        const days = dayBoxes.filter((b) => b.checked).map((b) => Number(b.value));
        if (!days.length) throw new Error("Pick at least one day.");
        const o = { type: "fixed_time", timeOfDay: tod.value };
        if (days.length < 7) o.weekdays = days;
        return o;
      }
      if (kind === "once") {
        const t = Date.parse(runAt.value);
        if (!Number.isFinite(t)) throw new Error("Pick a date and time.");
        if (enabled.checked && t <= Date.now()) throw new Error("Pick a time in the future, or untick Enabled.");
        return { type: "once", runAt: new Date(t).toISOString() };
      }
      return null;
    }

    form.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      err.textContent = "";
      if (!orig) return;
      const patch = {};
      try {
        const title = name.value.trim();
        if (!title) throw new Error("Title is required.");
        if (title !== String(orig.title || "")) patch.title = title;
        if (prompt.value.trim() !== String(orig.prompt || "").trim()) {
          if (!prompt.value.trim()) throw new Error("Prompt is required.");
          if (prompt.value.length > T3S.promptMax) throw new Error("Prompt is over " + T3S.promptMax + " characters.");
          patch.prompt = prompt.value;
        }
        if (enabled.checked !== !!orig.enabled) patch.enabled = enabled.checked;
        if (kind !== "webhook") {
          const sched = buildSchedule();
          if (canonical(sched) !== canonical(orig.schedule)) patch.schedule = sched;
        }
      } catch (e) { err.textContent = e.message; return; }
      if (!Object.keys(patch).length) { dlg.close(); t3Toast("No changes to save.", ""); return; }
      save.disabled = true;
      try {
        await t3Call("PATCH", T3S.editing, patch);
        dlg.close();
        t3Toast("Saved “" + (patch.title || orig.title) + "”. " + T3S.timingNote, "ok");
        await t3Refresh();
      } catch (e) {
        err.textContent = "Save failed: " + e.message;
      } finally {
        save.disabled = false;
      }
    });

    dlg.t3Load = function (task) {
      orig = task;
      T3S.editing = task.task_id;
      err.textContent = "";
      name.value = String(task.title || "");
      prompt.value = String(task.prompt || "");
      enabled.checked = !!task.enabled;
      const s = task.schedule || {};
      const ms = Number(s.everyMs) > 0 ? Number(s.everyMs) : 3600000;
      const best = T3S.units.slice().reverse().find(([, u]) => ms % u === 0) || T3S.units[0];
      unit.value = String(best[1]);
      num.value = String(Math.max(1, Math.round(ms / best[1])));
      tod.value = typeof s.timeOfDay === "string" ? s.timeOfDay : "09:00";
      const days = Array.isArray(s.weekdays) && s.weekdays.length ? s.weekdays : [0, 1, 2, 3, 4, 5, 6];
      dayBoxes.forEach((b) => { b.checked = days.includes(Number(b.value)); });
      runAt.value = t3LocalInput(s.runAt) || t3LocalInput(new Date(Date.now() + 3600000).toISOString());
      setKind(["interval", "fixed_time", "once", "webhook"].includes(s.type) ? s.type : "interval");
      updateHint();
    };
    return dlg;
  }
  async function t3OpenEdit(id, btn) {
    if (btn) btn.disabled = true;
    try {
      const data = await t3Call("GET", id);
      const dlg = t3BuildDialog();
      dlg.t3Load(data.task);
      try { dlg.showModal(); } catch (_) { dlg.open = true; }
      const first = dlg.querySelector(".fws-input");
      if (first) setTimeout(() => first.focus(), 30);
    } catch (err) {
      t3Toast("Couldn't open the task: " + err.message, "bad");
    } finally {
      if (btn) btn.disabled = false;
    }
  }
  /* ═════════ 7b. FW-NATIVE SCHEDULES — create / edit / pause / run / delete ═════════ */
  const FWS = {
    api: "/v1/schedules",
    providers: ["auto", "bonsai", "claude", "codex", "gemini", "colab", "ollama"],
    providerLabels: { auto: "Auto (Bonsai → Ollama, zero-quota)", bonsai: "Bonsai (local)", claude: "Claude CLI", codex: "Codex CLI", gemini: "Gemini CLI", colab: "Colab Qwen",
      ollama: "Ollama (local)" },
    units: [["min", 60], ["hours", 3600], ["days", 86400]],
    presets: [["", "Presets…"], ["*/15 * * * *", "Every 15 min"], ["0 * * * *", "Hourly"], ["0 9 * * *", "Daily 9:00"], ["0 9 * * 1-5", "Weekdays 9:00"], ["0 9 * * 1",
      "Mondays 9:00"], ["0 0 1 * *", "1st of month"]],
    nameMax: 96, promptMaxBytes: 8192, minEverySecs: 60, previewDebounceMs: 350, requestTimeoutMs: 15000,
    sig: "", editing: null, previewTimer: 0, previewSeq: 0
  };
  function fwsWhenAbs(iso) {
    if (!iso) return "—";
    const t = Date.parse(iso);
    if (!Number.isFinite(t)) return "—";
    return new Date(t).toLocaleString([], { weekday: "short", month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
  }
  function fwsEnabled(s) {
    if (!s || typeof s !== "object") return false;
    if (typeof s.enabled === "boolean") return s.enabled;
    return String(s.status || "").toLowerCase() === "active";
  }
  function fwsIsoFrom(iso, ms) {
    if (iso) return iso;
    const n = Number(ms);
    return Number.isFinite(n) && n > 0 ? new Date(n).toISOString() : null;
  }
  function fwsCadenceLabel(s) {
    if (s && s.cadence && typeof s.cadence === "object") {
      if (s.cadence.kind === "cron") return "cron " + (s.cadence.expression || "?");
      if (s.cadence.kind === "interval") return every((Number(s.cadence.interval_secs) || 0) * 1000);
      if (s.cadence.kind === "once") return "once";
    }
    if (s.cadence === "cron") return "cron " + (s.cron || "?");
    return every((Number(s.every_secs) || 0) * 1000);
  }
  function fwsBtn(label, cls, onClick, title) {
    const b = el("button", "fws-btn " + (cls || ""), label);
    b.type = "button";
    if (title) { b.title = title; b.setAttribute("aria-label", title); }
    b.addEventListener("click", onClick);
    return b;
  }
  async function fwsCall(method, path, body) {
    const opts = { method, credentials: "same-origin", cache: "no-store", headers: {} };
    if (body !== undefined) { opts.headers["Content-Type"] = "application/json"; opts.body = JSON.stringify(body); }
    if (window.AbortSignal?.timeout) opts.signal = window.AbortSignal.timeout(FWS.requestTimeoutMs);
    const res = await fetch(FWS.api + (path || ""), opts);
    let data = null;
    try { data = await res.json(); } catch (_) { data = null; }
    if (!res.ok || !data || data.ok === false) {
      throw new Error(ScheduleRun.detail(data?.error) || "HTTP " + res.status);
    }
    return data;
  }
  function fwsToast(msg, tone) {
    const card = $("fwW4Sched");
    const n = card && card.querySelector(".fws-msg");
    if (!n) return;
    n.textContent = msg || "";
    n.dataset.tone = tone || "";
    clearTimeout(fwsToast.t);
    if (msg) fwsToast.t = setTimeout(() => { n.textContent = ""; n.dataset.tone = ""; }, 6000);
  }
  async function fwsRefresh() {
    try { renderFws(await fwsCall("GET", ""), true); } catch (err) { fwsToast("Refresh failed: " + err.message, "bad"); }
  }
  async function fwsAction(btn, method, path, body, okMsg) {
    if (btn) btn.disabled = true;
    try {
      await fwsCall(method, path, body);
      if (okMsg) fwsToast(okMsg, "ok");
      await fwsRefresh();
      return true;
    } catch (err) {
      fwsToast(err.message, "bad");
      if (btn) btn.disabled = false;
      return false;
    }
  }
  function fwsStatus(s) {
    const status = ScheduleRun.state(s);
    if (["queued", "running", "pending"].includes(status)) return ["amber", status.toUpperCase()];
    if (s.status === "completed") return ["", "COMPLETED"];
    if (status === "failed") return ["bad", "FAILED"];
    if (!fwsEnabled(s)) return ["", "PAUSED"];
    if (status === "skipped") return ["amber", "SKIPPED"];
    if (status === "succeeded") return ["ok", "SUCCEEDED"];
    return ["ok", "ACTIVE"];
  }
  function fwsDisplayStatus(s, idle) {
    return (fwsEnabled(s) && idle) ? ["amber", "NOT RUNNING"] : fwsStatus(s);
  }
  async function fwsRun(id, name, btn, dlg) {
    if (!id || ScheduleRun.inFlight.has(id)) return;
    ScheduleRun.inFlight.add(id);
    if (btn) btn.disabled = true;
    const path = "/" + encodeURIComponent(id);
    let admitted = false;
    try {
      const receipt = await fwsCall("POST", path + "/run", {});
      admitted = true;
      dlg?.close();
      const report = (status, reason) => {
        const msg = ScheduleRun.message(name, status, reason);
        if (status === "running") fwsRefresh();
        fwsToast(msg, reason ? "bad" : status === "succeeded" ? "ok" : "");
        window.showToast?.(msg);
      };
      await fwsRefresh();
      await ScheduleRun.track(receipt, async () => (await fwsCall("GET", path)).schedule, report);
    } catch (err) {
      const uncertain = admitted || err.name === "TimeoutError" || err.name === "TypeError";
      const msg = (uncertain ? "Run result unconfirmed · " : "Run Now failed · ") + err.message;
      fwsToast(msg, "bad");
      window.showToast?.(msg);
    } finally {
      ScheduleRun.inFlight.delete(id);
      if (btn) btn.disabled = false;
      await fwsRefresh();
    }
  }
  window.__fwRunNativeSchedule = fwsRun;
