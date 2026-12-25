  function fwsOutputLabel(s) {
    if (s.route === "backlog") return "Backlog · " + (s.backlog_repo || "?");
    if (s.route === "work_thread") return (s.execution_mode === "delegate" ? "Delegate · " : "") + "Dedicated Work Thread";
    if (s.execution_mode) {
      if (s.execution_mode === "direct") return "Direct CLI";
      const prefix = s.execution_mode === "delegate" ? "Delegate · " : "";
      const tid = String(s.target_thread_id || "").trim();
      return prefix + (tid && !/^main-console$/i.test(tid) ? tid : "Dedicated thread");
    }
    if (s.output_thread) return s.output_thread;
    const p = String(s.prompt || "");
    if (/t3_thread_send|2915274ba83b0f4af5c9ccfeeee0060a7c88d1e2a213321ba4801b5ddab895d7/i.test(p)) return "Main Orchestrator (queued)";
    if (/collab\.md/i.test(p)) return "collab.md";
    return "FW Server Log (headless)";
  }

  function wireScheduleRow(row, right, kind, item, name, canRun = true) {
    const menu = () => openScheduleActionMenu(kind, item, canRun);
    const native = kind === "fw", id = native ? item.id : item.thread_id;
    const open = () => {
      if (!id || FWX_W4_DEMO || !window.__fwLoadChatThread) return menu();
      if (native) return window.__fwLoadChatThread("schedule:" + id, null, null, { schedule: item });
      window.__fwLoadChatThread("t3:" + id, null, { id, title: name, status: item.last_run_status });
    };
    if (native && canRun && !FWX_W4_DEMO && ScheduleRun.eligible(item)) {
      row.dataset.runSchedule = id;
      const run = fwsBtn("Run now", "", ev => {
        ev.stopPropagation();
        fwsRun(id, name, run);
      }, "Run now · " + name);
      right.appendChild(run);
    }
    right.appendChild(fwsBtn("⋯", "", ev => { ev.stopPropagation(); menu(); }, "Actions for " + name));
    row.addEventListener("click", open);
    row.addEventListener("keydown", ev => {
      if (ev.target === row && (ev.key === "Enter" || ev.key === " ")) { ev.preventDefault(); open(); }
    });
  }
  function openScheduleActionMenu(kind, item, canRun = true) {
    let dlg = $("fwSchedMenuDialog");
    if (!dlg) {
      dlg = document.createElement("dialog");
      dlg.id = "fwSchedMenuDialog";
      dlg.className = "fws-dialog";
      dlg.addEventListener("click", (e) => { if (e.target === dlg) dlg.close(); });
      document.body.appendChild(dlg);
    }
    dlg.replaceChildren();
    const isFw = kind === "fw";
    const name = String(isFw ? (item.name || item.id) : (item.title || item.task_id || "task"));
    const running = isFw ? (item.running || item.last_run_status === "running") : (item.last_run_status === "running");
    const stv = isFw ? fwsDisplayStatus(item, !canRun) : (running ? ["amber", "RUNNING"] : !item.enabled ? ["", "PAUSED"] : item.last_run_status === "failed" ? ["bad", "FAILED"] : ["ok", "ACTIVE"]);

    const wrap = el("div", "fws-form");
    const head = el("div", "fws-dlg-head");
    const titleWrap = el("div", "");
    titleWrap.style.cssText = "display:flex;align-items:center;gap:8px;min-width:0;flex:1;";
    titleWrap.append(el("strong", "fws-dlg-title", name), el("span", "tag mono " + stv[0], stv[1]));
    head.append(titleWrap, fwsBtn("Close", "", () => dlg.close(), "Close"));
    wrap.appendChild(head);

    const fwOn = fwsEnabled(item);
    const fwNext = fwsIsoFrom(item.next_run_at, item.next_run_at_ms);
    const fwLast = fwsIsoFrom(item.last_run_at, item.last_run_at_ms);
    const metaLines = isFw
      ? [
          "Output: " + fwsOutputLabel(item),
          "Cadence: " + fwsCadenceLabel(item) + " · Provider: " + (item.provider || "auto") + (item.model ? " · Model: " + item.model : ""),
          "Next run: " + (fwOn ? (fwsWhenAbs(fwNext) + " (" + when(fwNext) + ")") : "paused"),
          "Runs: " + (Number(item.run_count) || 0) + (fwLast ? " · Last: " + fwsWhenAbs(fwLast) + " (" + when(fwLast) + ")" : "")
        ]
      : [
          "Output: " + (item.output_thread || (item.thread_mode === "new_thread" ? "New thread per run" : "Bound thread")),
          "Cadence: " + t3SchedLabel(item.schedule || {}),
          "Next run: " + (item.enabled ? (item.next_run_at ? fwsWhenAbs(item.next_run_at) + " (" + when(item.next_run_at) + ")" : "—") : "paused"),
          "Runs: " + (Number(item.run_count) || 0) + (item.last_run_at ? " · Last: " + fwsWhenAbs(item.last_run_at) + " (" + when(item.last_run_at) + ")" : "")
        ];
    const metaBox = el("div", "fws-menu-meta mono");
    metaLines.forEach((line) => metaBox.appendChild(el("div", "", line)));
    wrap.appendChild(metaBox);

    const failed = stv[1] === "FAILED";
    const summaryText = !isFw ? item.last_run_error :
      ["QUEUED", "RUNNING"].includes(stv[1]) ? "" :
      failed ? ScheduleRun.failure(item.run_history?.at(-1)?.summary || item.last_outcome || item.last_run_summary) :
      item.last_run_summary || item.last_outcome;
    if (summaryText) {
      const sum = el("div", "fws-summary", String(summaryText));
      if (failed || !isFw) sum.dataset.tone = "bad";
      wrap.appendChild(sum);
    }

    const acts = el("div", "fws-menu-actions");
    if (isFw) {
      const toggle = fwsBtn(fwOn ? "Pause" : "Resume", fwOn ? "" : "is-accent", async () => {
        const nextStatus = fwOn ? "paused" : "active";
        if (await fwsAction(toggle, "PATCH", "/" + encodeURIComponent(item.id), { status: nextStatus }, fwOn ? "Paused “" + name + "”" : "Resumed “" + name + "”")) dlg.close();
      });
      const run = fwsBtn("Run now", "", () => fwsRun(item.id, name, run, dlg));
      run.disabled = !canRun || FWX_W4_DEMO || !ScheduleRun.eligible(item);
      const edit = fwsBtn("Edit", "", () => { dlg.close(); fwsOpenDialog(item); });
      const del = fwsBtn("Delete", "is-danger", async () => {
        if (!ScheduleRun.confirmDelete(name)) return;
        if (await fwsAction(del, "DELETE", "/" + encodeURIComponent(item.id), undefined, "Deleted “" + name + "”")) dlg.close();
      });
      acts.append(toggle, run, edit, del);
    } else if (!isFw && !T3S.writable) {
      acts.appendChild(el("div", "fws-hint", T3S.roNote));
    } else if (item.task_id && !FWX_W4_DEMO) {
      const id = item.task_id;
      const toggle = fwsBtn(item.enabled ? "Pause" : "Resume", item.enabled ? "" : "is-accent", async () => {
        if (await t3Action(toggle, "PATCH", id, { enabled: !item.enabled }, item.enabled ? "Paused “" + name + "”" : "Resumed “" + name + "” (T3 picks it up within 10 min)")) dlg.close();
      });
      const edit = fwsBtn("Edit", "", () => { dlg.close(); t3OpenEdit(id, edit); });
      const del = fwsBtn("Delete", "is-danger", async () => {
        if (!window.confirm("Delete T3 scheduled task “" + name + "”?\n\nIt is removed from T3 Code. A backup of the row is kept in Fleet Watch's backups folder.")) return;
        if (await t3Action(del, "DELETE", id, undefined, "Deleted “" + name + "”")) dlg.close();
      });
      if (running) [toggle, edit, del].forEach((b) => { b.disabled = true; });
      acts.append(toggle, edit, del);
    }
    wrap.appendChild(acts);
    dlg.appendChild(wrap);
    try { dlg.showModal(); } catch (_) { dlg.open = true; }
  }

  function renderFws(st, force) {
    const card = $("fwW4Sched");
    if (!card) return;
    const list = card.querySelector(".fws-list");
    const tag = card.querySelector(".fws-tag");
    if (!list || !tag) return;
    const items = st && Array.isArray(st.items) ? st.items : (st && Array.isArray(st.schedules) ? st.schedules : null);
    const sched = st && typeof st.scheduler === "object" ? st.scheduler : null, idle = !!(sched && sched.executes === false);
    const sig = items ? JSON.stringify([items, sched]) : "none";
    if (!force && sig === FWS.sig && list.childElementCount) return; // keep buttons stable between identical ticks
    FWS.sig = sig;
    list.replaceChildren();
    if (!items) { tag.textContent = "unavailable"; tag.className = "tag mono fws-tag"; list.appendChild(el("div", "section-sub", "FW schedule store unavailable.")); return; }
    const on = items.filter((i) => fwsEnabled(i)).length;
    tag.textContent = on + "/" + items.length + (idle ? " enabled · not running" : " active");
    tag.className = "tag mono fws-tag " + (idle ? "amber" : on ? "ok" : "");
    if (idle) list.appendChild(el("div", "section-sub", "Saved but NOT running: scheduler is " + String(sched.mode || "inactive").replace(/_/g, " ") + ". " + String(sched.reason || "")));
    if (!items.length) { list.appendChild(el("div", "section-sub", "No FW schedules yet. Tap “+ New Schedule” to add a recurring prompt.")); return; }
    const isCoreLoop = (s) => {
      const n = String(s.name || "").toLowerCase();
      return /^(15-min sync|hourly auto-sync|daily disk|daily morning review|daily coach loop|30m daemon|6h staged|12h refresh|clean old merged worktrees|notify once at 5 colab)/.test(n);
    };
    const renderRow = (s) => {
      const name = String(s.name || s.id);
      const isOn = fwsEnabled(s);
      const nextIso = fwsIsoFrom(s.next_run_at, s.next_run_at_ms);
      const stv = fwsDisplayStatus(s, idle);
      const row = el("div", "list-row fws-compact-row");
      row.dataset.id = s.id;
      row.setAttribute("role", "button");
      row.tabIndex = 0;
      const main = el("div", "list-row-main");
      main.appendChild(el("div", "list-row-title", name));
      main.appendChild(el("div", "list-row-sub mono",
        fwsCadenceLabel(s) + " · → " + fwsOutputLabel(s) +
        " · " + (isOn ? ("next " + when(nextIso)) : "paused")));
      const right = el("div", "fws-compact-right");
      right.appendChild(el("span", "tag mono " + stv[0], stv[1]));
      if (stv[1] === "FAILED") {
        main.appendChild(el("div", "list-row-sub", ScheduleRun.failure(s.run_history?.at(-1)?.summary || s.last_outcome)));
      }
      const retry = globalThis.ScheduleState?.retryLabel(s);
      if (retry) main.appendChild(el("div", "list-row-sub", retry));
      const sw = document.createElement("button");
      sw.type = "button";
      sw.className = "hw-toggle";
      sw.setAttribute("role", "switch");
      sw.setAttribute("aria-checked", String(isOn));
      sw.setAttribute("aria-label", (isOn ? "Pause " : "Resume ") + name);
      sw.addEventListener("click", (ev) => {
        ev.stopPropagation();
        const nextEnabled = !isOn;
        sw.setAttribute("aria-checked", String(nextEnabled));
        fwsAction(sw, "PATCH", "/" + encodeURIComponent(s.id), { status: nextEnabled ? "active" : "paused" }, nextEnabled ? "Resumed “" + name + "”" : "Paused “" + name + "”");
      });
      if (s.status !== "completed" && !s.auto_retire) right.appendChild(sw);
      row.append(main, right);
      wireScheduleRow(row, right, "fw", s, name, !idle);
      return row;
    };
    const validItems = items.filter((s) => s && typeof s === "object" && typeof s.id === "string");
    const coreLoops = validItems.filter(isCoreLoop);
    const customScheds = validItems.filter((s) => !isCoreLoop(s));
    if (coreLoops.length) {
      const hdr = el("div", "section-sub mono", "24/7 AUTOPILOT LOOPS · INTEGRAL FW SERVICES (" + coreLoops.filter(fwsEnabled).length + "/" + coreLoops.length + " ON)");
      hdr.style.cssText = "font-size:10.5px;letter-spacing:0.06em;margin:4px 0 2px;opacity:0.78;";
      list.appendChild(hdr);
      coreLoops.forEach((s) => list.appendChild(renderRow(s)));
    }
    if (customScheds.length) {
      const hdr = el("div", "section-sub mono", "CUSTOM SCHEDULED PROMPTS (" + customScheds.filter(fwsEnabled).length + "/" + customScheds.length + " ON)");
      hdr.style.cssText = "font-size:10.5px;letter-spacing:0.06em;margin:10px 0 2px;opacity:0.78;";
      list.appendChild(hdr);
      customScheds.forEach((s) => list.appendChild(renderRow(s)));
    }
  }
  function fwsField(labelText, control, hint) {
    // div (not <label>) so clicking the caption never activates a nested button
    const wrap = el("div", "fws-field");
    const cap = el("span", "fws-label", labelText);
    cap.id = "fwsCap" + (++fwsField.n);
    control.setAttribute("aria-labelledby", cap.id);
    wrap.appendChild(cap);
    wrap.appendChild(control);
    if (hint) wrap.appendChild(hint);
    return wrap;
  }
  fwsField.n = 0;
