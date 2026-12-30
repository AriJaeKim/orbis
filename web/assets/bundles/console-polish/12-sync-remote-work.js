  // Only local turns own a trace or Stop control. Remote activity follows the existing list polls.
  function syncRemoteWork(work) {
    const stream = isDockedOrch && orchStream ? orchStream : streamEl;
    if (!window.__fwWorkingTurn && activeThreadId !== MAIN_CONSOLE_ID) reattachWorkingTurn(stream, work);
  }
  function appendWorkClock(row, start, prefix) {
    const clock = document.createElement("span");
    clock.className = "fw-work-timer mono";
    row.appendChild(clock);
    if (!start) { clock.textContent = "Working…"; return; }
    const tick = () => {
      const sec = Math.max(0, Math.floor((Date.now() - start) / 1000));
      clock.textContent = prefix + Math.floor(sec / 60) + "m " + sec % 60 + "s";
    };
    tick();
    const timer = fwVisibleInterval(() => clock.isConnected ? tick() : fwStopInterval(timer), 1000);
  }
  function reattachWorkingTurn(targetStream, work, last) {
    if (!targetStream) return;
    const stick = window.fwChatViewport?.nearBottom(targetStream) ?? true;
    const turn = window.__fwWorkingTurn, old = targetStream.querySelector?.(".fw-remote-work");
    if (turn?.wrap) {
      old?.remove();
      targetStream.appendChild(turn.wrap);
      window.__fwAdoptWorkingTurn?.(turn);
    } else {
      const active = item => item?.openRun || item?.streaming || isRunningStatus(normStatus(item));
      if (!active(work) && !active(last)) { old?.remove(); return; }
      const start = Number(work?.started_at_ms || work?.created_at_ms) || Date.parse(work?.started_at || last?.started_at) || 0;
      if (old && old._start === start) { fwRecentWork(old, work || { messages: [last] }); return; }
      old?.remove();
      const row = document.createElement("div");
      row.className = "fw-working-bubble fw-remote-work";
      row.setAttribute("role", "status");
      row._start = start;
      appendWorkClock(row, start, "Working · ");
      fwRecentWork(row, work || { messages: [last] });
      const recent = row.querySelector?.(".fw-recent-work");
      if (recent && currentT3()) {
        const details = document.createElement("details"), summary = document.createElement("summary");
        details.className = "fw-reply-activity";
        summary.className = "fw-reply-activity-sum";
        summary.textContent = "Recent activity";
        details.append(summary, recent);
        row.appendChild(details);
      }
      targetStream.appendChild(row);
    }
    if (stick) targetStream.scrollTop = targetStream.scrollHeight;
  }

  function renderConversation(tid, thread, msgs, delegates, isT3 = false, traces = thread.traces, onExpand = null, subMeta = {}) {
      isT3 = isT3 || String(thread.source).toLowerCase() === "t3" || String(tid).startsWith("t3:");
      msgs = window.fwThreadTranscript.project(msgs, traces, isT3, t3WakeMarkup);
      const loadedIsMain = isMainConsoleThread({ id: tid, role: thread.role });
      if (titleEl) titleEl.textContent = loadedIsMain ? MAIN_CONSOLE_TITLE : (thread.title || thread.name || tid);
      if (orchTitleEl) orchTitleEl.textContent = loadedIsMain ? MAIN_CONSOLE_TITLE : (thread.title || thread.name || MAIN_CONSOLE_TITLE);
      if (srcTagEl) srcTagEl.textContent = thread.source || thread.connector || "Native";
      const targetStream = (isDockedOrch && orchStream) ? orchStream : streamEl;
      const settle = window.fwChatViewport?.hold(targetStream, tid);
      // Reuse the live nodes, including any delegate events received since the last page.
      const existing = subMeta.keepDelegates && targetStream.querySelector(":scope > .fw-subthreads-tray");
      const priorTray = existing && existing.dataset.threadId === String(tid) ? existing : null;
      const priorCards = priorTray ? targetStream.querySelectorAll(":scope > .fw-chat-subagent-card") : [];
      const unavailable = subMeta.unavailable || (priorTray && targetStream.querySelector(":scope > .fw-delegates-unavailable"));
      if (!msgs.length && !delegates.length && !priorTray && !unavailable && !(isT3 && thread.parent_thread_id)) {
        if (loadedIsMain) { restoreMainConsoleView(); return; }
        window.fwSubthreadsTray?.render(targetStream, tid, [], subthreadTrayOptions(isT3, subMeta));
        targetStream.innerHTML = '<div class="fw-gemini-empty"><div class="fw-gemini-sub">' + esc(thread.title || "Thread") +
          '</div><div class="live-empty-note">No messages recorded yet.</div></div>';
        return;
      }
      bindT3WakeLinks(targetStream);
      // Built before the stream is cleared so a focused filter keeps its caret.
      const tray = priorTray || window.fwSubthreadsTray?.render(targetStream, tid, delegates, subthreadTrayOptions(isT3, subMeta));
      const rows = window.fwThreadTranscript.reconcile(targetStream, tid, tray);
      if (isT3 && thread.parent_thread_id) {
        rows.add(t3Button("Open parent thread →", () => loadThread("t3:" + thread.parent_thread_id)));
      }
      renderTranscriptRows(rows, targetStream, tid, thread, msgs, loadedIsMain, isT3, onExpand);
      if (unavailable) {
        const note = document.createElement("div");
        note.className = "live-empty-note fw-delegates-unavailable";
        note.setAttribute("role", "status");
        note.textContent = priorTray && !priorTray.hidden
          ? "Subthreads unavailable. Showing last known activity." : "Subthreads unavailable.";
        rows.add(note);
      }
      if (priorTray) priorCards.forEach(card => rows.add(card));
      else delegates.filter(isInlineSubagent).forEach(d => rows.add(chatSubagentCard(d, isT3)));
      for (const rec of window.__fwFailedAttachmentRecoveries?.values() || []) {
        if (rec.threadKey !== String(tid) || !rec.message) continue;
        const row = window.__fwCreateChatEntry(targetStream, "system", "Send failed", rec.message, {}, { main: loadedIsMain });
        row.append(...rec.controls);
        rows.add(row);
      }
      rows.finish();
      if (settle) settle();
      else targetStream.scrollTop = targetStream.scrollHeight;
  }

  function transcriptLabel(m, thread, isT3) {
    const kind = fwThreadMessageKind(m.role);
    const model = m.model || (isT3 && kind === "assistant" ? thread.model || "T3" : "");
    const label = kind === "user" ? "You" : kind === "system" ? "Fleet Watch" : model || m.provider || "Fleet Watch";
    return { kind, model, label };
  }
  // Expand controls close over this specific load. Recreate them when switching views.
  function transcriptVersion(m, thread, loadedIsMain, isT3) {
    if (m.expandable || !(m.id ?? m.message_id)) return null;
    const { label, model } = transcriptLabel(m, thread, isT3);
    return JSON.stringify([loadedIsMain, isT3, label, model, m]);
  }

  function renderTranscriptRows(rows, targetStream, tid, thread, msgs, loadedIsMain, isT3, onExpand, liveById) {
    // Build one formatter lazily for new timestamps. A later render can pick up a new locale or zone.
    const clock = {};
    const build = (m) => {
      const { kind, model, label } = transcriptLabel(m, thread, isT3);
      const live = liveById?.get(historyId(m));
      const cut = m.expandable && !onExpand ? " [truncated]" : "";
      const row = live || window.__fwCreateChatEntry(targetStream, kind, label, m.content + cut, {
        ...m, model, rag_trace: m.rag_trace || m.metadata?.rag_trace || m.metadata?.rag || m.rag,
        rag_context_preview: m.rag_context_preview || m.metadata?.rag_context_preview,
        snapshot: m.activity?.length ? { transcript: true, traceEvents: m.activity } : null,
      }, { main: loadedIsMain, activityOnly: m.activityOnly, wake: m.wake, clock });
      if (loadedIsMain) row.dataset.mainHistory = "1";
      row.dataset.replyThread = tid;
      row.dataset.replyId = m.id ?? m.message_id ?? "";
      row.dataset.streaming = String(Boolean(m.streaming || m.status === "streaming" || m.status === "running"));
      if (isT3 && m.image_refs) {
        const body = row.querySelector(".fw-md") || row;
        for (const url of window.fwThreadMedia?.imageReferences?.(m.image_refs) || []) {
          window.fwThreadMedia.append(body, url, "Image");
        }
      }
      if (isT3 && Array.isArray(m.attachments) && m.attachments.length) {
        window.fwThreadMedia?.t3Attachments(row.querySelector(".fw-md") || row, m.attachments).catch(() => {});
      }
      if (m.expandable && onExpand) row.appendChild(window.fwThreadTranscript.expandControl(m, onExpand));
      // A live turn can still be streaming ahead of the persisted text.
      const version = transcriptVersion(m, thread, loadedIsMain, isT3);
      return { row, version: live && live.dataset.rawMessage !== m.content ? null : version };
    };
    const viewport = window.fwChatViewport;
    // Live rows that history does not own yet must stay in the mounted tail.
    const from = viewport ? viewport.start(targetStream, tid, msgs, liveById && (m => {
      const el = liveById.get(historyId(m));
      return el && !el.dataset.mainHistory;
    })) : 0;
    if (from) rows.add(viewport.olderBar(targetStream, msgs, from, build));
    msgs.slice(from).forEach((m) => {
      if (!liveById?.get(historyId(m)) && rows.retain(m, transcriptVersion(m, thread, loadedIsMain, isT3))) return;
      const { row, version } = build(m);
      rows.add(row, version);
    });
  }

  // Only a running or waiting card counts up. Any other status shows its last known duration.
  function subagentOpener(d, isT3) {
    const delegateId = d.id || d.run_id || d.thread_id;
    if (!isT3 && delegateId && typeof window.__fwOpenSubagentInspector === "function") {
      return () => window.__fwOpenSubagentInspector(delegateId);
    }
    return isT3 && d.child_thread_id
      ? () => loadThread("t3:" + d.child_thread_id, null, { id: d.child_thread_id, title: d.title, model: d.model })
      : openInspector;
  }
  // Same running test as the tray's describe(): only in-progress runs stay inline;
  // idle, queued and finished runs roll up into the Subthreads tray.
  function isInlineSubagent(d) {
    return classifySubStatus(d).bucket === "in_progress";
  }
  function chatSubagentCard(d, isT3) {
    const info = classifySubStatus(d);
    return window.fwThreadTranscript.subagentCard(d, subStatusLabel(d), info.tone, subagentOpener(d, isT3), isInlineSubagent(d));
  }
  // The tray groups by the same status buckets the inline cards use.
  function describeTrayAgent(d) {
    const info = classifySubStatus(d);
    return { label: subStatusLabel(d), tone: info.tone, running: info.bucket === "in_progress", idle: info.bucket === "waiting" };
  }
  function openT3Subthread(d) { return subagentOpener(d, true); }
  function openNativeSubthread(d) { return subagentOpener(d, false); }
  function subthreadTrayOptions(isT3, subMeta = {}) {
    return {
      // A retained tray bypasses render. Otherwise unavailable history must start with no cached pages.
      reset: subMeta.unavailable === true, snapshotAtMs: subMeta.snapshotAtMs,
      total: subMeta.total, truncated: subMeta.truncated === true,
      describe: describeTrayAgent,
      open: isT3 ? openT3Subthread : openNativeSubthread,
      running: subMeta.running, next: subMeta.next, older: subMeta.older,
    };
  }

  window.__fwLoadChatThread = loadThread;

  function compactThreadLabel(rawTitle, rawId, kind) {
    const MAX_PILL_CHARS = 18;
    const SHORT_HEX_CHARS = 4;
    const raw = String(rawTitle || rawId || "").trim();
    if (!raw) return kind === "subagent" ? "Subagent" : "Thread";
    const t3Match = raw.match(/^(?:t3)?del_([a-f0-9]{4,})$/i);
    if (t3Match) return "Sub · " + t3Match[1].slice(0, SHORT_HEX_CHARS);
    const mcpMatch = raw.match(/^mcp:launch:([a-f0-9]{4,})$/i);
    if (mcpMatch) return "Main · " + mcpMatch[1].slice(0, SHORT_HEX_CHARS);
    const hexMatch = raw.match(/^(?:thread|thr|sub|run)[_-]?([a-f0-9]{4,})$/i);
    if (hexMatch) return (kind === "subagent" ? "Sub · " : "Chat · ") + hexMatch[1].slice(0, SHORT_HEX_CHARS);
    if (/^[a-f0-9-]{12,}$/i.test(raw)) return (kind === "subagent" ? "Sub · " : "Chat · ") + raw.replace(/-/g, "").slice(0, SHORT_HEX_CHARS);
    if (raw.length > MAX_PILL_CHARS) return raw.slice(0, MAX_PILL_CHARS - 1).trimEnd() + "…";
    return raw;
  }
  window.__fwCompactThreadLabel = compactThreadLabel;
  async function fetchSchedulesForChats(force) {
    const generation = ++scheduleGeneration;
    const reqEpoch = Number(window.__fwLivePollEpoch || 0);
    const graceMs = Number(window.__fwPollInteractionGraceMs) || THREAD_POLL_GRACE_MS;
    try {
      const data = await fetchChatList("/v1/schedules");
      if (!force && (reqEpoch !== Number(window.__fwLivePollEpoch || 0) || (Date.now() - Number(window.__fwLastUserInteractionMs || 0)) < graceMs)) {
        return;
      }
      // Keep slow links updating even if the next poll has already started.
      if (generation < appliedScheduleGeneration) return;
      appliedScheduleGeneration = generation;
      allSchedules = Array.isArray(data.items)
        ? data.items
        : (Array.isArray(data.schedules) ? data.schedules : (Array.isArray(data) ? data : []));
      const current = allSchedules.find(s => s && "schedule:" + (s.id || s.schedule_id || s.name) === activeThreadId);
      if (current) {
        const stream = isDockedOrch && orchStream ? orchStream : streamEl;
        const last = current.run_history?.at(-1), shown = stream?._fwScheduleRun, work = scheduleActivity(current);
        // List activity can update immediately even when output needs a detail read.
        const needsDetail = scheduleRunChanged(last, shown) || (work && last?.output === undefined) ||
          Boolean(work) !== Boolean(stream?.querySelector(".fw-remote-work"));
        if (work && (!needsDetail || work.work_items?.length || work.messages?.length)) syncRemoteWork(work);
        if (needsDetail) openScheduleAsThread(activeThreadId.slice(9), current, true);
      }
      updateFloatingPill();
      if (["scheduled", "running"].includes(activeFilter) && (!searchInput || !searchInput.value.trim())) {
        const uiSnap = typeof window.__fwCapturePollUiState === "function" ? window.__fwCapturePollUiState() : null;
        try {
          renderThreadList(allThreads, false);
        } finally {
          if (uiSnap && typeof window.__fwRestorePollUiState === "function") window.__fwRestorePollUiState(uiSnap);
        }
      }
    } catch (_) {}
  }
  window.__fwRefreshChatThreadsList = () => {
    if (!searchInput || !searchInput.value.trim()) {
      renderThreadList(allThreads, false);
    }
    updateFloatingPill();
  };

  const THREAD_FETCH_TIMEOUT_MS = 12000;
  const DELEGATE_LIST_LIMIT = 100;
  const THREAD_POLL_GRACE_MS = 2500;
  const THREADS_QUERY_PREFIX = "/v1/threads?";
  let v1RoutesCache = window.V1_ROUTES || null;
  let v1RoutesPromise = null;
  function loadV1Routes() {
    if (v1RoutesCache) return Promise.resolve(v1RoutesCache);
    if (window.V1_ROUTES) {
      v1RoutesCache = window.V1_ROUTES;
      return Promise.resolve(v1RoutesCache);
    }
    if (!v1RoutesPromise) {
      v1RoutesPromise = (async () => {
        const { V1_ROUTES } = await import("/assets/generated/v1-routes.js");
        v1RoutesCache = V1_ROUTES;
        if (!window.V1_ROUTES) window.V1_ROUTES = V1_ROUTES;
        return V1_ROUTES;
      })().catch(() => null);
    }
    return v1RoutesPromise;
  }
  void loadV1Routes();
  function threadsRouteBase() {
    return v1RoutesCache?.getThreads || window.V1_ROUTES?.getThreads || THREADS_QUERY_PREFIX.slice(0, -1);
  }
  function buildThreadsListRequest(archived) {
    const base = threadsRouteBase();
    if (archived) return { url: base + "?limit=" + THREAD_LIST_LIMIT + "&archived=true", fallbacks: [] };
    return {
      url: base + "?limit=" + THREAD_LIST_LIMIT + "&archived=false",
      fallbacks: [base + "?limit=" + THREAD_LIST_LIMIT],
      childrenUrl: base + "?view=summary&include_children=1&archived=false"
    };
  }
  function mergeSummaryChildThreads(fullItems, summaryItems) {
    if (!Array.isArray(summaryItems) || !summaryItems.length) return fullItems;
    const byId = new Map();
    const out = fullItems.slice();
    for (let i = 0; i < out.length; i++) {
      const id = String(out[i]?.thread_id || out[i]?.id || "");
      if (id) byId.set(id, i);
    }
    for (const row of summaryItems) {
      if (!row || typeof row !== "object") continue;
      const id = String(row.thread_id || row.id || "");
      if (!id) continue;
      if (byId.has(id)) {
        const idx = byId.get(id);
        if (row.parent_thread_id && !out[idx].parent_thread_id) {
          out[idx] = Object.assign({}, out[idx], { parent_thread_id: row.parent_thread_id });
        }
        continue;
      }
      if (row.parent_thread_id || id.startsWith("delegate:") || id.startsWith("t3:") || row.source === "delegate" || row.source === "t3" || row.delegate_id) {
        byId.set(id, out.length);
        out.push(row);
      }
    }
    return out;
  }
  const threadPolls = new Map();
  if (window.fwDelegateEvents) {
    window.fwDelegateEvents.onList = items => {
      allDelegates = items;
      delegatesLoadedOnce = true;
    };
  }
  const threadErrors = new Set();
  const threadError = document.getElementById("chatsThreadError");

  function syncThreadError() {
    const key = activeFilter === "archived" ? "archived" : "active";
    threadError.hidden = listEl.hidden || activeFilter === "t3" || !!searchInput?.value.trim() || !threadErrors.has(key);
  }

  function fetchChatList(url, fallback) {
    if (url.startsWith("/v1/delegates?")) return fwPanelRead(url).then(r => r.data);
    return fwTimedRequest(THREAD_FETCH_TIMEOUT_MS, async signal => {
      const init = { credentials: "same-origin", cache: url.startsWith(THREADS_QUERY_PREFIX) ? "no-cache" : "no-store", signal };
      let response = await fetch(url, init);
      const fallbacks = Array.isArray(fallback) ? fallback : (fallback ? [fallback] : []);
      for (const nextUrl of fallbacks) {
        if (response.status !== 400) break;
        response = await fetch(nextUrl, init);
      }
      if (!response.ok) throw new Error("HTTP " + response.status);
      return response.json();
    });
  }

  function renderChatPoll() {
    if (window.fwChatViewport?.defer(null, "chat-poll", renderChatPoll)) return;
    const uiSnap = window.__fwCapturePollUiState?.();
    try {
      if (!searchInput?.value.trim()) renderThreadList(allThreads, false);
      updateFloatingPill();
      window.__fwRefreshOrchPipeline?.();
    } finally {
      if (uiSnap) window.__fwRestorePollUiState?.(uiSnap);
    }
  }

  // Slim rows have no messages. Follow the newest threads for the feed, cards and bubbles.
  let followedThreads = [];
  function followThreadTails(items) {
    followedThreads = items;
    void window.fwThreadPages?.hydrate(items, path => fetchChatList(threadsRouteBase() + path, null)).then(changed => {
      if (!changed) return;
      window.__fwMessageBubblePoll?.(window.fwThreadPages.attach(followedThreads));
      allThreads = window.fwThreadPages.attach(allThreads);
      window.__fwAllThreads = allThreads;
      updateFloatingPill();
    });
  }

  function deferChatPoll(poll) {
    const graceMs = window.__fwPollInteractionGraceMs || THREAD_POLL_GRACE_MS;
    return !poll.force && (poll.epoch !== window.__fwLivePollEpoch || Date.now() - (window.__fwLastUserInteractionMs || 0) < graceMs);
  }
  function reportChatListFailure(key, force) {
    if (key === "delegates") return;
    // A forced read must repaint the disabled Load more button even with cached rows.
    if (!force && (key === "archived" ? archivedThreads.length : allThreads.some(t => !isMainConsoleThread(t)))) return;
    threadErrors.add(key);
    if (!searchInput?.value.trim()) renderThreadList(allThreads, false);
  }
  async function syncChildSummaries(poll, pending) {
    // Keep summary-only rows until replaced. Edits clear threadPolls and new primaries replace this token.
    const idOf = t => String(t.thread_id || t.id || "");
    const primaryIds = new Set(allThreads.map(idOf));
    poll.children = (threadPolls.get("children")?.children || []).filter(t => !primaryIds.has(idOf(t)));
    threadPolls.set("children", poll);
    allThreads = allThreads.concat(poll.children);
    const summary = await pending;
    if (threadPolls.get("children") !== poll) return;
    const rows = summary?.threads ?? summary;
    if (!Array.isArray(rows)) return; // Only the primary read controls the error banner.
    // Merge into live rows so local additions and hydrated messages survive the wait.
    const oldIds = new Set(poll.children.map(idOf));
    const base = allThreads.filter(t => !oldIds.has(idOf(t)));
    allThreads = mergeSummaryChildThreads(base, rows);
    poll.children = allThreads.slice(base.length);
    window.__fwAllThreads = allThreads;
    window.fwHost?.learn(poll.children);
    const child = poll.children.find(t => idOf(t) === activeThreadId);
    if (child) window.chatContext?.refresh(child);
    if (child?.status || child?.state) syncRemoteWork(child);
    if (!deferChatPoll(poll)) renderChatPoll();
  }

  // A gap replaces the poll token. Ordinary polls join the new canonical read.
  async function pollChatList(key, url, force, reason, fallbacks, childrenUrl) {
    const resync = key === "delegates" && reason === "resync";
    const current = threadPolls.get(key);
    if (current && !resync) {
      if (force) current.force = true;
      // Coalesce wake events behind a stale socket, without chaining retries.
      if (reason === "reconnect" && !current.followUp) current.queued = true;
      return;
    }
    const poll = { force, epoch: window.__fwLivePollEpoch, followUp: reason === "followUp", queued: false };
    const claim = key === "delegates" && window.fwDelegateEvents?.beginListRead?.();
    threadPolls.set(key, poll);
    try {
      if (resync) fwPanelReadsInvalidate(url);
      const fallbackUrls = fallbacks !== undefined ? fallbacks : (key === "active" ? buildThreadsListRequest(false).fallbacks : null);
      const summaryChildrenUrl = key === "active"
        ? (childrenUrl !== undefined ? childrenUrl : buildThreadsListRequest(false).childrenUrl)
        : null;
      const childrenPromise = summaryChildrenUrl
        ? fetchChatList(summaryChildrenUrl, null).catch(() => null)
        : null;
      const data = await fetchChatList(url, fallbackUrls);
      if (threadPolls.get(key) !== poll) return;
      let items = key === "delegates" ? data?.delegates ?? data?.items ?? data : data?.threads ?? data;
      if (!Array.isArray(items) || items.some(item => !item || typeof item !== "object")) {
        throw new Error("Invalid chat list");
      }
      if (key !== "delegates") {
        (window.__fwThreadListTotals ??= {})[key] = data?.has_more === true ? Number(data.total) || 0 : 0;
        items = window.fwThreadPages?.attach(items) ?? items;
      }
      if (key === "delegates") {
        if (!claim || claim()) {
          allDelegates = items;
          window.__fwAllDelegates = items;
          delegatesLoadedOnce = true;
          window.__fwRefreshSidebarWorkers?.();
          window.__fwRefreshSubsConsole?.();
        } else {
          // A newer inspector read already updated both lists. Complete any
          // waiting recovery and forced repaint with that result instead.
          items = window.__fwAllDelegates;
        }
        if (resync) {
          threadErrors.delete(key);
          if (poll.force) renderChatPoll();
          return items;
        }
        if (!mainConsoleDefaultApplied) return;
      } else if (key === "archived") {
        archivedThreads = items;
      } else {
        const serverIds = new Set(items.map(t => String(t.thread_id || t.id || "")));
        const localUnsynced = allThreads.filter(t => t && t.persisted === false && !isMainConsoleThread(t) && !serverIds.has(String(t.thread_id || t.id || "")));
        allThreads = withMainConsole(mergeAdhocThreads(localUnsynced.concat(items), allThreads));
        if (childrenPromise) void syncChildSummaries(poll, childrenPromise).catch(console.error);
        window.__fwAllThreads = allThreads;
        window.fwHost?.learn(items);
        window.fwHost?.header(activeThreadId);
        window.__fwMessageBubblePoll?.(items);
        followThreadTails(items);
        const current = items.find(t => String(t.thread_id || t.id) === activeThreadId);
        window.chatContext?.refresh(current);
        if (current?.status || current?.state) syncRemoteWork(current);
      }
      const recovered = threadErrors.delete(key);
      if (!recovered && mainConsoleDefaultApplied && deferChatPoll(poll)) return;
      renderChatPoll();
      if (key === "active" && !mainConsoleDefaultApplied) {
        mainConsoleDefaultApplied = true;
        if (!activeThreadId && !(typeof getDeepLinkedThreadId === "function" && getDeepLinkedThreadId())) {
          loadThread(MAIN_CONSOLE_ID, null, null, { silent: true });
        }
      }
    } catch (error) {
      if (resync) throw error;
      if (threadPolls.get(key) === poll) reportChatListFailure(key, poll.force);
    } finally {
      if (threadPolls.get(key) === poll) {
        threadPolls.delete(key);
        syncThreadError();
        if (poll.queued) void pollChatList(key, url, true, "followUp", fallbacks, childrenUrl);
        else if (key === "active") fetchSchedulesForChats(poll.force);
      }
    }
  }

  function pollDelegateList(force, reason) {
    return pollChatList("delegates", "/v1/delegates?limit=" + DELEGATE_LIST_LIMIT, force, reason);
  }
