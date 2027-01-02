      async function readTurnMessages(signal = AbortSignal.timeout(TRACE_TIMEOUT_MS)) {
        const res = await fetch(threadPath, { cache: "no-store", signal });
        if (!res.ok) return null;
        const data = await res.json();
        const msgs = data?.messages || data?.thread?.messages;
        if (!Array.isArray(msgs) || !current()) return null;
        return msgs;
      }
      turn.snapshotHistory = async (signal) => {
        const SNAPSHOT_TIMEOUT_MS = 300;
        const snapshot = new AbortController();
        const abort = () => snapshot.abort();
        if (signal?.aborted) abort();
        signal?.addEventListener("abort", abort, { once: true });
        const timer = setTimeout(abort, SNAPSHOT_TIMEOUT_MS);
        try {
          turn.priorMessageCount = (await readTurnMessages(snapshot.signal))?.length;
        } catch (_) {
          // Still send, but never infer success from an unknown history.
          turn.priorMessageCount = undefined;
        } finally {
          clearTimeout(timer);
          signal?.removeEventListener("abort", abort);
        }
      };

      // A dropped POST does not cancel a daemon turn. Never enqueue a confirmed run again.
      turn.recoverReply = async (prompt, signal, receipt) => {
        const RETRY_MS = 1000;
        const DISCONNECT_LIMIT_MS = 30000;
        const SAVE_GRACE_MS = 5000;
        let lastSeen = Date.now();
        let finished = 0;
        let replyId;
        async function findSavedReply() {
          try {
            if (!replyId && !Number.isInteger(turn.priorMessageCount)) return null;
            const msgs = await readTurnMessages();
            if (!msgs || signal.aborted || !current()) return null;
            if (replyId) {
              const saved = msgs.find(msg => msg.id === replyId && msg.role === "assistant");
              return saved ? { ...saved.metadata, ok: true, reply: saved.content, message_id: saved.id, thread_id: threadId } : null;
            }
            const index = msgs.findLastIndex(msg => msg?.role === "user" && msg.content === prompt);
            const reply = index >= turn.priorMessageCount && msgs[index + 1];
            // Allow for clock skew and second-resolution daemon timestamps.
            if (reply?.role === "assistant" && Date.parse(reply.created_at) >= turn.startedAt - 15_000) {
              return { ok: true, reply: reply.content, message_id: reply.id, thread_id: threadId };
            }
          } catch (_) { /* The thread may also be temporarily unreachable. */ }
          return null;
        }

        // A hide/show can happen entirely while the browser has suspended the retry timer.
        const page = typeof document !== "undefined" ? document : null;
        let resumed = false;
        let wake;
        const visibilityChanged = () => {
          if (!page.hidden) {
            resumed = true;
            lastSeen = Date.now();
            finished = 0;
          }
          wake?.();
        };
        const wait = () => new Promise(resolve => {
          const timer = page?.hidden ? null : setTimeout(done, RETRY_MS);
          function done() {
            if (timer !== null) if (timer && typeof clearTimeout === "function") clearTimeout(timer);
            signal.removeEventListener("abort", done);
            wake = null;
            resolve();
          }
          wake = done;
          signal.addEventListener("abort", done, { once: true });
        });
        // Recheck the durable trace after navigation. The daemon also checks
        // the same prompt ID under the lock that signals cancellation.
        let stopping = false;
        const matchesTurn = snap => snap?.found === true && snap.turn?.thread_id === threadId
          && snap.turn.prompt_id === promptId && snap.turn.status === snap.status;
        const stillRecovering = () => current() && turn.requestInterrupt === requestInterrupt && !signal.aborted;
        const reportStop = message => {
          if (receipt) receipt.textContent = message;
          if (window.__fwWorkingTurn === turn) showToast(message);
        };
        async function requestInterrupt() {
          if (stopping || !stillRecovering()) return;
          stopping = true;
          reportStop("Requesting stop…");
          try {
            const snap = await pollPromptTrace(true);
            if (!stillRecovering()) return;
            if (traceDone || !matchesTurn(snap) || snap.done !== false || !["accepted", "running"].includes(snap.status)) {
              throw new Error("Active prompt not confirmed");
            }
            const response = await fetch(threadPath + "/interrupt", {
              method: "POST", credentials: "same-origin", redirect: "error",
              headers: { "Content-Type": "application/json" },
              body: JSON.stringify({ expected_prompt_id: promptId }),
              signal: AbortSignal.timeout(TRACE_TIMEOUT_MS)
            });
            if (response.status !== 202) throw new Error("HTTP " + response.status);
            const ack = await response.json();
            if (ack?.thread_id !== threadId || ack.interrupt_requested !== true) throw new Error("Unexpected stop receipt");
            if (stillRecovering()) reportStop("Stop requested. Waiting for confirmation…");
          } catch (_) {
            stopping = false;
            if (stillRecovering()) reportStop("Stop unconfirmed. Still checking the turn. You can retry Stop.");
          } finally {
            wake?.();
          }
        }
        turn.requestInterrupt = requestInterrupt;
        page?.addEventListener("visibilitychange", visibilityChanged);
        try {
          while (current() && !signal.aborted) {
            if (page?.hidden) {
              await wait();
              continue;
            }
            const justResumed = resumed;
            resumed = false;
            const expired = Date.now() - lastSeen >= DISCONNECT_LIMIT_MS;
            const snap = expired ? null : await pollPromptTrace(true).catch(() => null);
            if (!current() || signal.aborted) break;
            if (page?.hidden || resumed) continue;
            if (snap?.found) lastSeen = Date.now();
            if (matchesTurn(snap)) turn.savedByDaemon = true;
            if (snap?.status === "interrupted" && snap.done === true && matchesTurn(snap)
                && snap.turn.error === "prompt_interrupted") {
              return { ok: false, aborted: true, error: "stopped" };
            }
            if (snap?.status === "failed" || snap?.status === "interrupted" || snap?.status === "cancelled") {
              return { ok: false, error: snap.turn?.error === "daemon_restarted"
                ? "The daemon restarted and interrupted this turn." : snap.turn?.error || snap.status };
            }
            if (snap?.turn?.thread_id === threadId && snap.status === "completed") replyId = snap.turn.reply_id;
            if (snap?.found && snap.done) finished ||= lastSeen;
            if (justResumed || (snap && (!snap.found || snap.done))) {
              const saved = await findSavedReply();
              if (saved) return saved;
              if (!current() || signal.aborted) break;
              if (page?.hidden || resumed) continue;
            }
            if (expired || (turn.accepted && snap && !snap.found) || (finished && lastSeen - finished >= SAVE_GRACE_MS)) {
              const saved = await findSavedReply();
              if (saved) return saved;
              if (page?.hidden || resumed) continue;
              break;
            }
            await wait();
          }
        } finally {
          if (turn.requestInterrupt === requestInterrupt) delete turn.requestInterrupt;
          page?.removeEventListener("visibilitychange", visibilityChanged);
        }
        return { ok: false, error: "Lost connection to the running turn. Check the thread before retrying." };
      };

      if (promptId && !window.FW_DEMO && !window.fwDemoActive?.() && typeof window.EventSource === "function") {
        try {
          const traceUrl = tracePath + "&stream=1";
          const es = new window.EventSource(traceUrl);
          turn.traceSource = es;
          let sseSawEvent = false;
          let sseFailed = false;
          const onTraceMsg = (ev) => {
            if (!current() || turn.traceSource !== es) {
              try { es.close(); } catch (_) {}
              return;
            }
            // Native connection errors also fire the named "error" listener, without message data.
            if (!ev.data) return;
            let payload;
            try { payload = JSON.parse(ev.data); } catch (_) { return; }
            if (!payload || typeof payload !== "object") return;
            const list = Array.isArray(payload) ? payload : ("events" in payload ? payload.events : [payload]);
            if (!Array.isArray(list) || list.some(item => !item || typeof item !== "object" || Array.isArray(item))) return;
            const done = ev.type === "done" || payload.done === true;
            if (!done && list.length === 0) return;
            sseSawEvent = true;
            if (cLiveStatus.textContent !== "Trace: Live SSE") cLiveStatus.textContent = "Trace: Live SSE";
            if ((payload.rag_trace || payload.rag) && latestWorkSnapshot) {
              latestWorkSnapshot.ragTrace = payload.rag_trace || payload.rag;
              if (payload.rag_context_preview) latestWorkSnapshot.ragContextPreview = payload.rag_context_preview;
            }
            const idMatch = ev.type === "trace" ? /^(?:[A-Za-z0-9_]+-)?(\d+)$/.exec(String(ev.lastEventId || "")) : null;
            const parsedSeq = idMatch ? Number(idMatch[1]) : 0;
            const endSeq = Number.isSafeInteger(parsedSeq) && parsedSeq > 0 ? parsedSeq : 0;
            list.forEach((item, idx) => {
              if (!item.kind && ev.type && ev.type !== "message") item.kind = ev.type;
              if (String(item.kind || "").toLowerCase() === "rag" && latestWorkSnapshot && !latestWorkSnapshot.ragTrace) {
                latestWorkSnapshot.ragTrace = {
                  engine: item.rag_engine,
                  status: item.rag_status || item.status, reason: item.rag_reason,
                  hits: item.rag_hits,
                  latency_ms: item.rag_latency_ms
                };
              }
              const itemSeq = endSeq >= list.length
                ? (endSeq - list.length + idx + 1)
                : (idx === list.length - 1 ? endSeq : 0);
              acceptTrace(item, itemSeq);
            });
            if (done) {
              window.fwChatViewport?.flush();
              traceDone = true;
              try { es.close(); } catch (_) {}
              if (turn.traceSource === es) turn.traceSource = null;
            }
          };
          es.onmessage = onTraceMsg;
          // Replayed events after a restart or gap restart below the old cursor.
          es.addEventListener("resnapshot_required", () => {
            if (current() && turn.traceSource === es) traceCursor = 0;
          });
          ["trace", "prompt_trace", "thinking", "tool_call", "tool_result", "delta", "status", "rag", "done", "error"].forEach((evName) => {
            es.addEventListener(evName, onTraceMsg);
          });
          es.onerror = () => {
            if (sseFailed) return;
            if (!sseSawEvent || es.readyState === window.EventSource.CLOSED) {
              sseFailed = true;
              try { es.close(); } catch (_) {}
              if (turn.traceSource === es) turn.traceSource = null;
              if (current()) {
                cLiveStatus.textContent = "Trace: Polling fallback";
              }
            }
          };
        } catch (_) {}
      }

      let renderedTasks;
      function renderTasksList(tasks) {
        const list = Array.isArray(tasks) && tasks.length ? tasks : [];
        const key = JSON.stringify(list);
        if (key === renderedTasks) return;
        tasksList.replaceChildren();
        let activeCount = 0;
        let doneCount = 0;
        list.forEach((tk) => {
          const st = String(tk.status || "active").toLowerCase();
          if (st === "done" || st === "completed" || st === "pass") doneCount++;
          else activeCount++;
          const row = document.createElement("div");
          row.className = "fw-task-row";
          const dot = document.createElement("span");
          const dotCls = (st === "done" || st === "completed" || st === "pass")
            ? "is-done"
            : (st === "failed" || st === "error" ? "is-failed" : "is-active");
          dot.className = "fw-task-dot " + dotCls;
          dot.setAttribute("aria-hidden", "true");
          if (dotCls === "is-done") dot.textContent = "✓";
          else if (dotCls === "is-failed") dot.textContent = "!";
          const lbl = document.createElement("span");
          lbl.className = "fw-task-label";
          lbl.textContent = tk.label;
          row.append(dot, lbl);
          if (tk.detail) {
            const det = document.createElement("span");
            det.className = "fw-task-detail mono";
            det.textContent = tk.detail;
            row.appendChild(det);
          }
          tasksList.appendChild(row);
        });
        const badgeParts = [];
        if (activeCount > 0) badgeParts.push(activeCount + " active");
        if (doneCount > 0) badgeParts.push(doneCount + " done");
        tasksBadge.textContent = badgeParts.join(" · ") || "0 steps";
        renderedTasks = key;
      }

      renderTasksList(latestWorkSnapshot.tasks);

      if (stream && (!threadId || threadId === window.__fwActiveChatThreadId)) {
        stream.appendChild(wrap);
        stream.scrollTop = stream.scrollHeight;
      }
      const announceStore = () => {
        try {
          window.dispatchEvent(new CustomEvent("fw:orch-working-state", {
            detail: {
              active: true,
              promptId: promptId || "",
              prompt: window.__fwLastPromptText || "",
              wrap,
              startedAt: fwWorkStartedAt,
              modelChip: info.modelChip,
              routeChip: info.routeChip,
              scopeChip: info.scopeChip + " · " + info.extraChip
            }
          }));
        } catch (_) {}
      };
      turn.adoptStore = () => {
        announceStore();
        turn.storeEvents.forEach((detail) => {
          try { window.dispatchEvent(new CustomEvent("fw:orch-trace-event", { detail })); } catch (_) {}
        });
      };
      fwStoreOwner = turn;
      announceStore();

      let tracePollInFlight = false;
      const WORK_ACTIVITY_LIVE_INTERVAL_MS = 10000;
      let lastWorkLivePollMs = 0;
