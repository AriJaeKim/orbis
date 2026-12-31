  // `createWithPrompt`: the caller sends the prompt next, so a new thread needs no request of its own.
  async function ensureConversationThread(promptText, pendingRow, afterPaint, hasAttachments, displayText, createWithPrompt) {
    if (pendingRow && window.innerWidth < 1024) setDrawerOpen(false);
    const cur = String(activeThreadId || window.__fwActiveChatThreadId || "");
    const routing = window.__fwPromptRouting;
    const existing = routing?.projectMode === "existing";
    const project_id = existing ? routing.existingProject?.trim() : undefined;
    const finishChoice = existing && window.FW_PROJECT_CREATE?.pendingChoice?.();
    if (existing && !project_id) throw Error("Choose an existing project before sending");
    if (!finishChoice && cur && cur !== MAIN_CONSOLE_ID && cur !== "subs-console") {
      return { threadId: cur, created: false };
    }
    const firstLine = String(promptText || "").trim().split(/\r?\n/)[0].trim().replace(/\s+/g, " ");
    const autoTitle = firstLine.length > 48 ? (firstLine.slice(0, 47).trimEnd() + "\u2026") : (firstLine || "New Chat");
    const route = cur === MAIN_CONSOLE_ID && window.__fwMainConsoleRoute;
    // Clarification answers belong in an open conversation, never a side-chat draft.
    const clarify = document.getElementById("orchClarify")?.getAttribute?.("aria-checked") === "true";
    const mode = !finishChoice && route && route.get();
    const stay = !clarify && cur === MAIN_CONSOLE_ID && route?.stayInConsole?.() === true;
    const STAY_NOTE = " \u00b7 staying in Main Console";
    if (mode === "auto_thread" || (mode === "auto_side_chat" && !hasAttachments && !clarify)) {
      const match = route.matchThread(promptText, allThreads, { project_id });
      if (match) {
        const threadId = String(match.thread_id || match.id);
        const title = match.title || threadId;
        if (stay) {
          // The prompt still goes to the matched thread; Main Console stays on screen.
          if (mode === "auto_side_chat") {
            pendingRow?.remove();
            if (!window.__fwSideChat?.routeNote(threadId, promptText, { background: true })) throw Error("Side Chat unavailable");
            window.__fwRegisterOptimisticSideChat?.({ threadId, title, prompt: promptText });
            window.showToast?.('Saved Side Chat draft in "' + title + '"' + STAY_NOTE);
            return { threadId, title, created: false, routedToSideChat: true, stayedInConsole: true };
          }
          window.__fwRegisterOptimisticSideChat?.({ threadId, title, prompt: promptText });
          window.showToast?.('Sent to "' + title + '"' + STAY_NOTE);
          return { threadId, title, created: false, routed: true, stayedInConsole: true };
        }
        // Keep the optimistic row out of the saved Main Console snapshot.
        pendingRow?.remove();
        await loadThread(threadId);
        if (window.__fwActiveChatThreadId !== threadId) {
          if (mode === "auto_side_chat") throw Error("Thread changed while routing");
          return { threadId, created: false, routed: true };
        }
        if (mode === "auto_side_chat") {
          if (!window.__fwSideChat?.routeNote(threadId, promptText)) throw Error("Side Chat unavailable");
          window.showToast?.('Routed to Side Chat in "' + title + '"');
          return { threadId, created: false, routedToSideChat: true };
        }
        if (pendingRow) orchStream.append(pendingRow);
        window.showToast?.('Routed to "' + title + '"');
        return { threadId, created: false, routed: true };
      }
    }
    if (pendingRow && !stay && !finishChoice) {
      if (orchTitleEl) orchTitleEl.textContent = autoTitle;
      if (cur === MAIN_CONSOLE_ID && orchStream) {
        orchStream.querySelectorAll(".orch-entry").forEach((el) => { if (el !== pendingRow) el.remove(); });
      }
    }
    const THREAD_CREATE_TIMEOUT_MS = 8000;
    const DEFAULT_THREAD_PROVIDER = "auto";
    const DEFAULT_THREAD_MODEL = "auto";
    const VALID_THREAD_PROVIDERS = new Set(["claude", "codex", "agy", "bonsai", "freehand", "main_orchestrator"]);
    const THREAD_PROVIDER_ALIASES = {
      anthropic: "claude",
      openai: "codex",
      gpt: "codex",
      gemini: "agy",
      antigravity: "agy",
      google: "agy",
      "bonsai (local)": "bonsai",
      "codex api key": "codex",
      local: "bonsai"
    };
    const rawProvider = String(document.getElementById("composerFamily")?.value || "").trim().toLowerCase();
    const threadProvider = VALID_THREAD_PROVIDERS.has(rawProvider)
      ? rawProvider
      : (THREAD_PROVIDER_ALIASES[rawProvider] || DEFAULT_THREAD_PROVIDER);
    const threadModel = String(document.getElementById("composerModel")?.value || "").trim() || DEFAULT_THREAD_MODEL;
    const createBody = { title: autoTitle, provider: threadProvider, model: threadModel };
    if (project_id) createBody.project_id = project_id;
    // Saved with the thread, so a send that fails next cannot leave it empty.
    const initialMessage = String(displayText ?? promptText ?? "").trim();
    if (initialMessage) createBody.initial_message = initialMessage;
    // A level picked in the composer is saved with the thread it starts.
    const createEffort = String(window.__fwComposerIntent?.().effort || "Auto").toLowerCase();
    if (createEffort !== "auto") createBody.effort = createEffort;
    let createdThread = null;
    // An explicit choice needs a confirmed project thread before the prompt can run.
    const isSlowLink = !clarify && !finishChoice && typeof window.__fwIsSlowConnection === "function" && window.__fwIsSlowConnection();
    const requestThreadCreate = (clientId) => {
      const payload = clientId ? Object.assign({ id: clientId }, createBody) : createBody;
      return fetch("/v1/threads", {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
        signal: (typeof AbortSignal !== "undefined" && AbortSignal.timeout) ? AbortSignal.timeout(THREAD_CREATE_TIMEOUT_MS) : undefined,
        body: JSON.stringify(payload)
      }).then(r => { if (r.ok) fwPanelReadsInvalidate(); return r; });
    };
    let slowLocalId = "";
    let threadCreateError = "";
    const deferCreate = Boolean(createWithPrompt && pendingRow && !clarify && !finishChoice);
    if (deferCreate) {
      const id = "thr_" + Date.now() + "_" + Math.random().toString(36).slice(2, 6);
      slowLocalId = id;
      // submitComposer sends this with the prompt and clears it.
      (window.__fwPendingThreadCreates ||= new Map()).set(id, {
        body: { id, ...createBody },
        sent: false,
        create: () => requestThreadCreate(id),
        created() {
          window.__fwPendingThreadCreates.delete(id);
          fwPanelReadsInvalidate();
          const saved = (allThreads || []).find((t) => String(t && (t.thread_id || t.id) || "") === id);
          if (!saved) return;
          saved.persisted = true;
          if (String(activeThreadId || "") === id) window.fwThreadMainModel?.show(saved);
        }
      });
    } else if (pendingRow && isSlowLink) {
      // On slow/cellular links, pre-generate the thread id so POST /v1/prompt fires immediately
      // and background POST /v1/threads persists under the exact same id (no orphan duplicate).
      slowLocalId = "thr_" + Date.now() + "_" + Math.random().toString(36).slice(2, 6);
      requestThreadCreate(slowLocalId)
        .then((resp) => {
          if (resp && resp.ok) {
            const existing = (allThreads || []).find((t) => String(t && (t.thread_id || t.id) || "") === slowLocalId);
            if (existing) existing.persisted = true;
          }
        })
        .catch(() => null);
    } else {
      try {
        const resp = await requestThreadCreate();
        const data = resp ? await resp.json().catch(() => null) : null;
        const errDetail = typeof data?.error === "string"
          ? data.error
          : (data?.error?.message || data?.error?.code || data?.message || "");
        if (resp && resp.ok) {
          const t = (data && (data.thread || data)) || null;
          if (t && (t.id || t.thread_id)) {
            createdThread = Object.assign(
              { title: autoTitle, project_id, status: "idle", source: "Native", persisted: true, messages: [] },
              t
            );
          } else {
            threadCreateError = String(errDetail || "Invalid thread response");
          }
        } else if (resp) {
          threadCreateError = String(errDetail || ("HTTP " + resp.status));
        }
      } catch (err) {
        threadCreateError = String(err?.message || "");
      }
    }
    // Navigation invalidates the view, not the newly created daemon thread.
    const background = String(activeThreadId || window.__fwActiveChatThreadId || "") !== cur
      || (pendingRow && !pendingRow.isConnected);
    if (!createdThread && (pendingRow || finishChoice) && !isSlowLink && !deferCreate) {
      throw new Error(threadCreateError || "Could not create thread");
    }
    if (!createdThread) {
      const localId = slowLocalId || ("thr_" + Date.now() + "_" + Math.random().toString(36).slice(2, 6));
      createdThread = {
        id: localId,
        thread_id: localId,
        project_id,
        title: autoTitle,
        ...(createBody.effort ? { effort: createBody.effort } : {}),
        status: "idle",
        source: "Native",
        persisted: false,
        updated_at: new Date().toISOString(),
        messages: []
      };
    }
    if (finishChoice) {
      if (finishChoice !== window.FW_PROJECT_CREATE.pendingChoice() || project_id !== window.__fwPromptRouting.existingProject) {
        throw Error("Project changed before sending");
      }
      finishChoice();
      if (!background && !stay && orchStream) {
        orchStream.querySelectorAll(".orch-entry").forEach(el => { if (el !== pendingRow) el.remove(); });
      }
    }
    const newId = String(createdThread.thread_id || createdThread.id);
    localThreadsCache.set(newId, localThreadsCache.get(newId) || []);
    allThreads = withMainConsole([createdThread].concat((allThreads || []).filter((t) => String(t && (t.thread_id || t.id) || "") !== newId)));
    window.__fwAllThreads = allThreads;
    if (background) {
      renderThreadList(allThreads, false);
      return { threadId: newId, title: autoTitle, created: true };
    }
    if (stay) {
      // Create/route the thread but leave Main Console (and its live feed) on screen.
      createdThread.snippet = createdThread.snippet || initialMessage.slice(0, 120);
      createdThread.startedMs = createdThread.startedMs || Date.now();
      window.__fwRegisterOptimisticSideChat?.({ threadId: newId, title: autoTitle, prompt: initialMessage, startedMs: createdThread.startedMs });
      const refreshStay = () => {
        renderThreadList(allThreads, false);
        if (typeof renderMainConsoleLiveFeed === "function") renderMainConsoleLiveFeed();
      };
      if (afterPaint) afterPaint(refreshStay);
      else refreshStay();
      window.showToast?.('Sent to "' + autoTitle + '"' + STAY_NOTE);
      return { threadId: newId, title: autoTitle, created: true, stayedInConsole: true };
    }
    setActiveChatThread(newId);
    if (createdThread.persisted) window.fwThreadMainModel?.show(createdThread);
    window.__fwSyncComposerButtons?.();
    window.chatContext?.select();
    window.__fwSavedMainConsoleHtml = "";
    if (titleEl) titleEl.textContent = autoTitle;
    if (orchTitleEl) orchTitleEl.textContent = autoTitle;
    if (srcTagEl) srcTagEl.textContent = formatThreadSource(createdThread);
    if (isDockedOrch && orchStream) {
      const emptyEl = orchStream.querySelector("#fwGeminiEmpty, .fw-gemini-empty");
      if (emptyEl) emptyEl.remove();
      if (!pendingRow && cur === MAIN_CONSOLE_ID) {
        orchStream.querySelectorAll(".orch-entry").forEach((el) => el.remove());
      }
    }
    const refreshLists = () => {
      renderThreadList(allThreads, false);
    };
    if (afterPaint) afterPaint(refreshLists);
    else refreshLists();
    return { threadId: newId, title: autoTitle, created: true };
  }
  window.__fwEnsureConversationThread = ensureConversationThread;

  // Ad-Hoc records come from /v1/adhoc, never /v1/threads, so every list refresh re-merges them:
  // they keep their sidebar row and live status, and dismissed ones drop out.
  const pendingAdhocIds = new Set();
  const adhocIso = (a) => {
    const ms = Number(a && (a.updated_at_ms || a.finished_at_ms || a.created_at_ms)) || 0;
    return ms ? new Date(ms).toISOString() : String((a && a.updated_at) || "");
  };
  const adhocErrText = (data, status) => {
    const e = data && data.error;
    return (e && typeof e === "object" ? (e.message || e.code) : e) || ("HTTP " + status);
  };
  function mergeAdhocThreads(rows, prevRows) {
    const list = window.__fwAllAdhocThreads;
    const base = (rows || []).filter((t) => !(t && t.ad_hoc));
    const ids = new Set(base.map((t) => String(t && (t.thread_id || t.id) || "")));
    const known = Array.isArray(list) ? list.filter((a) => a && a.id && !ids.has(String(a.id))) : [];
    const knownIds = new Set(known.map((a) => String(a.id)));
    knownIds.forEach((id) => pendingAdhocIds.delete(id));
    const keep = (t) => t && t.ad_hoc && !knownIds.has(t.id) && !ids.has(t.id) && (!Array.isArray(list) || pendingAdhocIds.has(t.id));
    const ts = (t) => Date.parse(t && (t.updated_at || t.created_at)) || 0;
    const out = base.slice();
    (prevRows || []).filter(keep).concat(known.map(adhocThreadEntry)).forEach((e) => {
      const i = out.findIndex((t) => !isMainConsoleThread(t) && ts(t) < ts(e));
      out.splice(i < 0 ? out.length : i, 0, e);
    });
    return out;
  }
  function syncAdhocThreads(list) {
    adhocLoadError = ""; // a fresh successful read supersedes any earlier Workers-tab fetch failure
    window.__fwAllAdhocThreads = list;
    window.__fwRenderAdhocChips?.(list);
    window.PromptTraceStore?.syncAdhoc(list);
    window.__fwMessageBubblePoll?.(list, true);
    allThreads = withMainConsole(mergeAdhocThreads(allThreads, allThreads));
    window.__fwAllThreads = allThreads;
    renderChatPoll();
    renderWorkersTab();
    const tsView = (isDockedOrch && orchStream) ? orchStream : streamEl;
    const rec = list.find((a) => a && a.id === activeThreadId);
    if (rec && tsView && tsView.dataset.adhocKey !== adhocViewKey(rec)) renderAdhocThread(tsView, rec);
    else if (rec && isRunningStatus(rec.status)) syncRemoteWork(rec);
  }
  window.__fwSyncAdhocThreads = syncAdhocThreads;
  function adhocThreadEntry(ahThread) {
    const ahId = String(ahThread.id || ahThread.thread_id || "").trim();
    const rawPreview = String(ahThread.prompt_preview || ahThread.title || ahId).trim();
    const shortTitle = rawPreview.length > 48 ? (rawPreview.slice(0, 47).trimEnd() + "\u2026") : rawPreview;
    const projName = String(ahThread.project || (window.__fwPromptRouting && window.__fwPromptRouting.projectMode === "existing" ? window.__fwPromptRouting.existingProject : "") || "").trim();
    return {
      id: ahId,
      thread_id: ahId,
      title: (projName ? ("[" + projName + "] ") : "") + "Ad-Hoc: " + shortTitle,
      status: String(ahThread.status || "unknown"),
      source: projName ? ("Ad-Hoc · " + projName) : "Ad-Hoc",
      project: projName,
      provider: ahThread.provider || "",
      model: ahThread.model || "",
      snippet: String(ahThread.error || rawPreview).slice(0, 120),
      updated_at: adhocIso(ahThread) || new Date().toISOString(),
      persisted: true,
      ad_hoc: true,
      ephemeral: true
    };
  }
  function registerAdhocThread(ahThread, openNow) {
    const threadEntry = ahThread ? adhocThreadEntry(ahThread) : null;
    if (!threadEntry || !threadEntry.id) return null;
    const ahId = threadEntry.id;
    window.__fwAdhocFetchEpoch = (Number(window.__fwAdhocFetchEpoch) || 0) + 1;
    pendingAdhocIds.add(ahId);
    allThreads = withMainConsole([threadEntry].concat((allThreads || []).filter((t) => String(t && (t.thread_id || t.id) || "") !== ahId)));
    window.__fwAllThreads = allThreads;
    renderThreadList(allThreads, false);
    if (typeof window.__fwRefreshSidebarWorkers === "function") {
      try { window.__fwRefreshSidebarWorkers(); } catch (_) {}
    }
    window.__fwFetchSubs?.();
    if (openNow) {
      loadThread(ahId);
    }
    return threadEntry;
  }
  window.__fwRegisterAdhocThread = registerAdhocThread;

  function saveMainConsoleSnapshot() {
    const ts = (isDockedOrch && orchStream) ? orchStream : streamEl;
    if (!ts) return;
    // Keep the original nodes, including disclosure controls and decoded images.
    // Their private blob URLs may already be revoked. New Chat clears this slot.
    const nodes = Array.from(ts.children).filter(el => !el.matches("#fwOrchWorkingBubble, #fwMainConsoleLiveFeed, .fw-thread-older-bar, .fw-chat-window-bar"));
    const content = ".orch-entry, .fw-chat-msg, .fw-chat-subagent-card";
    window.__fwSavedMainConsoleHtml = nodes.some(el => el.matches(content) || el.querySelector(content)) ? nodes : null;
  }

  // Card time in the message-history format. The W5 formatTimestamp is private to its own script.
  function formatOutputTime(ms) {
    try {
      return new Date(ms).toLocaleString(undefined, { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
    } catch (_) {
      return "";
    }
  }
  function collectOrchestratorOutputItems() {
    const ORCH_OUTPUTS_CAP = 24, NATIVE_OUTPUTS_PER_THREAD = 4, out = t3Outputs(), seen = new Set();
    // `at` is the record's own time, shown on the card; absent stays blank, never guessed.
    function add(kind, id, title, source, status, text, ts, outputId, at = ts) {
      const key = outputId || (kind + ":" + id);
      if (!id || seen.has(key) || (!outputId && isRunningStatus(status))) return;
      seen.add(key);
      const meta = [source.provider, source.model, status].filter(Boolean).join(" · ");
      const preview = kind === "thread" ? feedExcerpt(text || status) : { text: outputClip(text || status) };
      out.push({ kind, id, outputId: key, title, status, ts, at, ...preview, meta });
    }
    const asstMsgs = (arr) => (Array.isArray(arr) ? arr : []).filter(m =>
      m && m.role === "assistant" && !(m.partial && !m.streaming) && String(m.content || m.text || "").trim());
    for (const t of (typeof allThreads !== "undefined" ? (allThreads || []) : [])) {
      const tid = String(t && (t.thread_id || t.id) || "");
      const skip = !tid || tid === MAIN_CONSOLE_ID || tid === "subs-console" || t.archived || t.ad_hoc;
      if (skip || String(t.source || "").toLowerCase() === "t3") continue;
      const merged = [], msgSeen = new Set();
      const cached = typeof localThreadsCache !== "undefined" && localThreadsCache?.get(tid);
      for (const m of [...asstMsgs(t.messages), ...asstMsgs(cached)]) {
        const mk = String(m.content || m.text || "").trim();
        if (!msgSeen.has(mk)) { msgSeen.add(mk); merged.push(m); }
      }
      const baseIdx = Math.max(0, merged.length - NATIVE_OUTPUTS_PER_THREAD);
      merged.slice(baseIdx).forEach((m, i) => {
        const oid = "thread:" + tid + ":" + (m.id || m.message_id || (baseIdx + i));
        const st = m.streaming ? "running" : "completed";
        add("thread", tid, String(t.title || tid), m.model ? m : t, st,
          m.content || m.text, m.created_at || t.updated_at, oid, m.created_at ?? null);
      });
    }
    for (const s of allSchedules) {
      const sid = s && (s.id || s.schedule_id || s.name);
      if (!sid) continue;
      const hist = Array.isArray(s.run_history) ? s.run_history : [];
      const run = hist.length ? hist.findLast(r => r?.status && !isRunningStatus(r.status)) : s.lastRun;
      const summary = run?.summary || run?.output || run?.error || s.last_summary || s.last_output || s.last_reply || s.last_error || s.last_outcome;
      const ts = run?.finished_at_ms || run?.fired_at_ms || s.last_run_at_ms || s.last_run_at;
      if (!run && (hist.length || scheduleActivity(s) || (!summary && !ts))) continue;
      add("schedule", "schedule:" + sid, s.name || s.title || sid, s,
        run?.status || s.last_run_status || s.last_status || "completed", summary, ts);
    }
    for (const a of window.__fwAllAdhocThreads || []) {
      if (a?.id) add("adhoc", a.id, "Ad-Hoc: " + String(a.prompt_preview || a.id).slice(0, 60),
        a, a.status || "completed", a.reply || a.error, adhocIso(a));
    }
    for (const d of allDelegates) {
      const did = d?.id || d?.delegate_id || d?.task_id || d?.subagent_id;
      const id = d?.thread_id || (did && "delegate:" + did);
      const status = String(d?.status || d?.state || "").toLowerCase();
      if (!id || isRunningStatus(status)) continue;
      const text = delegatePreview(d.summary || d.result || d.output || d.text || d.error);
      if (text || status) add("delegate", id, d.role || d.title || did || id, d, status || "done", text, d.completed_at || d.updated_at);
    }

    const rawCollabFeed = window.liveData && window.liveData.collab;
    const collab = Array.isArray(rawCollabFeed)
      ? rawCollabFeed
      : (rawCollabFeed && Array.isArray(rawCollabFeed.items)
        ? rawCollabFeed.items
        : (rawCollabFeed && Array.isArray(rawCollabFeed.entries) ? rawCollabFeed.entries : []));
    collab.slice(-5).reverse().forEach((c, idx) => {
      if (!c) return;
      const heading = String(c.heading || c.title || c.author || (c.agent ? ("[" + c.agent + "] " + (c.type || "STATUS")) : "Orchestrator")).trim();
      const body = String(c.summary || c.body || c.text || "").trim();
      if (!body) return;
      const key = "collab:" + (c.id || idx) + ":" + heading.slice(0, 32);
      if (seen.has(key)) return;
      seen.add(key);
      out.push({ id: "", outputId: key, kind: "collab", title: heading, status: "ok",
        meta: String(c.author || "Orchestrator"), text: outputClip(body), ts: String(c.timestamp || c.ts || ""), at: c.timestamp || c.ts });
    });
    out.sort((a, b) => parseScheduledTimestampMs(b.ts) - parseScheduledTimestampMs(a.ts));
    const MAX_VALID_EPOCH_MS = 8.64e15;
    return out.slice(0, ORCH_OUTPUTS_CAP).map(it => {
      const ms = parseScheduledTimestampMs(it.at);
      const valid = ms && Number.isFinite(ms) && Math.abs(ms) <= MAX_VALID_EPOCH_MS;
      return { ...it, meta: [it.meta, valid && formatOutputTime(ms)].filter(Boolean).join(" \u00b7 ") };
    });
  }
  const ORCH_OUTPUTS_COLLAPSED_KEY = "fw.orchOutputsCollapsed.v1";
  let orchOutputsCollapsed = false;
  try { orchOutputsCollapsed = localStorage.getItem(ORCH_OUTPUTS_COLLAPSED_KEY) === "1"; } catch (_) {}
  let lastMainFeedSig = "", lastMainFeedStructSig = "", mainFeedExpanded = true;
  const MAIN_FEED_EXPANDED_KEY = "fw.mainFeedExpanded.v1";
  try { mainFeedExpanded = localStorage.getItem(MAIN_FEED_EXPANDED_KEY) !== "0"; } catch (_) {}
  const FINISHED_THREADS_CAP = 12, FINISHED_RENDER_CAP = 6, FINISHED_RECENT_MS = 15 * 60 * 1000;
  const FINISHED_PREVIEW_CHARS = 400, OUTPUT_PREVIEW_CHARS = 1200, finishedThreads = [];
  function feedText(value) {
    const fn = typeof redactAgentPreview === "function" ? redactAgentPreview
      : (typeof window !== "undefined" && window.redactAgentPreview);
    return String((typeof fn === "function" ? fn(value) : value) ?? "").replace(/\r\n/g, "\n").trim();
  }
  const clipFeedText = (s, limit) => s.length > limit ? s.slice(0, limit - 1).trimEnd() + "\u2026" : s;
  const finishedClip = value => clipFeedText(feedText(value), FINISHED_PREVIEW_CHARS);
  const outputClip = value => clipFeedText(feedText(value), OUTPUT_PREVIEW_CHARS);
  function feedExcerpt(value, limit = OUTPUT_PREVIEW_CHARS, refs) {
    const source = feedText(value);
    const text = clipFeedText(source, limit);
    const media = (window.fwThreadMedia?.imageReferences?.(refs) || []).map(url => [url, "managed"]);
    if (source === text) return media.length ? { text, media } : { text };
    // Only carry image candidates forward, never the full reply. Scan from the
    // start so fences, output directories and tokens crossing the cut survive.
    mapFeedImages(source, (token, standalone = false) => {
      // A prose line that happens to end in ".png" is not a path.
      if (!standalone || /[\\/]|^\s*attached file:/i.test(token)) media.push([token, standalone]);
      return token;
    });
    return { text, media };
  }
  const finishedAgo = (ms) => {
    const sec = Math.max(0, Math.round((Date.now() - ms) / 1000));
    if (sec < 45) return "just now";
    const min = Math.round(sec / 60);
    return min < 60 ? (min + "m ago") : (Math.round(min / 60) + "h ago");
  };
