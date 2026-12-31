  function firstScheduledTimestampMs() {
    for (let i = 0; i < arguments.length; i++) {
      const ms = parseScheduledTimestampMs(arguments[i]);
      if (ms !== null) return ms;
    }
    return null;
  }

  function parseScheduledRunCount(obj, hist) {
    if (obj && typeof obj.run_count === "number" && Number.isFinite(obj.run_count) && obj.run_count >= 0) {
      return Math.floor(obj.run_count);
    }
    if (obj && typeof obj.run_count === "string" && /^\d+$/.test(obj.run_count.trim())) {
      return Number(obj.run_count.trim());
    }
    if (Array.isArray(hist)) return hist.length;
    if (obj && Array.isArray(obj.run_history)) return obj.run_history.length;
    if (obj && Array.isArray(obj.history)) return obj.history.length;
    return null;
  }

  function getScheduledItemTitle(item) {
    return String((item && (item.title || item.name || item.thread_id || item.id || item.schedule_id)) || "");
  }

  function compareScheduledTitles(a, b) {
    return getScheduledItemTitle(a).localeCompare(getScheduledItemTitle(b), undefined, { sensitivity: "base" });
  }

  function getScheduledItemNextRunMs(item) {
    if (!item || typeof item !== "object") return null;
    if (typeof item._nextRunMs === "number" && Number.isFinite(item._nextRunMs) && item._nextRunMs > 0) return item._nextRunMs;
    if (item._nextRunMs === null) return null;
    return firstScheduledTimestampMs(item.next_run_at, item.next_run_ms, item.next_fire_at, item.next_at);
  }

  function getScheduledItemLastRunMs(item) {
    if (!item || typeof item !== "object") return null;
    if (typeof item._lastRunMs === "number" && Number.isFinite(item._lastRunMs) && item._lastRunMs > 0) return item._lastRunMs;
    if (item._lastRunMs === null) return null;
    const lr = item.lastRun && typeof item.lastRun === "object" ? item.lastRun : null;
    return firstScheduledTimestampMs(item.last_run_at, item.last_run_ms, lr && lr.finished_at, lr && lr.started_at, item.updated_at);
  }

  function getScheduledItemRunCount(item) {
    if (!item || typeof item !== "object") return null;
    if (typeof item._runCount === "number" && Number.isFinite(item._runCount) && item._runCount >= 0) return Math.floor(item._runCount);
    if (item._runCount === null) return null;
    return parseScheduledRunCount(item, null);
  }

  function getScheduledItemStatus(item) {
    return String((item && (item.status || item.state)) || "").toLowerCase();
  }

  function isScheduledItemPaused(item) {
    return getScheduledItemStatus(item) === "paused" || Boolean(item && (item.paused === true || item.enabled === false));
  }

  function compareScheduledItems(a, b, mode) {
    const m = normalizeScheduledSortMode(mode);
    if (m === "name_asc") {
      return compareScheduledTitles(a, b);
    }
    if (m === "status") {
      const sa = getScheduledItemStatus(a);
      const sb = getScheduledItemStatus(b);
      const ra = Object.prototype.hasOwnProperty.call(SCHEDULED_STATUS_RANK, sa) ? SCHEDULED_STATUS_RANK[sa] : 4;
      const rb = Object.prototype.hasOwnProperty.call(SCHEDULED_STATUS_RANK, sb) ? SCHEDULED_STATUS_RANK[sb] : 4;
      if (ra !== rb) return ra - rb;
      return compareScheduledTitles(a, b);
    }
    if (m === "last_run") {
      const la = getScheduledItemLastRunMs(a);
      const lb = getScheduledItemLastRunMs(b);
      if (la === null && lb !== null) return 1;
      if (la !== null && lb === null) return -1;
      if (la !== null && lb !== null && la !== lb) return lb - la;
      return compareScheduledTitles(a, b);
    }
    if (m === "runs_desc") {
      const ca = getScheduledItemRunCount(a);
      const cb = getScheduledItemRunCount(b);
      if (ca === null && cb !== null) return 1;
      if (ca !== null && cb === null) return -1;
      if (ca !== null && cb !== null && ca !== cb) return cb - ca;
      return compareScheduledTitles(a, b);
    }
    // Default: "next_run" (active before paused; soonest next run first; unknown/missing last)
    const pa = isScheduledItemPaused(a) ? 1 : 0;
    const pb = isScheduledItemPaused(b) ? 1 : 0;
    if (pa !== pb) return pa - pb;
    const na = getScheduledItemNextRunMs(a);
    const nb = getScheduledItemNextRunMs(b);
    if (na === null && nb !== null) return 1;
    if (na !== null && nb === null) return -1;
    if (na !== null && nb !== null && na !== nb) return na - nb;
    return compareScheduledTitles(a, b);
  }

  function sortScheduledItems(items, mode) {
    const resolvedMode = normalizeScheduledSortMode(mode === undefined ? scheduledSortMode : mode);
    return (Array.isArray(items) ? items.slice() : []).sort((a, b) => {
      const pinDiff = Number(Boolean(b && b.pinned)) - Number(Boolean(a && a.pinned));
      if (pinDiff !== 0) return pinDiff;
      return compareScheduledItems(a, b, resolvedMode);
    });
  }

  function syncScheduledSortBarVisibility(isSearch) {
    if (!schedSortBar) return;
    const searching = typeof isSearch === "boolean"
      ? isSearch
      : Boolean(searchInput && String(searchInput.value || "").trim());
    const isWorkers = typeof activeSidebarTab !== "undefined" && activeSidebarTab === "workers";
    schedSortBar.hidden = isWorkers || searching || activeFilter !== "scheduled";
  }

  function setScheduledSortMode(mode) {
    scheduledSortMode = normalizeScheduledSortMode(mode);
    try {
      localStorage.setItem(SCHEDULED_SORT_STORAGE_KEY, scheduledSortMode);
    } catch (_) {}
    if (schedSortSelect && schedSortSelect.value !== scheduledSortMode) {
      schedSortSelect.value = scheduledSortMode;
    }
    if (activeFilter === "scheduled") {
      renderThreadList(allThreads, false);
    }
    return scheduledSortMode;
  }

  if (schedSortSelect) {
    schedSortSelect.value = scheduledSortMode;
    schedSortSelect.addEventListener("change", () => {
      setScheduledSortMode(schedSortSelect.value);
    });
  }
  syncScheduledSortBarVisibility(false);

  window.__fwDrawerScheduledSort = {
    MODES: SCHEDULED_SORT_MODES,
    get: () => scheduledSortMode,
    set: (mode) => setScheduledSortMode(mode),
    sortItems: (items, mode) => sortScheduledItems(items, mode)
  };

  function scheduleActivity(s) {
    const hist = Array.isArray(s?.run_history) ? s.run_history : [];
    const run = hist.length ? (hist.findLast(r => r?.run_status === "running") ||
      hist.findLast(r => scheduleRunActive(r?.status) && r.run_status !== "queued")) : s?.lastRun;
    if (hist.length ? !run : !(s?.running || scheduleRunActive(run?.status || s?.last_run_status || s?.status))) return null;
    const started_at_ms = run?.fired_at_ms || run?.started_at_ms || s.last_run_at_ms;
    return { status: "running", run, started_at_ms, messages: run?.messages || s.messages,
      work_items: run?.work_items || s.work_items, prompt: s.prompt || s.prompt_preview, summary: run?.output || run?.summary };
  }
  function scheduleRunActive(status) {
    return ["pending", "running", "working", "streaming"].includes(status);
  }
  function scheduleRunChanged(run, shown) {
    return run?.occurrence_id !== shown?.occurrence_id || run?.run_number !== shown?.run_number ||
      run?.run_status !== shown?.run_status || run?.status !== shown?.status || run?.summary !== shown?.summary ||
      run?.updated_at_ms !== shown?.updated_at_ms ||
      (run?.output !== undefined && run.output !== shown?.output);
  }
  function collectScheduledItems() {
    const out = [];
    const seen = new Set();
    // 1. Threads tagged/named as scheduled
    (allThreads || []).forEach((t) => {
      if (!isScheduledThreadRecord(t)) return;
      const tid = String(t.thread_id || t.id || "");
      const key = "thr:" + (tid || String(t.title || ""));
      if (seen.has(key)) return;
      seen.add(key);
      const tLastRun = t.lastRun && typeof t.lastRun === "object" ? t.lastRun : null;
      out.push(Object.assign({}, t, {
        _nextRunMs: firstScheduledTimestampMs(t._nextRunMs, t.next_run_at, t.next_run_ms, t.next_fire_at, t.next_at),
        _lastRunMs: firstScheduledTimestampMs(t._lastRunMs, t.last_run_at, t.last_run_ms, tLastRun && tLastRun.finished_at, tLastRun && tLastRun.started_at, t.updated_at),
        _runCount: parseScheduledRunCount(t, null)
      }));
    });
    // 2. Native /v1/schedules records (daemon returns { items: [...] })
    const nativeList = Array.isArray(allSchedules) ? allSchedules : [];
    nativeList.forEach((s) => {
      if (!s || typeof s !== "object") return;
      const sid = String(s.id || s.schedule_id || s.name || ""), key = "sch:" + sid;
      if (!sid || seen.has(key)) return;
      seen.add(key);
      const paused = s.status === "paused" || s.enabled === false || s.paused === true;
      const hist = Array.isArray(s.run_history) ? s.run_history : null;
      const lastRun = hist?.at(-1) || s.lastRun, lastSt = String(lastRun?.status || s.last_run_status || "").toLowerCase();
      const isRunningNow = scheduleActivity(s);
      const cadenceObj = s.cadence;
      let cadence = String(s.cron || s.schedule || s.expression || "");
      if (!cadence && cadenceObj && typeof cadenceObj === "object") {
        if (cadenceObj.every_minutes) cadence = "every " + cadenceObj.every_minutes + "m";
        else if (cadenceObj.every_hours) cadence = "every " + cadenceObj.every_hours + "h";
        else if (cadenceObj.interval_secs) cadence = "every " + Math.round(cadenceObj.interval_secs / 60) + "m";
        else if (cadenceObj.cron) cadence = String(cadenceObj.cron);
        else if (cadenceObj.kind) cadence = String(cadenceObj.kind);
      } else if (!cadence && typeof cadenceObj === "string") {
        cadence = cadenceObj;
      }
      if (!cadence) cadence = "scheduled";
      const runCount = parseScheduledRunCount(s, hist);
      const runCountDisplay = runCount !== null ? runCount : 0;
      // Native schedules have their own history even when they share a target.
      out.push({
        id: "schedule:" + sid, thread_id: "schedule:" + sid, schedule_id: sid,
        _isScheduleEntry: true, _scheduleObj: s,
        _nextRunMs: firstScheduledTimestampMs(s.next_run_at, s.next_run_ms, s.next_fire_at, s.next_at),
        _lastRunMs: firstScheduledTimestampMs(s.last_run_at, s.last_run_ms, lastRun && lastRun.finished_at, lastRun && lastRun.started_at, s.updated_at),
        _runCount: runCount,
        title: String(s.name || s.title || sid),
        status: isRunningNow ? "running" : (paused ? "paused" : (lastSt === "failed" ? "failed" : "scheduled")),
        source: (s.provider ? (s.provider + " · ") : "") + cadence + " · " + runCountDisplay + " runs",
        snippet: String((lastRun && lastRun.summary) || s.last_outcome || s.prompt || "")
      });
    });
    // 3. Fallback: window.liveData.scheduled_tasks (T3 / live snapshot)
    const ldSched = window.liveData && window.liveData.scheduled_tasks;
    const liveItems = Array.isArray(ldSched)
      ? ldSched
      : (ldSched && Array.isArray(ldSched.items) ? ldSched.items : (ldSched && Array.isArray(ldSched.schedules) ? ldSched.schedules : []));
    liveItems.forEach((s) => {
      if (!s || typeof s !== "object") return;
      const sid = String(s.task_id || s.id || s.schedule_id || s.name || ""), key = "sch:" + sid;
      if (!sid || seen.has(key)) return;
      seen.add(key);
      const enabled = s.enabled !== false && s.paused !== true;
      const cadence = String(s.cron || s.schedule || s.expression || "scheduled");
      const rawTargetTid = String(s.thread_id || s.output_thread_id || s.target_thread_id || "").trim();
      const targetTid = /^main-console$/i.test(rawTargetTid) ? "" : rawTargetTid;
      const liveHist = Array.isArray(s.run_history) ? s.run_history : (Array.isArray(s.history) ? s.history : null);
      const liveLastRun = liveHist && liveHist.length ? liveHist[liveHist.length - 1] : (s.lastRun && typeof s.lastRun === "object" ? s.lastRun : null);
      out.push({
        id: "schedule:" + sid, thread_id: "schedule:" + sid, schedule_id: sid,
        _isScheduleEntry: true, _t3Task: s, _targetThreadId: targetTid,
        _nextRunMs: firstScheduledTimestampMs(s.next_run_at, s.next_run_ms, s.next_fire_at, s.next_at),
        _lastRunMs: firstScheduledTimestampMs(s.last_run_at, s.last_run_ms, liveLastRun && liveLastRun.finished_at, liveLastRun && liveLastRun.started_at, s.updated_at),
        _runCount: parseScheduledRunCount(s, liveHist),
        title: String(s.name || s.title || sid),
        status: scheduleActivity(s) ? "running" : enabled ? "scheduled" : "paused",
        source: "Schedule · " + cadence,
        snippet: String(s.next_run_at ? ("next " + s.next_run_at) : (s.prompt || ""))
      });
    });
    return out;
  }

  const T3_ROOT = "/v1/integrations/t3";
  const T3_THREADS = T3_ROOT + "/threads";
  const T3_REFRESH_MS = 15000;
  const T3_IDLE_REFRESH_MS = 55000;
  let t3IdleReadMs = 0;
  const t3Status = document.getElementById("t3Bridge");
  let t3Page = [], t3Next = null, t3Loading = false, t3Error = "";
  const T3_SEND_TIMEOUT_MS = 30_000; // Includes the daemon CLI deadline and network latency.
  async function t3Request(path, body, signal, poll) {
    const init = { credentials: "same-origin", cache: "no-store" };
    if (body) Object.assign(init, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });
    if (signal) init.signal = signal;
    if (poll?.etag) init.headers = { "If-None-Match": poll.etag };
    const response = await fetch(path, init);
    if (poll?.etag && response.status === 304) return null;
    if (poll) poll.etag = response.headers?.get("ETag");
    const data = await response.json();
    if (!response.ok) {
      const error = new Error(data?.error?.code || data?.error || "T3 unavailable");
      error.status = response.status;
      throw error;
    }
    return data;
  }
  function t3List(id, labels, empty) {
    document.getElementById(id).replaceChildren(...(labels.length ? labels : [empty]).map(label => {
      const item = document.createElement("li");
      item.textContent = label;
      return item;
    }));
  }
  let t3Snapshot = [];
  function t3Option(id, defaultChecked = false) {
    const input = document.getElementById(id);
    const key = "fw." + id + ".v1";
    let saved = null;
    try { saved = localStorage.getItem(key); } catch (_) {}
    input.checked = saved === null ? defaultChecked : saved === "1";
    input.onchange = () => {
      try { localStorage.setItem(key, input.checked ? "1" : "0"); } catch (_) {}
      refreshT3Views();
      if (input.checked) t3Monitor();
    };
    return input;
  }
  const t3Console = t3Option("t3Console", true);
  const t3Running = t3Option("t3Running", true);
  window.__fwReadT3Subs = async () => {
    if (!t3Running.checked) return [];
    const data = await t3Request(T3_ROOT, null, AbortSignal.timeout(4000));
    if (data?.t3_subagents === null && Array.isArray(data?.t3_projects)) throw new Error("T3 unavailable");
    return Array.isArray(data?.t3_subagents) ? data.t3_subagents : [];
  };
  let t3Connected = false, t3PublishedSig = "";
  // Publish live T3 running threads so the agent pill and Orbit "T3 Agents" node share one count.
  function t3PublishAgents() {
    const seen = new Set();
    const threads = [];
    if (t3Connected) {
      for (const t of t3RunningThreads()) {
        if (!t || !t.id || seen.has(t.id)) continue;
        seen.add(t.id);
        threads.push({ id: t.id, title: t.title || "", model: t.model || "" });
      }
    }
    const info = { enabled: !!t3Running.checked, connected: t3Connected && !!t3Running.checked, running: threads.length, threads };
    window.__fwT3Agents = info;
    const sig = JSON.stringify([info.connected, threads.map(t => t.id + "|" + t.title)]);
    if (sig === t3PublishedSig) return;
    t3PublishedSig = sig;
    try { if (typeof window.__fwRefreshOrchPipeline === "function") window.__fwRefreshOrchPipeline(); } catch (_) {}
    try { if (window.__fwOrbit && typeof window.__fwOrbit.setT3Agents === "function") window.__fwOrbit.setT3Agents(info); } catch (_) {}
  }
  function refreshT3Views() {
    t3PublishAgents();
    if (typeof activeFilter !== "undefined" && activeFilter === "running" && (typeof searchInput === "undefined" || !searchInput.value)) t3Recent();
    if (typeof updateFloatingPill === "function") updateFloatingPill();
    else if (typeof renderMainConsoleLiveFeed === "function") renderMainConsoleLiveFeed();
  }
  function t3RunningThreads() {
    if (!t3Running.checked) return [];
    const active = new Map();
    for (const t of t3Snapshot) {
      if (t?.id && !t.archived && (t.openRun || isRunningStatus(t.status))) active.set(t.id, t);
    }
    return [...active.values()];
  }
  function t3Outputs() {
    if (!t3Console.checked) return [];
    return t3Snapshot.flatMap(t => {
      const hasRecent = Array.isArray(t.recent_outputs), outs = hasRecent ? t.recent_outputs : [];
      const title = "T3 · " + (t.title || t.id), model = t.model || t.provider;
      const base = { kind: "t3", id: t.id, thread: t, title };
      if (!hasRecent) {
        if (!(t.openRun || t.settled || (t.status && t.status !== "idle"))) return [];
        const st = t.settled && !t.openRun ? "settled" : t.status || "running";
        const meta = [st, model].filter(Boolean).join(" · ");
        return [{ ...base, status: st, meta, ...feedExcerpt(t.preview || st), ts: t.updated_at, at: t.updated_at }];
      }
      return outs.map((o, i) => {
        const st = o?.streaming ? "running" : (t.settled ? "settled" : "completed");
        const meta = [st, model].filter(Boolean).join(" · ");
        const oid = "t3:" + t.id + ":" + (o?.id || i);
        return { ...base, outputId: oid, status: st, meta,
          attachments: Array.isArray(o?.attachments) ? o.attachments : [],
          ...feedExcerpt(o?.text || "", undefined, o?.image_refs), ts: o?.created_at || t.updated_at, at: o?.created_at };
      }).filter(x => x.text || x.attachments.length || x.media?.length);
    });
  }
  const T3_FIRST_PAGE_TTL_MS = 2500;
  let t3FirstPending, t3FirstPage, t3FirstTag, t3FirstExpiresMs = 0;
  function t3ListPage(offset = 0, force = false) {
    if (offset) return t3Request(T3_THREADS + "?offset=" + offset);
    if (t3FirstPending) return t3FirstPending;
    if (force) t3FirstExpiresMs = 0;
    if (Date.now() < t3FirstExpiresMs) return Promise.resolve(t3FirstPage);
    const poll = { etag: t3FirstTag };
    t3FirstPending = t3Request(T3_THREADS + "?offset=0", null, undefined, poll).then(fresh => {
      const page = fresh || t3FirstPage; // An unchanged list answers 304 without a body.
      if (Array.isArray(page?.threads)) {
        [t3FirstPage, t3FirstTag] = [page, poll.etag];
        t3FirstExpiresMs = Date.now() + T3_FIRST_PAGE_TTL_MS;
      }
      return page;
    }).finally(() => { t3FirstPending = null; });
    return t3FirstPending;
  }
  let t3Pending;
  function bridgeRows() {
    const rows = new Map([...t3Snapshot, ...t3Page].map(t => [t.id, { ...t, id: "t3:" + t.id, source: "T3" }]));
    for (const p of window.FW_PROJECTS_API?.list() || []) {
      const id = p.orchestrator_thread_id;
      if (id?.startsWith("t3:") && !rows.has(id.slice(3))) rows.set(id.slice(3), { id, title: p.name, source: "T3" });
    }
    return Array.from(rows.values());
  }
  async function t3Monitor({ polling = false } = {}) {
    if (t3Pending) return t3Pending;
    t3Pending = Promise.all([
      t3Request(T3_ROOT).catch(() => null),
      t3ListPage(0, !polling).catch(() => null)
    ]).then(([data, page]) => {
      const bridge = data?.bridge;
      const state = bridge?.up === true ? "Online" : bridge?.up === false ? "Offline" : "Unknown";
      t3Status.textContent = ["Bridge " + state, bridge?.port != null && "Port " + bridge.port,
        bridge?.latency_ms != null && bridge.latency_ms + " ms"].filter(Boolean).join(" · ");
      const projects = data?.t3_projects;
      t3List("t3ProjectList", Array.isArray(projects) ? projects.map(p => p?.title || p?.id || "Unknown") : ["Unknown"], "No projects");

      // Open runs cover all pages. Recent threads supply titles and live subagent counts.
      const leases = data?.t3_leases;
      const runs = new Map();
      if (Array.isArray(leases)) {
        for (const lease of leases) if (lease?.thread_id) runs.set(lease.thread_id, lease.status || "Open run");
      }
      const snapshot = new Map();
      const rows = [];
      if (Array.isArray(page?.threads)) {
        for (const thread of page.threads) {
          if (!thread?.id) continue;
          const count = thread.subagents_count;
          const openRun = runs.has(thread.id);
          snapshot.set(thread.id, { ...thread, openRun, status: runs.get(thread.id) || thread.status });
          const running = openRun || isRunningStatus(thread.status);
          if (!running && !(count > 0)) continue;
          rows.push([thread.title || thread.id, thread.project, running && "Active",
            (Number.isInteger(count) && count >= 0 ? count : "?") + (count === 1 ? " subagent" : " subagents")
          ].filter(Boolean).join(" · "));
        }
      }
      for (const [id, status] of runs) {
        if (snapshot.has(id)) continue;
        rows.push(id + " · Open run · ? subagents");
        snapshot.set(id, { id, openRun: true, status });
      }
      t3Snapshot = Array.from(snapshot.values());
      window.__fwT3Threads = bridgeRows();
      const chat = typeof currentT3 === "function" ? currentT3() : null, live = chat && snapshot.get(chat.id);
      if (chat && (live || Array.isArray(leases))) {
        chat.work = live || {};
        syncRemoteWork({ ...chat.work, messages: chat.messages });
        window.__fwSteerQueue?.render?.();
      }
      t3Connected = bridge?.up === true || Array.isArray(leases) || Array.isArray(page?.threads);
      t3PublishAgents();
      if (!Array.isArray(leases)) rows.push("Open runs unknown");
      if (!Array.isArray(page?.threads)) rows.push("Thread details and subagents unknown");
      else if (page.next_offset != null) rows.push("Subagent counts cover recent threads only");
      t3List("t3Activity", rows, "No active threads or subagents");
      if (t3Console.checked || t3Running.checked) refreshT3Views();
    }).finally(() => { t3Pending = null; });
    return t3Pending;
  }
  document.getElementById("t3Refresh").onclick = t3Monitor;
  t3Monitor();

  function t3Button(label, action) {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "mini-btn";
    button.textContent = label;
    button.onclick = action;
    return button;
  }
  const T3_RECENT_ROWS = 3;
