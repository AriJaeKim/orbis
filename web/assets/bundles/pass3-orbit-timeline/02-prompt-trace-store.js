  const PromptTraceStore = {
    traceToolFrame,
    subscribe(fn) {
      if (typeof fn !== "function") return () => {};
      subscribers.add(fn);
      try { fn(buildCompositeSnapshot()); } catch (_) {}
      return () => { subscribers.delete(fn); };
    },
    getSnapshot() {
      return buildCompositeSnapshot();
    },
    setPendingConnection(item) {
      if (!item) {
        if (traceState.current && traceState.current.pending_connection) {
          traceState.current = null;
          notifyTraceSubscribers();
        }
        return;
      }
      traceState.current = {
        prompt_id: item.id || ("pending_" + Date.now()),
        prompt: item.text || "",
        status: "pending_connection",
        pending_connection: true,
        started_at_ms: item.createdAt || Date.now(),
        done: false,
        events: []
      };
      notifyTraceSubscribers();
    },
    startPrompt(meta) {
      const m = meta || {};
      const cur = traceState.current;
      if (m.promptId && cur?.prompt_id === m.promptId && !cur.pending_connection && !cur.done) return;
      traceState.current = {
        prompt_id: m.promptId || ("p_" + Date.now()),
        prompt: m.prompt || window.__fwLastPromptText || "",
        status: "running",
        pending_connection: false,
        provider: m.provider || null,
        model: m.model || m.modelChip || null,
        started_at_ms: m.startedAt || Date.now(),
        finished_at_ms: null,
        done: false,
        events: []
      };
      notifyTraceSubscribers();
    },
    ingestEvent(ev) {
      if (!ev || typeof ev !== "object") return;
      if (!traceState.current || traceState.current.pending_connection) {
        traceState.current = {
          prompt_id: ev.promptId || ev.prompt_id || ("p_" + Date.now()),
          prompt: window.__fwLastPromptText || "",
          status: "running",
          pending_connection: false,
          started_at_ms: Date.now(),
          done: false,
          events: []
        };
      }
      const events = Array.isArray(traceState.current.events) ? traceState.current.events.slice() : [];
      const evId = String(ev.call_id ?? ev.tool_call_id ?? ev.id ?? ev.event_id ?? "");
      let kind = String(ev.kind || ev.type || "status").toLowerCase();
      const rawMsg = String(ev.detail || ev.title || "");
      if (kind === "error" && /is ignoring \d+ unrecognized configuration setting|check for typos or deprecated settings/i.test(rawMsg)) {
        kind = "status";
        ev = Object.assign({}, ev, { kind: "status", status: "completed", title: "CLI config note" });
      }
      const title = String(ev.title || "").trim();
      const running = row => /^(running|active)$/i.test(row.status);
      const last = events[events.length - 1];
      const fallback = kind === "status" && /^Fallback to /i.test(title);
      if (fallback && last?.kind === kind && last.title === title && running(ev)) return;
      const providerStart = kind === "status" && /^(Running .+ CLI\b|Session\s*\u00b7)/i.test(title);
      const result = kind === "tool_result" || (kind === "done" && (evId || /^(running )?tool\b/i.test(title)))
        || (kind === "tool_call" && /^(done|ok|completed|failed|error)$/i.test(ev.status));
      const frame = traceToolFrame(traceState.current, events, ev.raw || ev, kind, evId, result, ev.toolKey);
      if (frame.reset || frame.ambiguous) {
        events.forEach((row, i) => {
          if (frame.ambiguous?.has(row)) events[i] = { ...row, ambiguous: true };
          else if (frame.reset && openTraceTool(row)) events[i] = { ...row, status: "unknown" };
        });
      }
      const { toolKey, toolLabel } = frame;
      const idx = frame.match ? events.indexOf(frame.match)
        : evId && !toolKey ? events.findIndex(row => !row.toolKey && row.id === evId &&
          (kind !== "delta" && kind !== "done" || row.kind === kind)) : -1;
      if (toolKey) ev = { ...ev, toolKey, toolLabel, status: ev.status || (result ? "ok" : "running") };
      if (result && idx >= 0 && (events[idx].kind === "tool_call" || events[idx].kind === "status")) {
        const call = events[idx];
        events[idx] = { ...call, status: /^(error|failed)$/i.test(ev.status) ? "error" : "done",
          detail: [call.detail, ev.detail !== call.detail && ev.detail].filter(Boolean).join("\n"),
          elapsed_ms: ev.elapsed_ms ?? call.elapsed_ms };
        kind = "tool_result";
      } else if (evId) {
        if (idx >= 0) {
          const prev = events[idx];
          events[idx] = Object.assign({}, prev, {
            title: ev.title || prev.title,
            detail: kind === "delta" ? ((prev.detail || "") + (ev.detail || "")) : (ev.detail || prev.detail || ""),
            status: ev.status || prev.status,
            elapsed_ms: typeof ev.elapsed_ms === "number" ? ev.elapsed_ms : prev.elapsed_ms
          });
        } else {
          events.push({ ...ev, id: evId });
        }
      } else if (kind === "delta" && last?.kind === "delta" && (!last.status || running(last)) && !last.id) {
        const last = Object.assign({}, events[events.length - 1]);
        last.detail = (last.detail || "") + (ev.detail || "");
        events[events.length - 1] = last;
      } else {
        const normTitle = String(ev.title || "").trim();
        const normDetail = String(ev.detail || "").trim();
        const recentStart = Math.max(0, events.length - 6);
        let isDup = false;
        for (let di = recentStart; di < events.length; di++) {
          const prevEv = events[di];
          if (!prevEv) continue;
          if (String(prevEv.kind || prevEv.type || "status").toLowerCase() === kind
            && String(prevEv.title || "").trim() === normTitle
            && String(prevEv.detail || "").trim() === normDetail) {
            isDup = true;
            break;
          }
        }
        if (!isDup || fallback || toolKey || providerStart) events.push(ev);
      }
      const evPromptId = ev.promptId || ev.prompt_id;
      const evFailed = ev.ok === false || Boolean(ev.error) || /^(error|failed)$/i.test(String(ev.status || ""));
      const isTerminalEv = kind === "done" || kind === "prompt_end";
      const ownsCurrent = !evPromptId || !traceState.current.prompt_id || evPromptId === traceState.current.prompt_id;
      if (isTerminalEv && !ownsCurrent) return;
      const isOpenRow = (row) => {
        if (!row || typeof row !== "object") return false;
        const st = String(row.status || "").toLowerCase();
        return !st || /^(running|active|working|in_progress|started|pending)$/.test(st);
      };
      if (frame.reset || isTerminalEv || ["thinking", "tool_call", "tool_result"].includes(kind) ||
          (kind === "delta" && last?.kind !== "delta")) {
        const terminalRowStatus = (evFailed || traceState.current.status === "failed") ? "error" : "done";
        events.forEach((row, i) => {
          if (row === ev) return;
          if (isTerminalEv) {
            if (isOpenRow(row)) events[i] = { ...row, status: row.ambiguous ? "unknown" : terminalRowStatus };
          } else if (running(row) && ["status", "thinking"].includes(row.kind) && (!evId || row.id !== evId)) {
            events[i] = { ...row, status: "done" };
          }
        });
      }
      if (events.length > 120) events.splice(0, events.length - 120);
      traceState.current.events = events;
      if (ev.provider && !traceState.current.provider) traceState.current.provider = ev.provider;
      if (ev.model && !traceState.current.model) traceState.current.model = ev.model;
      if (isTerminalEv) {
        traceState.current.done = true;
        traceState.current.pending_connection = false;
        traceState.current.finished_at_ms = Date.now();
        if (evFailed) {
          traceState.current.status = "failed";
          traceState.current.error = String(ev.error || ev.detail || ev.title || traceState.current.error || "error");
        } else if (traceState.current.status !== "failed") {
          traceState.current.status = "completed";
        }
      } else if (kind === "error") {
        traceState.current.status = "failed";
        traceState.current.error = ev.detail || ev.title || "error";
      }
      notifyTraceSubscribers();
    },
    syncPollSnapshot(snap) {
      if (!snap || typeof snap !== "object") return;
      if (!traceState.current) {
        this.startPrompt(snap);
      }
      const cur = traceState.current;
      if (snap.provider) cur.provider = snap.provider;
      if (snap.modelName || snap.model) cur.model = snap.modelName || snap.model;
      if (snap.statusData && snap.statusData.rag) cur.rag = snap.statusData.rag;
      if (snap.liveData) syncTraceLiveFields(snap.liveData);
      if (snap.statusData && (snap.statusData.thinking || snap.statusData.reasoning)) {
        cur.liveThinking = String(snap.statusData.thinking || snap.statusData.reasoning).trim();
      }
      if (Array.isArray(snap.thinkingLines)) {
        cur.thinkingLines = snap.thinkingLines.slice();
      }
      if (Array.isArray(snap.tasks)) {
        cur.pollTasks = snap.tasks.slice();
      }
      notifyTraceSubscribers();
    },
    syncSubagents(subSnap) {
      if (subSnap && Array.isArray(subSnap.subs)) {
        traceState.subagents = subSnap.subs.slice();
        notifyTraceSubscribers();
      }
    },
    syncAdhoc(threads) {
      if (Array.isArray(threads)) {
        traceState.adhoc = threads.slice();
        notifyTraceSubscribers();
      }
    },
    syncLive(liveData) {
      if (liveData && typeof liveData === "object") {
        syncTraceLiveFields(liveData);
        notifyTraceSubscribers();
      }
    },
    finishPrompt(res) {
      if (!traceState.current) return;
      // Another thread's turn finishing must not close the trace this store follows.
      const finishId = res?.promptId || res?.prompt_id;
      if (finishId && traceState.current.prompt_id && finishId !== traceState.current.prompt_id) return;
      traceState.current.done = true;
      traceState.current.pending_connection = false;
      traceState.current.finished_at_ms = Date.now();
      const explicitFail = Boolean(
        res && (res.error || res.ok === false || /^(failed|error)$/i.test(String(res.status || "")))
      );
      if (explicitFail) {
        traceState.current.status = "failed";
        traceState.current.error = String(res.error || traceState.current.error || "error");
      } else if (res && res.ok) {
        if (traceState.current.status !== "failed") traceState.current.status = "completed";
        if (res.provider) traceState.current.provider = res.provider;
        if (res.model) traceState.current.model = res.model;
        if (res.reply) traceState.current.reply = String(res.reply).slice(0, 320);
      }
      if (Array.isArray(traceState.current.events) && traceState.current.events.length) {
        const settledStatus = traceState.current.status === "failed" ? "error" : "done";
        traceState.current.events = traceState.current.events.map((row) => {
          if (!row || typeof row !== "object") return row;
          const st = String(row.status || "").toLowerCase();
          if (!st || /^(running|active|working|in_progress|started|pending)$/.test(st)) {
            return { ...row, status: row.ambiguous ? "unknown" : settledStatus };
          }
          return row;
        });
      }
      notifyTraceSubscribers();
    }
  };
  window.PromptTraceStore = PromptTraceStore;

  /* Wrap window.fwOrbitEmitRealTrace so all callers feed PromptTraceStore too */
  function wrapOrbitEmit() {
    const orig = window.fwOrbitEmitRealTrace;
    if (typeof orig !== "function" || orig.__fwPass3Wrapped) return;
    const wrapped = function (ev) {
      try {
        if (ev && typeof ev === "object") {
          const k = String(ev.kind || "").toLowerCase();
          if (k === "subagents_sync" && Array.isArray(ev.subs)) {
            // The orbit event carries only running agents. Keep the full feed
            // (including queued and completed agents) for the embedded view.
            PromptTraceStore.syncSubagents(window.__fwOrchSubagents || { subs: ev.subs });
          } else if (k === "prompt_start") {
            // The working-state event carries the original timer and full routing metadata.
            if (!ev.promptId) PromptTraceStore.startPrompt(ev);
          } else if (k === "prompt_end") {
            const failed = ev.ok === false || Boolean(ev.error)
              || /^(error|failed)$/i.test(String(ev.status || ""));
            PromptTraceStore.finishPrompt({
              ok: !failed,
              error: failed ? (ev.error || ev.detail || ev.title || "error") : undefined,
              status: ev.status,
              promptId: ev.promptId || ev.prompt_id,
              provider: ev.provider,
              model: ev.model,
              reply: ev.reply
            });
          } else if (k && !ev.mirrored) {
            PromptTraceStore.ingestEvent(ev);
          }
        }
      } catch (_) {}
      return orig.apply(this, arguments);
    };
    wrapped.__fwPass3Wrapped = true;
    window.fwOrbitEmitRealTrace = wrapped;
  }
  wrapOrbitEmit();

  /* ── Shared View Preference (Mode-Aware: Default/Vibe=Orbit, Eng/Complex=Timeline) */

  let userPinnedChatView = null; /* "orbit" | "timeline" | null */
  let activeStageCtl = null;
  let offlineStageCtl = null;

  function resolveChatStageView() {
    if (userPinnedChatView === "orbit" || userPinnedChatView === "timeline") {
      return userPinnedChatView;
    }
    return isOrbitDefaultMode() ? "orbit" : "timeline";
  }

  /* ── T3-Style Inline Execution Timeline Renderer (Zero Fake Data) ─────── */

  /* Execution start of a delegate; queue time (created_at) is only a fallback. */
  function delegateStampMs(raw) {
    if (raw == null || raw === "") return null;
    const epoch = typeof raw === "number" || /^\d+$/.test(raw) ? Number(raw) : NaN;
    const ms = Number.isFinite(epoch) ? (epoch < 1e11 ? epoch * 1000 : epoch) : Date.parse(raw);
    return Number.isFinite(ms) && ms > 0 ? ms : null;
  }

