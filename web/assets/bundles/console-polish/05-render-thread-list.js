  function renderThreadList(items, isSearch) {
    if (typeof syncScheduledSortBarVisibility === "function") syncScheduledSortBarVisibility(Boolean(isSearch));
    if (activeFilter === "t3") return;
    if (pendingThreadPress?.isPressing()) return;
    renderedThreads.clear();
    const runningIds = collectRunningIdSet();
    const viewingArchive = activeFilter === "archived";
    const external = window.__fwT3Threads || [];
    if (!isSearch && (activeFilter === "all" || viewingArchive)) {
      // Ordinary bridge conversations have their own recent cards and T3 tab.
      // A linked thread may also be present in the native response.
      const base = viewingArchive ? archivedThreads : (items || []);
      const shown = new Set(base.map(t => t?.thread_id || t?.id));
      const childParents = new Set(base.map(t => t?.parent_thread_id).filter(Boolean));
      items = base.concat(external.filter(t => !shown.has(t.id) &&
        (viewingArchive || t.pinned || childParents.has(t.id) || window.FW_PROJECTS_API?.forThread(t.id))));
    }
    const persistedById = new Map(
      allThreads.concat(archivedThreads, external).map((thread) => [String(thread.thread_id || thread.id || ""), thread])
    );
    let filtered;
    if (!isSearch && activeFilter === "scheduled") {
      filtered = collectScheduledItems();
    } else if (!isSearch && activeFilter === "running") {
      filtered = collectRunningItems();
    } else if (!isSearch && activeFilter === "completed") {
      filtered = collectCompletedItems(items || []);
    } else {
      filtered = (items || []).map((t) => {
        if (!t || typeof t !== "object") return t;
        const tid = String(t.thread_id || t.id || "");
        const rawSt = normStatus(t);
        const isRun = isRunningStatus(rawSt) || (tid && runningIds.has(tid));
        const derivedSt = isRun ? "running" : (rawSt || (isScheduledThreadRecord(t) ? "scheduled" : "completed"));
        return Object.assign({}, t, {
          status: derivedSt,
          source: formatThreadSource(t)
        });
      });
      if (!isSearch) {
        filtered.sort((a, b) => {
          const ar = isRunningStatus(normStatus(a)) ? 0 : 1;
          const br = isRunningStatus(normStatus(b)) ? 0 : 1;
          return ar - br;
        });
      }
    }
    filtered = filtered.filter((item) => {
      if (!item) return false;
      const persisted = persistedById.get(String(item.thread_id || item.id || ""));
      if (!isSearch && (isMainConsoleThread(item) || isMainConsoleThread(persisted))) return false;
      return Boolean(persisted ? persisted.archived : item.archived) === viewingArchive;
    });
    if (!isSearch && !viewingArchive && activeFilter !== "scheduled") {
      const hasSubs = filtered.some((item) => String(item.thread_id || item.id || "") === "subs-console");
      if (!hasSubs) {
        const activeSubs = collectSubagentEntries().filter(s => classifySubStatus(s).bucket === "in_progress").length;
        filtered.push({
          id: "subs-console",
          thread_id: "subs-console",
          title: "Subs",
          status: activeSubs > 0 ? "running" : "idle",
          source: activeSubs > 0 ? ("Subagents · " + activeSubs + " active") : "Subagents",
          pinned: true,
          _isSubsConsole: true
        });
      }
    }
    const useScheduledSort = !isSearch && activeFilter === "scheduled";
    const rank = (item) => {
      const id = String(item.thread_id || item.id || "");
      const record = persistedById.get(id) || item;
      if (window.FW_PROJECTS_API?.forThread(id)) return 4;
      if (id === "subs-console") return 3;
      return record.role === "project_feed" ? 2 : Number(!!record.pinned);
    };
    filtered.sort((a, b) => {
      const rankDiff = rank(b) - rank(a);
      if (rankDiff !== 0) return rankDiff;
      if (useScheduledSort && typeof compareScheduledItems === "function") return compareScheduledItems(a, b, scheduledSortMode);
      return 0;
    });
    const EPHEMERAL_THREAD_WINDOW_MS = 2 * 60 * 60 * 1000;
    const SIDEBAR_EPHEMERAL_VISIBLE_CAP = 10;
    let hiddenEphemeralCount = 0;
    if (!isSearch && !viewingArchive && activeFilter === "all" && !window.__fwShowOlderEphemeralThreads) {
      const nowMs = Date.now();
      let ephemeralShown = 0;
      const kept = [];
      const keptIds = new Set([MAIN_CONSOLE_ID]);
      const deferredChildren = [];
      filtered.forEach((item) => {
        const tid = String(item.thread_id || item.id || "");
        const rec = persistedById.get(tid) || item;
        if (item.parent_thread_id) {
          deferredChildren.push(item);
          return;
        }
        const isSticky = tid === "subs-console"
          || (tid && tid === activeThreadId)
          || window.FW_PROJECTS_API?.forThread(tid)
          || rec.role === "project_feed"
          || Boolean(rec.pinned)
          || Boolean(rec.starred)
          || isRunningStatus(normStatus(item))
          || (tid && runningIds.has(tid));
        if (isSticky) {
          kept.push(item);
          if (tid) keptIds.add(tid);
          return;
        }
        const rawTs = rec.updated_at || rec.created_at || item.updated_at || item.created_at || "";
        const parsedMs = rawTs ? Date.parse(String(rawTs)) : NaN;
        const withinWindow = Number.isNaN(parsedMs) || (nowMs - parsedMs) <= EPHEMERAL_THREAD_WINDOW_MS;
        if (withinWindow && ephemeralShown < SIDEBAR_EPHEMERAL_VISIBLE_CAP) {
          ephemeralShown += 1;
          kept.push(item);
          if (tid) keptIds.add(tid);
        } else {
          hiddenEphemeralCount += 1;
        }
      });
      deferredChildren.forEach((item) => {
        const tid = String(item.thread_id || item.id || "");
        if (keptIds.has(String(item.parent_thread_id)) || (tid && tid === activeThreadId) || isRunningStatus(normStatus(item)) || (tid && runningIds.has(tid))) {
          kept.push(item);
          return;
        }
        const rawTs = item.updated_at || item.created_at || "";
        const parsedMs = rawTs ? Date.parse(String(rawTs)) : NaN;
        const withinWindow = Number.isNaN(parsedMs) || (nowMs - parsedMs) <= EPHEMERAL_THREAD_WINDOW_MS;
        if (withinWindow && ephemeralShown < SIDEBAR_EPHEMERAL_VISIBLE_CAP) {
          ephemeralShown += 1;
          kept.push(item);
        }
      });
      filtered = kept;
    }
    if (!filtered.length) {
      let emptyMsg = "No threads yet.";
      if (isSearch) emptyMsg = "No matching threads.";
      else if (viewingArchive) emptyMsg = "No archived threads.";
      else if (activeFilter === "running") emptyMsg = "No active runs right now.";
      else if (activeFilter === "completed") emptyMsg = "No completed threads yet.";
      else if (activeFilter === "scheduled") emptyMsg = "No scheduled tasks or threads found.";
      const empty = '<div class="live-empty-note" style="padding:12px;">' + emptyMsg + '</div>';
      if (lastThreadMarkup !== empty || !listEl.querySelector(".live-empty-note")) listEl.innerHTML = empty;
      lastThreadMarkup = empty;
      if (!isSearch && activeFilter === "running") t3Recent();
      return;
    }
    const olderToggleHtml = (!isSearch && !viewingArchive && activeFilter === "all" && (hiddenEphemeralCount > 0 || window.__fwShowOlderEphemeralThreads))
      ? ('<button type="button" id="fwToggleOlderThreadsBtn" class="mini-btn" style="width:100%;margin-top:6px;justify-content:center;font-size:11.5px;opacity:0.82;">'
        + (window.__fwShowOlderEphemeralThreads ? 'Hide older ephemeral threads' : ('Show ' + hiddenEphemeralCount + ' older ephemeral'))
        + '</button>')
      : '';
    let childControls = "";
    let childCounts = new Map();
    if (!isSearch && activeFilter === "all" && (allDelegates.length || filtered.some(t => t.parent_thread_id))) {
      ({ rows: filtered, controls: childControls, childCounts } = drawerThreadRows(filtered));
    }
    // Rows the daemon holds beyond this window. Older ephemeral rows already loaded come first.
    const listTotal = !isSearch && (viewingArchive || activeFilter === "all") && !hiddenEphemeralCount
      ? window.__fwThreadListTotals?.[viewingArchive ? "archived" : "active"] || 0 : 0;
    const moreThreadsHtml = !listTotal ? "" : THREAD_LIST_LIMIT < THREAD_LIST_MAX
      ? '<button type="button" class="mini-btn" data-chat-threads-more style="width:100%;margin-top:6px;justify-content:center;">Load more threads (' + listTotal + ' total)</button>'
      : '<div class="live-empty-note">Showing the newest ' + THREAD_LIST_MAX + ' of ' + listTotal + ' threads. Search to find older ones.</div>';
    // Apply the page limit first. Group whole conversations, keeping cross-host children
    // under their parent and preserving pin order inside each computer.
    const page = filtered.slice(0, THREAD_LIST_LIMIT);
    const headings = new Map();
    let ordered = page;
    if (!isSearch && !useScheduledSort && window.fwHost?.name) {
      const buckets = new Map();
      const parents = new Map();
      const local = window.fwHost.name({});
      for (const item of page) {
        const id = String(item.thread_id || item.id || "");
        const host = parents.get(String(item.parent_thread_id || "")) ??
          window.fwHost.name(persistedById.get(id) || item);
        if (id) parents.set(id, host);
        if (!buckets.has(host)) buckets.set(host, []);
        buckets.get(host).push(item);
      }
      ordered = [];
      for (const [host, rows] of buckets) {
        const name = esc(host || "Computer unknown");
        const localAttr = host === local ? ' data-chat-local="true"' : "";
        headings.set(rows[0], '<div role="heading" aria-level="3" class="section-sub" data-chat-computer="' +
          name + '"' + localAttr + '>' + name + '</div>');
        ordered.push(...rows);
      }
    }
    let scheduleIds = null;
    const hasScheduleId = (id) => {
      if (scheduleIds === null) {
        scheduleIds = new Set();
        for (let i = 0; i < allSchedules.length; i++) {
          const sid = allSchedules[i]?.id;
          if (sid !== undefined) scheduleIds.add(sid);
        }
      }
      return scheduleIds.has(id);
    };
    const markup = ordered.map((t) => {
      const tid = String(t.thread_id || t.id || "");
      const record = persistedById.get(tid);
      const isMain = isMainConsoleThread(t) || isMainConsoleThread(record);
      const isSubs = tid === "subs-console";
      const title = isMain ? MAIN_CONSOLE_TITLE : isSubs ? "Subs" : String((record && record.title) || t.title || t.thread_title || t.name || tid || "Untitled thread");
      const st = normStatus(t) || "completed";
      const flags = record || t;
      const persisted = Boolean(record || (isSearch && t.thread_id && ["message", "delegate"].includes(t.kind)));
      if (tid) renderedThreads.set(tid, {
        id: tid, title, persisted, running: isRunningStatus(st) || runningIds.has(tid),
        thread: flags,
        pinned: flags.pinned, starred: flags.starred, archived: flags.archived
      });
      const owner = window.FW_PROJECTS_API?.forThread(tid);
      const kidCount = childCounts.get(tid) || 0;
      const kidsCollapsed = kidCount > 0 && collapsedChildParents.has(tid);
      const childToggleHtml = kidCount > 0
        ? ('<button type="button" class="tag fw-chats-children-toggle" data-chat-toggle-children="' + esc(tid) +
           '" aria-expanded="' + String(!kidsCollapsed) + '" aria-label="' + (kidsCollapsed ? "Expand " : "Collapse ") + kidCount +
           ' subthreads">' + (kidsCollapsed ? "▸ " : "▾ ") + kidCount + '</button>')
        : '';
      const markers = (owner ? '<span class="tag">' + esc(owner.name) + ' · Project Orchestrator</span>' : '')
        + (isMain ? '<span class="tag">Main</span>' : '')
        + (isSubs ? '<span class="tag">Subs</span>' : '')
        + (flags.pinned && !isMain && !isSubs ? '<span class="tag">Pinned</span>' : '')
        + (flags.starred ? '<span class="tag">Starred</span>' : '')
        + (window.fwHost?.html(t) || '');
      const led = (isRunningStatus(st) || st === "scheduled") ? "accent" : (isFailedStatus(st) ? "danger" : (st === "paused" ? "warn" : "ok"));
      const src = formatThreadSource(t);
      const snippet = t.snippet || t.preview || "";
      const isChild = Boolean(t.parent_thread_id);
      const activeCls = (owner ? " fw-project-lead" : "") + (isChild ? " is-child-thread" : "")
        + (tid && tid === activeThreadId ? " is-active" : "") + (useScheduledSort || isScheduledThreadRecord(t) ? " is-scheduled" : "");
      const scheduleId = t._t3Task ? ""
        : (t._scheduleObj ? t.schedule_id : (t.schedule_id && hasScheduleId(t.schedule_id) ? t.schedule_id : undefined));
      const isSchedAttr = t._t3Task ? ' data-t3-task="1"' : !scheduleId ? ""
        : ' data-chat-is-sched="1" data-run-schedule="' + esc(scheduleId) + '" title="Hold to run now"';
      const isDelAttr = t._isDelegateEntry ? ' data-chat-is-delegate="1" data-chat-delegate-id="' + esc(t._delegateId || "") + '" data-chat-delegate-tid="' + esc(t._delegateThreadId || "") + '"' : '';
      const isActAttr = t._isActivePrompt ? ' data-chat-is-active-prompt="1"' : '';
      const parentAttr = isChild ? ' data-chat-parent-tid="' + esc(String(t.parent_thread_id)) + '"' : '';
      const pinnedAttr = (owner || isSubs || (record?.role || t.role) === "project_feed" || Boolean(flags.pinned)) ? ' data-chat-pinned="1"' : '';
      const updatedAttr = ' data-chat-updated="' + esc(String((record && (record.updated_at || record.created_at)) || t.updated_at || t.created_at || "")) + '"';
      const rowBtnHtml = (
        '<button class="fw-chats-thread-item' + activeCls +
        '" type="button" aria-haspopup="dialog" data-chat-tid="' + esc(tid) + '"' +
        parentAttr + pinnedAttr + isSchedAttr + isDelAttr + isActAttr + updatedAttr + '>' +
        '<div class="fw-chats-thread-row1"><span class="led ' + led + '"></span><span class="fw-chats-thread-title">' + (isChild ? "↳ " : "") + esc(title) + '</span>' + markers + '</div>' +
        (snippet ? '<div class="fw-chats-thread-snippet">' + esc(snippet) + '</div>' : '') +
        '<div class="fw-chats-thread-meta"><span>' + esc(src) + '</span><span>·</span><span>' + esc(st) + '</span></div>' +
        '</button>'
      );
      return (headings.get(t) || "") + (childToggleHtml
        ? ('<div class="fw-chats-thread-wrap">' + rowBtnHtml + childToggleHtml + '</div>')
        : rowBtnHtml);
    }).join("") + childControls + olderToggleHtml + moreThreadsHtml;

    // Preserve focus and handlers on identical polls. Empty and T3 views
    // replace these buttons independently. Recent T3 rows refresh separately.
    if (!isSearch && markup === lastThreadMarkup && listEl.querySelector("[data-chat-tid]")) {
      t3Recent();
      return;
    }
    listEl.innerHTML = markup;
    lastThreadMarkup = markup;
    if (childControls) {
      const changePage = page => { childPage = page; renderThreadList(allThreads, false); };
      listEl.querySelector("[data-chat-children-more]")?.addEventListener("click", event => changePage(Number(event.currentTarget.dataset.chatChildrenMore)));
      listEl.querySelector("[data-chat-children-prev]")?.addEventListener("click", () => changePage(childPage - 1));
      listEl.querySelector("[data-chat-children-less]")?.addEventListener("click", () => changePage(0));
    }
    listEl.querySelectorAll("[data-chat-toggle-children]").forEach((toggle) => {
      const onToggle = (ev) => {
        ev.stopPropagation();
        ev.preventDefault();
        const pid = toggle.getAttribute("data-chat-toggle-children");
        if (!pid) return;
        if (collapsedChildParents.has(pid)) collapsedChildParents.delete(pid);
        else collapsedChildParents.add(pid);
        renderThreadList(allThreads, false);
      };
      toggle.addEventListener("click", onToggle);
      toggle.addEventListener("keydown", (ev) => {
        if (ev.key === "Enter" || ev.key === " ") onToggle(ev);
      });
    });
    listEl.querySelector("[data-chat-threads-more]")?.addEventListener("click", event => {
      event.currentTarget.disabled = true;
      event.currentTarget.textContent = "Loading threads…";
      lastThreadMarkup = ""; // repaint even if the next page adds no visible row
      THREAD_LIST_LIMIT = Math.min(THREAD_LIST_MAX, THREAD_LIST_LIMIT + THREAD_LIST_PAGE);
      fetchThreads(true);
    });
    const toggleOlderBtn = listEl.querySelector("#fwToggleOlderThreadsBtn");
    if (toggleOlderBtn) {
      toggleOlderBtn.addEventListener("click", () => {
        window.__fwShowOlderEphemeralThreads = !window.__fwShowOlderEphemeralThreads;
        renderThreadList(allThreads, false);
      });
    }

    listEl.querySelectorAll("[data-chat-tid]").forEach((btn) => {
      if (btn.dataset.t3Recent) return;
      btn.addEventListener("click", () => {
        if (btn.dataset.t3Task) {
          const task = renderedThreads.get(btn.dataset.chatTid)?.thread, id = task?._targetThreadId;
          if (id) loadThread("t3:" + id, null, { id, title: task.title, status: task.status });
          else window.showToast?.("No linked T3 thread for this task.");
          return;
        }
        if (btn.getAttribute("data-chat-is-delegate") === "1") {
          const delTid = btn.getAttribute("data-chat-delegate-tid") || "";
          const delId = btn.getAttribute("data-chat-delegate-id") || "";
          setDrawerOpen(false);
          if (delTid && !delTid.startsWith("delegate:")) return loadThread(delTid);
          if (delId) return loadThread(btn.dataset.chatTid || ("delegate:" + delId));
          if (typeof window.__fwOpenSubagentInspector === "function") {
            window.__fwOpenSubagentInspector(delId || null);
          } else {
            openInspector();
          }
          return;
        }
        if (btn.getAttribute("data-chat-is-active-prompt") === "1") {
          const rawTid = btn.getAttribute("data-chat-tid") || "";
          setDrawerOpen(false);
          if (rawTid && rawTid !== "active-prompt") loadThread(rawTid);
          return;
        }
        loadThread(btn.getAttribute("data-chat-tid"));
      });
    });
    if (!isSearch) t3Recent();
  }
  function openScheduleAsThread(schedId, seed, silent = false) {
    const sched = seed || allSchedules.find(s => s && String(s.id || s.schedule_id || s.name) === schedId);
    const targetStream = (isDockedOrch && orchStream) ? orchStream : streamEl;
    if (!targetStream) return;
    const path = schedId && "/v1/schedules/" + encodeURIComponent(schedId);
    if (silent && targetStream._fwScheduleRequest?.pending) return;
    const request = targetStream._fwScheduleRequest = { pending: true };
    if (!silent) {
      setActiveChatThread("schedule:" + schedId);
      const sName = (sched && (sched.name || sched.title)) || schedId;
      for (const header of [titleEl, orchTitleEl]) if (header) {
        const heading = Object.assign(document.createElement("span"), { className: "fw-schedule-heading", textContent: sName });
        header.replaceChildren(heading);
      }
      if (srcTagEl) srcTagEl.textContent = (sched && sched.provider) ? ("Schedule · " + sched.provider) : "Schedule";
      targetStream._fwScheduleRun = sched?.run_history?.at(-1);
      targetStream.textContent = "Loading schedule…";
      const work = scheduleActivity(sched);
      if (work || window.__fwWorkingTurn) reattachWorkingTurn(targetStream, work);
    }
    const render = data => {
      request.pending = false;
      if (activeThreadId !== "schedule:" + schedId || targetStream._fwScheduleRequest !== request) return;
      if (silent) {
        if (!data?.schedule) return;
        const last = data.schedule.run_history?.at(-1);
        const work = scheduleActivity(data.schedule);
        if (!scheduleRunChanged(last, targetStream._fwScheduleRun) &&
            Boolean(work) === Boolean(targetStream.querySelector(".fw-remote-work"))) {
          if (work) syncRemoteWork(work);
          return;
        }
      }
      const detail = data?.schedule || sched;
      if (!detail) {
        targetStream.textContent = "Schedule details unavailable.";
        return;
      }
      renderScheduleHistory(targetStream, detail, path);
      if (!data?.schedule) {
        const note = document.createElement("div");
        note.textContent = "Could not refresh schedule. Showing saved details.";
        targetStream.appendChild(note);
      }
    };
    return path ? fetchChatList(path).then(render, () => render()) : render();
  }
  function renderScheduleHistory(targetStream, sched, path) {
    const node = (tag, className = "", textContent = "") =>
      Object.assign(document.createElement(tag), { className, textContent });
    targetStream.replaceChildren();
    if (sched.prompt) {
      const prompt = node("article", "orch-entry");
      prompt.dataset.kind = "user";
      const label = "Scheduled Prompt · " + (sched.status || "active") + " (" + (sched.run_count || 0) + " runs)";
      prompt.append(node("strong", "", label), node("div", "fw-md", String(sched.prompt)));
      targetStream.appendChild(prompt);
    }
    const hist = Array.isArray(sched.run_history) ? sched.run_history : [];
    targetStream._fwScheduleRun = hist.at(-1);
    if (!hist.length) {
      const note = node("div", "live-empty-note", "No runs recorded yet. Next scheduled run will appear here.");
      note.style.padding = "12px 4px";
      targetStream.appendChild(note);
    }
    for (const run of hist) {
      const row = node("article", "orch-entry orch-schedule-run");
      const rNum = run.run_number != null ? ("Run #" + run.run_number) : "Run";
      const rSt = String(run.run_status || run.status || "done");
      const tsMs = run.finished_at_ms || run.fired_at_ms || run.scheduled_for_ms;
      const late = window.ScheduleRun?.lateness?.(run);
      const title = rNum + " · " + rSt + (tsMs ? " · " + new Date(tsMs).toLocaleString() : "") + (late ? " · " + late : "");
      const heading = node("strong", "", title);
      const body = node("div", "fw-md");
      const streaming = scheduleRunActive(rSt);
      const text = String(run.output || run.summary || (rSt === "queued" ? "Queued" : streaming ? "Currently running…" : "(no output recorded)"));
      if (typeof window.fwRenderRichText === "function") window.fwRenderRichText(body, text);
      else body.textContent = text;
      row.dataset.kind = "assistant";
      row.dataset.streaming = String(streaming);
      row.dataset.replyId = run.occurrence_id ?? run.id ?? run.run_number ?? "";
      row.dataset.rawMessage = text;
      row.append(heading, body);
      targetStream.appendChild(row);
      if (run.truncated !== true) continue;
      const unavailable = () => { heading.textContent = title + " · Full output unavailable"; };
      if (path && run.artifact_ref && run.run_number != null) {
        heading.textContent = title + " · Loading full output…";
        fetchChatList(path + "/runs/" + encodeURIComponent(run.run_number) + "/artifact").then(data => {
          if (typeof data?.output !== "string" || !data.output || data.output === run.output) return unavailable();
          // Keep multi-megabyte output literal without creating a DOM node for each line.
          body.style.whiteSpace = "pre-wrap";
          row.dataset.rawMessage = data.output;
          body.textContent = data.output;
          heading.textContent = title + (data.artifact_truncated ? " · Output clipped at 4 MiB" : "");
        }, unavailable);
      } else unavailable();
    }
    const work = scheduleActivity(sched);
    if (work || window.__fwWorkingTurn) reattachWorkingTurn(targetStream, work);
    targetStream.scrollTop = targetStream.scrollHeight;
  }

    function collectSubagentEntries() {
      const snapshot = window.__fwOrchSubagents?.subs;
      return mergeSubagents([...(Array.isArray(snapshot) ? snapshot : []), ...allDelegates]);
    }

    function findSubagentById(tid) {
      if (!tid) return null;
      const needle = String(tid);
      const bare = bareSubagentId(needle);
      return collectSubagentEntries().find((s) => {
        const vals = [s.thread_id, s.child_thread_id, s.id, s.delegate_id, s.subagent_id, s.task_id];
        return bare && vals.some(id => bareSubagentId(id) === bare);
      }) || null;
    }

