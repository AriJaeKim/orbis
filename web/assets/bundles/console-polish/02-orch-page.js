  const orchPage = document.getElementById("orchPage");
  const orchStream = document.getElementById("orchStream");
  const orchDraft = document.getElementById("orchDraft");
  const orchTitleEl = document.getElementById("orchPageTitle");
  const isDockedOrch = !!(chatsMain && orchPage && orchStream);

  function renderGeminiEmptyState() {
    if (!orchStream) return;
    if (orchStream.querySelector('.orch-entry:not([data-kind="system"])')) return;
    orchStream.querySelectorAll('.orch-entry[data-kind="system"]').forEach((el) => el.remove());
    if (orchStream.querySelector(".fw-gemini-empty")) return;
    let showSuggest = true;
    try {
      showSuggest = typeof window.__fwIsSuggestPromptsOn === "function"
        ? window.__fwIsSuggestPromptsOn()
        : (localStorage.getItem("fw.suggestPrompts.v1") !== "0");
    } catch (_) { showSuggest = true; }
    const empty = document.createElement("div");
    empty.className = "fw-gemini-empty" + (showSuggest ? "" : " is-suggest-hidden");
    empty.id = "fwGeminiEmpty";
    const hAttr = showSuggest ? "" : " hidden";
    const USER_NAME_KEY = "orbis.userName.v1";
    const MAX_USER_NAME_LEN = 40;
    let savedUserName = "";
    try { savedUserName = String(localStorage.getItem(USER_NAME_KEY) || "").trim().slice(0, MAX_USER_NAME_LEN); } catch (_) {}
    const greetingText = savedUserName ? ("Hello, " + esc(savedUserName)) : "Hello";
    const namePromptHtml = savedUserName
      ? '<button type="button" class="fw-gemini-chip" id="fwEditUserNameBtn" style="font-size:11px;padding:3px 9px;opacity:.68;margin-top:2px;">Change name</button>'
      : '<form id="fwUserNamePromptForm" style="display:inline-flex;align-items:center;gap:6px;margin:4px 0 6px;flex-wrap:wrap;justify-content:center;">' +
        '<input id="fwUserNameInput" type="text" maxlength="40" placeholder="What should Orbis call you?" aria-label="Your name" style="height:32px;' +
          'padding:0 12px;border-radius:999px;border:1px solid var(--line-strong,rgba(255,255,255,0.18));background:var(--surface,rgba(20,24,32,' +
            '0.72));color:var(--ink,#eef2f8);font-size:13px;width:210px;" />' +
        '<button type="submit" class="mini-btn is-accent" style="height:32px;padding:0 12px;border-radius:999px;font-size:12px;">Save</button>' +
        '</form>';
    empty.innerHTML =
      '<div class="fw-gemini-hello" id="fwGeminiHelloTitle">' + greetingText + '</div>' +
      namePromptHtml +
      '<div class="fw-gemini-sub"' + hAttr + '>Where should we start?</div>' +
      '<div class="fw-gemini-chips"' + hAttr + '>' +
      '<button type="button" class="fw-gemini-chip" data-gem-prompt="Summarize active agents, open PRs, and queue status">Summarize fleet status</button>' +
      '<button type="button" class="fw-gemini-chip" data-gem-prompt="Check provider pacing and local LLM readiness">Check usage &amp; compute</button>' +
      '<button type="button" class="fw-gemini-chip" data-gem-prompt="Help me plan the next milestone">Plan next milestone</button>' +
      '</div>';
    const nameForm = empty.querySelector("#fwUserNamePromptForm");
    if (nameForm) {
      nameForm.addEventListener("submit", (ev) => {
        ev.preventDefault();
        const inp = empty.querySelector("#fwUserNameInput");
        const val = String((inp && inp.value) || "").trim().slice(0, MAX_USER_NAME_LEN);
        if (!val) return;
        try { localStorage.setItem(USER_NAME_KEY, val); } catch (_) {}
        empty.remove();
        renderGeminiEmptyState();
      });
    }
    const editNameBtn = empty.querySelector("#fwEditUserNameBtn");
    if (editNameBtn) {
      editNameBtn.addEventListener("click", () => {
        try { localStorage.removeItem(USER_NAME_KEY); } catch (_) {}
        empty.remove();
        renderGeminiEmptyState();
        const inp = document.getElementById("fwUserNameInput");
        if (inp) inp.focus();
      });
    }
    empty.querySelectorAll("[data-gem-prompt]").forEach((chip) => {
      chip.addEventListener("click", () => {
        if (orchDraft) {
          orchDraft.value = chip.getAttribute("data-gem-prompt") || "";
          orchDraft.dispatchEvent(new Event("input", { bubbles: true }));
          orchDraft.focus();
        }
      });
    });
    orchStream.appendChild(empty);
    if (typeof window.__fwApplySuggestPromptsState === "function") {
      try { window.__fwApplySuggestPromptsState(showSuggest); } catch (_) {}
    }
  }

  function getDeepLinkedThreadId() {
    try {
      const qs = new URLSearchParams(window.location.search || "");
      const qTid = (qs.get("thread") || qs.get("tid") || "").trim();
      if (qTid) return qTid;
      const hash = String(window.location.hash || "");
      const m = hash.match(/^#(?:thread|tid)=([^&]+)/i);
      if (m && m[1]) return decodeURIComponent(m[1]).trim();
    } catch (_) {}
    return "";
  }

  if (isDockedOrch) {
    orchPage.classList.add("is-docked-main");
    chatsMain.classList.add("has-docked-orch");
    chatsMain.appendChild(orchPage);
    if (orchDraft) {
      orchDraft.placeholder = "Ask Orbis…";
    }
    const topLeft = orchPage.querySelector(".orch-top-left");
    if (topLeft && !document.getElementById("orchDockedThreadsBtn")) {
      const tBtn = document.createElement("button");
      tBtn.type = "button";
      tBtn.id = "orchDockedThreadsBtn";
      tBtn.className = "mini-btn orch-dock-threads-btn";
      tBtn.setAttribute("aria-label", "Open threads sidebar");
      tBtn.innerHTML = '<svg width="16" height="16" viewBox="0 0 18 18" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" ' +
        'aria-hidden="true"><path d="M3 4.5h12M3 9h12M3 13.5h12"/></svg>';
      tBtn.addEventListener("click", () => setDrawerOpen(true));
      topLeft.insertBefore(tBtn, topLeft.firstChild);
    }
    setActiveChatThread(null);
    window.__fwSyncComposerButtons?.();
    window.chatContext?.select();
    if (titleEl) titleEl.textContent = "New Chat";
    if (orchTitleEl) orchTitleEl.textContent = MAIN_CONSOLE_TITLE;
    orchStream.innerHTML = "";
    renderGeminiEmptyState();
    const deepTid = getDeepLinkedThreadId();
    if (deepTid) {
      window.setTimeout(() => loadThread(deepTid), 60);
    }
  }

  function resetToNewChat() {
    if (typeof clearThreadLoad === 'function') clearThreadLoad();
    setActiveChatThread(null);
    window.__fwSyncComposerButtons?.();
    window.chatContext?.select();
    window.__fwSavedMainConsoleHtml = "";
    if (titleEl) titleEl.textContent = "New Chat";
    if (orchTitleEl) orchTitleEl.textContent = MAIN_CONSOLE_TITLE;
    if (srcTagEl) srcTagEl.textContent = "Native";
    if (isDockedOrch && orchStream) {
      orchStream.innerHTML = "";
      renderGeminiEmptyState();
      renderThreadList(allThreads);
      setDrawerOpen(false);
      if (orchDraft) orchDraft.focus();
      return;
    }
    streamEl.innerHTML =
      '<div class="fw-chats-empty" id="chatsEmptyState">' +
      '<div class="fw-chats-empty-title">What are we building?</div>' +
      '<div class="fw-chats-empty-sub">Ask anything — Fleet Watch routes across your connected providers, local RAG, and subagents automatically.</div>' +
      '</div>';
    renderThreadList(allThreads);
    setDrawerOpen(false);
    const ta = document.getElementById("composerTextarea");
    if (ta) ta.focus();
  }
  if (newBtn) newBtn.addEventListener("click", resetToNewChat);
  window.fwStartNewChat = () => {
    if (!document.getElementById("tab-overview")?.classList.contains("is-active")) {
      window.switchTab("chats");
    }
    newBtn?.click();
  };
  if (clearBtn) clearBtn.addEventListener("click", resetToNewChat);

  let allSchedules = [];
  let scheduleGeneration = 0;
  let appliedScheduleGeneration = 0;

  function normStatus(obj) {
    if (!obj || typeof obj !== "object") return "";
    return String(obj.status || obj.state || "").trim().toLowerCase();
  }

  function isRunningStatus(st) {
    return ["running", "active", "working", "starting", "pending", "streaming"].includes(st);
  }

  function isCompletedStatus(st) {
    return st === "completed" || st === "done" || st === "succeeded" || st === "finished";
  }

  function isFailedStatus(st) {
    return st === "failed" || st === "error" || st === "errored";
  }

  function formatThreadSource(t) {
    if (!t || typeof t !== "object") return "Native";
    const prov = String(t.provider || "").trim();
    const model = String(t.model || "").trim();
    const provModel = [prov, model].filter(Boolean).join(" · ");
    const rawSrc = String(t.source || t.connector || "").trim();
    if (rawSrc && provModel && rawSrc.toLowerCase() !== provModel.toLowerCase() && !rawSrc.toLowerCase().includes(prov.toLowerCase())) {
      return rawSrc + " · " + provModel;
    }
    return provModel || rawSrc || "Native";
  }

  function buildDelegateItem(d, forcedStatus) {
    const delId = String(d.id || d.delegate_id || d.subagent_id || d.thread_id || "");
    const delTid = String(d.thread_id || "");
    const rawSt = forcedStatus || normStatus(d) || "completed";
    const st = isRunningStatus(rawSt) ? "running" : (isCompletedStatus(rawSt) ? "completed" : rawSt);
    const provModel = [d.provider, d.model].filter(Boolean).join(" · ");
    return {
      id: delTid || ("delegate:" + delId),
      thread_id: delTid || ("delegate:" + delId),
      title: String(d.title || d.role || d.name || delId || "Subagent"),
      status: st,
      provider: d.provider || "",
      model: d.model || "",
      source: provModel ? ("Delegate · " + provModel) : "Delegate",
      snippet: String(d.summary || d.prompt || d.task || "").slice(0, 120),
      updated_at: d.updated_at || d.finished_at || d.started_at || d.created_at || "",
      _isDelegateEntry: true,
      host_name: d.host_name,
      target_node: d.target_node,
      remote_host: d.remote_host,
      remote_environment_id: d.remote_environment_id,
      remoteChild: d.remoteChild || d.remote_child,
      parent_thread_id: d.parent_thread_id,
      _delegateId: delId,
      _delegateThreadId: delTid
    };
  }

  function collectRunningIdSet() {
    const runningIds = new Set();
    for (const turn of window.__fwWorkingTurns?.values() || []) runningIds.add(turn.threadId || MAIN_CONSOLE_ID);
    (allDelegates || []).forEach((d) => {
      if (!d || typeof d !== "object") return;
      if (isRunningStatus(normStatus(d))) {
        if (d.thread_id) runningIds.add(String(d.thread_id));
        if (d.id) runningIds.add(String(d.id));
      }
    });
    const subSnap = window.__fwOrchSubagents;
    const subs = subSnap && Array.isArray(subSnap.subs) ? subSnap.subs : [];
    subs.forEach((s) => {
      if (!s || typeof s !== "object") return;
      if (isRunningStatus(normStatus(s))) {
        if (s.thread_id) runningIds.add(String(s.thread_id));
        if (s.subagent_id) runningIds.add(String(s.subagent_id));
      }
    });
    (allThreads || []).forEach((t) => {
      if (!t || typeof t !== "object") return;
      if (isRunningStatus(normStatus(t))) {
        const tid = String(t.thread_id || t.id || "");
        if (tid) runningIds.add(tid);
      }
    });
    return runningIds;
  }

  const optimisticSideChats = new Map();
  function collectRunningItems() {
    const out = [];
    const seen = new Set();

    // A failed foreground send can leave other threads working. Use their own IDs.
    for (const turn of window.__fwWorkingTurns?.values() || []) {
      const curTid = String(turn.threadId || MAIN_CONSOLE_ID);
      const matched = curTid ? (allThreads || []).find((t) => String(t && (t.thread_id || t.id) || "") === curTid) : null;
      if (matched) {
        const tid = String(matched.thread_id || matched.id || "");
        seen.add("id:" + bareSubagentId(tid));
        out.push(Object.assign({}, matched, {
          status: "running",
          source: formatThreadSource(matched),
          snippet: matched.snippet || matched.preview || "Active orchestrator prompt…"
        }));
      } else {
        const activeKey = curTid || "active-prompt";
        seen.add("id:" + bareSubagentId(activeKey));
        const liveTitle = curTid === MAIN_CONSOLE_ID ? "Main Console" : curTid;
        out.push({
          id: activeKey,
          thread_id: curTid || "",
          title: liveTitle,
          status: "running",
          source: "Active prompt",
          snippet: "Orchestrator run in progress…",
          _isActivePrompt: true
        });
      }
    }

    for (const d of collectSubagentEntries()) {
      if (!isRunningStatus(normStatus(d))) continue;
      const item = buildDelegateItem(d, "running");
      const keys = [item._delegateThreadId, item._delegateId].filter(Boolean).map(id => "id:" + bareSubagentId(id));
      if (keys.some(key => seen.has(key))) continue;
      keys.forEach(key => seen.add(key));
      out.push(item);
    }
    for (const s of allSchedules) {
      const work = scheduleActivity(s), sid = s && (s.id || s.schedule_id || s.name);
      if (!work || !sid || seen.has("id:schedule:" + sid)) continue;
      seen.add("id:schedule:" + sid);
      out.push({ id: "schedule:" + sid, title: s.name || s.title || sid, status: "running",
        source: "Schedule", model: s.model || s.provider, startedMs: work.started_at_ms,
        snippet: String(work.run?.summary || s.prompt_preview || s.prompt || "").slice(0, 120) });
    }

    // 4. Threads with explicit running status
    (allThreads || []).forEach((t) => {
      if (!t || typeof t !== "object") return;
      if (!isRunningStatus(normStatus(t))) return;
      const tid = String(t.thread_id || t.id || "");
      const key = "id:" + bareSubagentId(tid);
      if (!tid || seen.has(key)) return;
      seen.add(key);
      out.push(Object.assign({}, t, { status: "running", source: formatThreadSource(t) }));
    });

    // 5. Running CORE gate_queue items (if array of run objects)
    const gqRun = window.liveData && window.liveData.gate_queue && window.liveData.gate_queue.running;
    if (Array.isArray(gqRun)) {
      gqRun.forEach((g, idx) => {
        if (!g || typeof g !== "object") return;
        const gid = String(g.id || g.pr || g.job_id || ("gate-" + idx));
        const key = "gate:" + gid;
        if (seen.has(key)) return;
        seen.add(key);
        out.push({
          id: "delegate:" + gid,
          thread_id: "",
          title: String(g.title || (g.pr ? ("CORE Gate PR #" + g.pr) : ("CORE Gate · " + gid))),
          status: "running",
          source: "CORE Gate",
          snippet: String(g.branch || g.stage || g.status || "Verification running…").slice(0, 120),
          _isDelegateEntry: true,
          _delegateId: gid,
          _delegateThreadId: ""
        });
      });
    }

    // 6. Optimistic side chats (immediately visible before first poll/SSE tick, deduplicated against live state)
    optimisticSideChats.forEach((sc, scKey) => {
      const tid = String(sc.thread_id || sc.id || "");
      const liveMatch = (allThreads || []).find((t) => String(t && (t.thread_id || t.id) || "") === tid);
      if (liveMatch && isRunningStatus(normStatus(liveMatch))) {
        sc.seenLiveRunning = true;
      } else if (
        liveMatch && !isRunningStatus(normStatus(liveMatch)) && normStatus(liveMatch) !== ""
        && (sc.seenLiveRunning || (Date.parse(liveMatch.completed_at || liveMatch.updated_at || "") || 0) > sc.startedMs)
      ) {
        optimisticSideChats.delete(scKey);
        const liveMsgs = Array.isArray(liveMatch.messages) ? liveMatch.messages : [];
        const lastMsg = liveMsgs.at(-1);
        upsertSideChatBubble({
          id: tid,
          threadId: tid,
          title: liveMatch.title || sc.title,
          prompt: sc.snippet,
          status: normStatus(liveMatch) || "completed",
          reply: lastMsg?.content || lastMsg?.text || liveMatch.reply || liveMatch.last_reply || ""
        });
        return;
      }
      const key = "id:" + bareSubagentId(tid);
      if (!tid || seen.has(key)) return;
      seen.add(key);
      out.push(Object.assign({}, sc, { status: "running", source: sc.source || "Side Chat" }));
    });

    return out;
  }

  function collectCompletedItems(items) {
    const runningIds = collectRunningIdSet();
    const out = [];
    const seen = new Set();

    // 1. Completed/finished /v1/delegates items
    (allDelegates || []).forEach((d) => {
      if (!d || typeof d !== "object") return;
      const st = normStatus(d);
      if (!isCompletedStatus(st)) return;
      const item = buildDelegateItem(d, "completed");
      const k1 = item._delegateThreadId ? ("id:" + item._delegateThreadId) : "";
      const k2 = item._delegateId ? ("id:" + item._delegateId) : "";
      if ((k1 && (runningIds.has(item._delegateThreadId) || seen.has(k1))) || (k2 && (runningIds.has(item._delegateId) || seen.has(k2)))) return;
      if (k1) seen.add(k1);
      if (k2) seen.add(k2);
      if (item.id) seen.add("id:" + item.id);
      out.push(item);
    });

    // 2. Settled /v1/threads records NOT currently running and NOT scheduled
    //    (/v1/threads omits status/state for completed/idle threads)
    (items || []).forEach((t) => {
      if (!t || typeof t !== "object") return;
      if (isScheduledThreadRecord(t)) return;
      const tid = String(t.thread_id || t.id || "");
      const st = normStatus(t);
      if (isRunningStatus(st) || (tid && runningIds.has(tid))) return;
      if (tid && (seen.has("id:" + tid) || (t.delegate_id && seen.has("id:" + t.delegate_id)))) return;
      if (tid) seen.add("id:" + tid);
      if (t.delegate_id) seen.add("id:" + t.delegate_id);
      out.push(Object.assign({}, t, {
        status: st || "completed",
        source: formatThreadSource(t)
      }));
    });

    return out;
  }

  function isScheduledThreadRecord(t) {
    if (!t || typeof t !== "object") return false;
    const st = String(t.status || t.state || "").toLowerCase();
    if (st === "scheduled" || !!t.schedule_id || !!t.scheduled || !!t.cron) return true;
    const hay = [t.thread_id, t.id, t.title, t.name, t.source, t.connector, t.kind].filter(Boolean).join(" ");
    return /\b(schedul|cron|wakeup|15-?min|overnight|morning review|heartbeat)\b/i.test(hay);
  }

  const SCHEDULED_SORT_STORAGE_KEY = "fw.drawerScheduledSort";
  const SCHEDULED_SORT_DEFAULT = "next_run";
  const SCHEDULED_SORT_MODES = Object.freeze(["next_run", "last_run", "status", "name_asc", "runs_desc"]);
  const SCHEDULED_STATUS_RANK = { running: 0, failed: 1, scheduled: 2, paused: 3 };

  function normalizeScheduledSortMode(mode) {
    return typeof mode === "string" && SCHEDULED_SORT_MODES.includes(mode) ? mode : SCHEDULED_SORT_DEFAULT;
  }

  function readSavedScheduledSortMode() {
    try {
      return normalizeScheduledSortMode(localStorage.getItem(SCHEDULED_SORT_STORAGE_KEY));
    } catch (_) {
      return SCHEDULED_SORT_DEFAULT;
    }
  }

  let scheduledSortMode = readSavedScheduledSortMode();

  function parseScheduledTimestampMs(value) {
    if (value == null || value === "") return null;
    if (typeof value === "number") {
      if (!Number.isFinite(value) || value <= 0) return null;
      return value < 1e12 ? Math.round(value * 1000) : Math.round(value);
    }
    if (value instanceof Date) {
      const ms = value.getTime();
      return Number.isFinite(ms) && ms > 0 ? ms : null;
    }
    if (typeof value === "string") {
      const trimmed = value.trim();
      if (!trimmed) return null;
      if (/^\d+(\.\d+)?$/.test(trimmed)) {
        const num = Number(trimmed);
        if (!Number.isFinite(num) || num <= 0) return null;
        return num < 1e12 ? Math.round(num * 1000) : Math.round(num);
      }
      const parsed = Date.parse(trimmed);
      return Number.isFinite(parsed) && parsed > 0 ? parsed : null;
    }
    return null;
  }

