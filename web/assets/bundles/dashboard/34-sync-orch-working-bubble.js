    // Every thread may run its own turn. A turn's DOM and subscriptions outlive thread renders.
    function syncOrchWorkingBubble(active, promptId, threadId = window.__fwOrchRunningThreadId || "") {
      const key = fwTurnKey(threadId);
      let turn = fwWorkingTurns.get(key);
      // A provisional thread ID may change before the prompt finishes.
      if (!active && promptId && turn?.promptId !== promptId) {
        turn = [...fwWorkingTurns.values()].find(candidate => candidate.promptId === promptId) || turn;
      }
      // A late end for an earlier prompt must not stop the newer turn on the same thread.
      if (turn && promptId && turn.promptId && turn.promptId !== promptId) return;
      const finished = !active && turn;
      if (finished) {
        fwReleaseTurn(turn);
        fwWorkingTurns.delete(turn.key);
      } else if (active && !turn) {
        turn = fwBeginTurn(threadId, promptId);
      }
      window.__fwOrchPromptActive = fwWorkingTurns.size > 0;
      if (typeof window.__fwRefreshOrchPipeline === "function") {
        try { window.__fwRefreshOrchPipeline(); } catch (_) {}
      }
      if (typeof window.__fwRefreshChatThreadsList === "function") {
        try { window.__fwRefreshChatThreadsList(); } catch (_) {}
      }
      if (typeof window.__fwRefreshSidebarWorkers === "function") {
        try { window.__fwRefreshSidebarWorkers(); } catch (_) {}
      }
      if (typeof window.__fwPollPendingSecrets === "function") {
        try { window.__fwPollPendingSecrets(); } catch (_) {}
      }
      if (!active) {
        // Another thread's turn ending must not close the trace the shared store still follows.
        const ownedStore = !finished || fwStoreOwner === turn;
        if (finished && fwStoreOwner === turn) fwSetStoreOwner(null);
        if (ownedStore || fwWorkingTurns.size === 0) {
          try {
            window.dispatchEvent(new CustomEvent("fw:orch-working-state", {
              detail: { active: false, promptId: promptId || "" }
            }));
          } catch (_) {}
          if (typeof window.fwOrbitEmitRealTrace === "function") {
            try {
              window.fwOrbitEmitRealTrace({ kind: "prompt_end", active: false, promptId: promptId || "", title: "Prompt finished" });
            } catch (_) {}
          }
        }
        if (!fwStoreOwner && fwWorkingTurns.size) {
          fwAdoptStore(fwWorkingTurns.get(fwViewedTurnKey()) || [...fwWorkingTurns.values()].at(-1));
        }
        return;
      }
      if (turn.wrap) return;
      fwSetStoreOwner(turn);
      if (key === fwViewedTurnKey()) {
        fwResolvedRoute = null;
        if (typeof showRouteDecision === "function") showRouteDecision("");
      }
      const info = getLiveRoutingTelemetry(turn);
      if (typeof window.fwOrbitEmitRealTrace === "function") {
        try {
          window.fwOrbitEmitRealTrace({
            kind: "prompt_start",
            active: true,
            promptId: promptId || "",
            provider: info.modelChip || "",
            title: "Prompt started",
            detail: info.routeChip || ""
          });
        } catch (_) {}
      }
      const fwWorkStartedAt = turn.startedAt = Date.now();
      let latestWorkSnapshot = null;
      const traceEvents = [];
      const completionKeys = new Set();
      const traceRowById = new Map();
      latestWorkSnapshot = {
        promptId: promptId || "",
        startedAt: fwWorkStartedAt,
        elapsedText: "0m 0s",
        modelChip: info.modelChip,
        routedFromAuto: !!info.isAuto,
        routeChip: info.routeChip,
        scopeChip: info.scopeChip + " · " + info.extraChip,
        phase: "Routing",
        traceEvents,
        thinkingLines: [
          "Model: " + info.modelChip,
          info.routeChip + " · " + info.scopeChip + " · " + info.extraChip
        ],
        tasks: [
          { label: "Prompt intake & routing", detail: info.routeChip.replace(/^Route:\s*/i, ""), status: "done" },
          { label: "Running " + info.modelChip, detail: "Live", status: "active" }
        ]
      };

      const wrap = document.createElement("div");
      wrap.id = "fwOrchWorkingBubble";
      turn.wrap = wrap;
      // The finished reply reads this turn's activity summary, whichever thread is on screen.
      Object.defineProperty(turn, "snapshot", { configurable: true, get: () => latestWorkSnapshot });
      const current = () => fwWorkingTurns.get(key) === turn;
      // Trace events reach the shared store only while it follows this turn; the turn keeps them for a later replay.
      const emitStoreEvent = (event) => {
        turn.storeEvents.push(event.detail);
        if (turn.storeEvents.length > MAX_TURN_STORE_EVENTS) turn.storeEvents.shift();
        if (fwStoreOwner === turn) window.dispatchEvent(event);
      };
      wrap.className = "fw-working-bubble fw-gem-activity-card";
      wrap.setAttribute("role", "status");
      wrap.setAttribute("aria-live", "polite");

      const top = document.createElement("div");
      top.className = "fw-work-top";
      const gemDot = document.createElement("span");
      gemDot.className = "fw-gem-dot is-working";
      gemDot.setAttribute("aria-hidden", "true");

      const titleText = document.createElement("span");
      titleText.className = "fw-work-text";
      const titlePrefix = document.createTextNode("Working for ");
      const timerEl = document.createElement("span");
      timerEl.className = "fw-work-timer mono";
      timerEl.textContent = "0m 0s";
      titleText.append(titlePrefix, timerEl);

      const cModel = document.createElement("span");
      cModel.className = "fw-work-chip is-accent";
      cModel.setAttribute("data-fw-work-model", "1");
      cModel.textContent = "Awaiting route";

      const liveCopyBtn = createEngCopyButton("Copy Trace", "Copy live execution trace and tool calls", () => {
        const s = latestWorkSnapshot || {};
        const parts = [];
        if (Array.isArray(s.traceEvents) && s.traceEvents.length) {
          parts.push("## Live Trace\n" + s.traceEvents.map((ev) => {
            const k = String(ev.kind || "step").toLowerCase();
            const st = String(ev.status || "ok").toLowerCase();
            const t = String(ev.title || ev.kind || "Step").trim();
            const d = ev.detail == null ? "" : String(ev.detail).trim();
            return d ? ("[" + k + " | " + st + "] " + t + "\n" + d) : ("[" + k + " | " + st + "] " + t);
          }).join("\n\n"));
        }
        if (Array.isArray(s.thinkingLines) && s.thinkingLines.length) {
          parts.push("## Thinking\n" + s.thinkingLines.join("\n"));
        }
        if (Array.isArray(s.tasks) && s.tasks.length) {
          parts.push("## Tasks & Tools\n" + s.tasks.map((tk) => (
            "[" + (tk.status || "running") + "] " + tk.label + (tk.detail ? (" — " + tk.detail) : "")
          )).join("\n"));
        }
        return parts.join("\n\n");
      });
      top.append(gemDot, titleText, cModel, liveCopyBtn);

      const meta = document.createElement("div");
      meta.className = "fw-work-meta";
      const cRoute = document.createElement("span");
      cRoute.className = "fw-work-chip";
      cRoute.setAttribute("data-fw-work-route", "1");
      cRoute.textContent = info.routeChip;

      const cScope = document.createElement("span");
      cScope.className = "fw-work-chip";
      cScope.setAttribute("data-fw-work-scope", "1");
      cScope.textContent = info.scopeChip + " · " + info.extraChip;

      const cLiveStatus = document.createElement("span");
      cLiveStatus.className = "fw-work-chip";
      cLiveStatus.setAttribute("data-fw-work-status", "1");
      cLiveStatus.textContent = promptId ? "Trace: Connecting…" : "Status: Connecting…";

      meta.append(cRoute, cScope, cLiveStatus);

      const traceFeed = document.createElement("div");
      traceFeed.className = "fw-trace-feed";
      traceFeed.setAttribute("data-fw-trace-feed", "1");
      traceFeed.hidden = true;

      // Collapsible Thinking section (open while active)
      const thinkDetails = document.createElement("details");
      thinkDetails.className = "fw-work-section";
      thinkDetails.setAttribute("data-fw-work-thinking", "1");
      thinkDetails.open = true;
      const thinkSum = document.createElement("summary");
      thinkSum.className = "fw-work-section-sum";
      const thinkTitle = document.createElement("span");
      thinkTitle.textContent = "Thinking";
      const phaseBadge = document.createElement("span");
      phaseBadge.className = "fw-work-chip mono";
      phaseBadge.setAttribute("data-fw-work-phase", "1");
      phaseBadge.textContent = "Routing";
      thinkSum.append(thinkTitle, phaseBadge);
      const thinkBody = document.createElement("div");
      thinkBody.className = "fw-work-thinking-body";
      thinkBody.textContent = latestWorkSnapshot.thinkingLines.join("\n");
      thinkDetails.append(thinkSum, thinkBody);

      // Collapsible Tasks & Tools checklist (open while active)
      const tasksDetails = document.createElement("details");
      tasksDetails.className = "fw-work-section";
      tasksDetails.setAttribute("data-fw-work-tasks", "1");
      tasksDetails.open = true;
      const tasksSum = document.createElement("summary");
      tasksSum.className = "fw-work-section-sum";
      const tasksTitle = document.createElement("span");
      tasksTitle.textContent = "Tasks & Tools";
      const tasksBadge = document.createElement("span");
      tasksBadge.className = "fw-work-chip mono";
      tasksBadge.setAttribute("data-fw-work-tasks-count", "1");
      tasksBadge.textContent = "1 active";
      tasksSum.append(tasksTitle, tasksBadge);
      const tasksList = document.createElement("div");
      tasksList.className = "fw-work-tasks-list";
      tasksDetails.append(tasksSum, tasksList);

      wrap.append(top, meta, traceFeed, thinkDetails, tasksDetails);

      let traceScrollPending = false;
      let executionPhase = "";
      function setExecutionPhase(phase) {
        if (phase === executionPhase) return;
        executionPhase = phase;
        phaseBadge.textContent = phase;
        latestWorkSnapshot.phase = phase;
        const task = latestWorkSnapshot.tasks.find(t => t.label.startsWith("Model execution ("));
        if (task) {
          task.detail = phase;
          renderTasksList(latestWorkSnapshot.tasks);
        }
      }
      let tracePinnedTop = null;
      function followTrace() {
        traceScrollPending = false;
        if (!current() || !wrap.isConnected || !stream || tracePinnedTop === null) return;
        // Upward scrolling during the frame cancels the pending follow.
        if (stream.scrollTop >= tracePinnedTop) stream.scrollTop = stream.scrollHeight;
      }

      // Stream deltas can arrive faster than the display: one row rewrite per frame.
      const inFrame = (key, job) => window.fwChatViewport ? window.fwChatViewport.frame(key, job) : job();
      const paintTraceRow = row => { if (row._el) inFrame(row._el, () => updateTraceRowElement(row._el, row)); };
      function ingestTraceEvent(raw) {
        if (!raw || typeof raw !== "object") return;
        // Measure once before any row in the burst can change the bottom gap.
        if (!traceScrollPending && wrap.isConnected && stream) {
          const top = stream.scrollTop;
          tracePinnedTop = stream.scrollHeight - stream.clientHeight - top <= ORCH_PAGE.bottomGap + 48 ? top : null;
        }
        window.chatContext?.update(promptId, raw);
        const kind = String(raw.kind || raw.type || "status").toLowerCase();
        let status = String(raw.status || (kind === "error" ? "error" : (kind === "done" || kind === "tool_result" ? "ok" : "running"))).toLowerCase();
        let title = String(raw.title || raw.stage || raw.name || (kind === "delta" ? "Streaming output" : kind)).trim();
        let detail = String(raw.detail ?? raw.text ?? raw.delta ?? "");
        if (kind === "thinking" && detail.trim() === "Planning next step") return;
        if (kind === "tool_result") {
          if (status === "failed" || raw.ok === false) status = "error";
          const output = raw.stdout || raw.aggregated_output || raw.stderr;
          if (output && !detail.includes(output)) detail = [detail, output].filter(Boolean).join("\n");
        }
        const evId = String(raw.call_id ?? raw.tool_call_id ?? raw.id ?? raw.event_id ?? "");
        const toolFrame = window.PromptTraceStore?.traceToolFrame(turn, traceEvents, raw, kind, evId, kind === "tool_result") || {};
        if (kind === "tool_call" && status === "active") status = "running";
        if (title === "Steer accepted" && kind === "status" && status === "ok") {
          (turn.acceptedSteers ??= new Set()).add(detail);
          turn.steerLabels?.get(detail)?.("Steered");
          detail = "";
        }
        if (kind === "tool_result") detail = window.fwThreadMedia?.shellText?.(title, detail) ?? detail;
        if (kind === "rag") {
          const outcome = String(raw.rag_status || detail.match(/\bstatus=(\w+)/i)?.[1] || status).toLowerCase();
          status = ["ok", "running", "timeout"].includes(outcome) ? outcome : "warn";
        }
        if (kind === "done") {
          // The SSE close marker is transport metadata, not another execution step.
          if (!detail && (raw.done === true || traceEvents.some(e => e.kind === "done"))) {
            window.fwChatViewport?.flush();
            return;
          }
          // Compare before removing response text already shown in a delta.
          const key = JSON.stringify([status, title, detail]);
          if (completionKeys.has(key)) {
            window.fwChatViewport?.flush();
            return;
          }
          completionKeys.add(key);
          const responses = traceEvents.filter(e => e.kind === "delta" && e.title === "Response").map(e => e.detail);
          if (responses.at(-1) === detail || responses.join("") === detail || responses.join("\n") === detail) detail = "";
        }
        if (kind === "tool_call" || kind === "tool_result") {
          const exit = title.match(/ \(exit (-?\d+)\)$/);
          const preview = title.replace(/^>_\s*/, "").replace(/ \(exit -?\d+\)$/, "").replace(/(?:\.\.\.|\u2026)$/, "");
          const command = raw.command || preview;
          // Only calls can safely expand a truncated preview. Results may start with a command plus a diagnostic.
          const echo = command && (detail === command ||
            (kind === "tool_call" && preview && /(?:\.\.\.|\u2026)$/.test(title) && detail.startsWith(preview)));
          const noOutput = (!detail || detail === command) && !raw.stderr && !raw.stdout && !raw.aggregated_output;
          const directRg = /^(?:(?:.*[\\/])?(?:pwsh|powershell)(?:\.exe)?["']?\s+-Command\s+["']?)?rg(?:\.exe)?\s/i;
          if (kind === "tool_result" && Number(raw.exit_code ?? exit?.[1]) === 1 && noOutput &&
              directRg.test(command) && !/[;|&\r\n]/.test(command)) {
            title = "rg";
            detail = "No matches";
            status = "info";
          } else if (echo) {
            title = (kind === "tool_call" ? "Command" : "Command result") + (exit?.[0] || "");
          }
        }
        const executedRoute = typeof fwRouteFromTraceEvent === "function" ? fwRouteFromTraceEvent({ ...raw, kind, title, detail }) : null;
        if (executedRoute) {
          const { provider, model, effort } = executedRoute;
          const previous = provider && provider !== turn.route?.provider ? null : turn.route;
          turn.route = {
            provider: provider || previous?.provider,
            model: model || previous?.model,
            effort: effort || previous?.effort
          };
          if (turn.key === fwViewedTurnKey()) fwResolvedRoute = turn.route;
          const routedLabel = fwResolvedRouteLabel(turn.route.provider, turn.route.model, !!latestWorkSnapshot?.routedFromAuto, turn.route.effort);
          if (routedLabel) {
            cModel.textContent = routedLabel;
            if (latestWorkSnapshot) {
              latestWorkSnapshot.modelChip = routedLabel;
              latestWorkSnapshot.thinkingLines = fwApplyRouteToTelemetryLines(latestWorkSnapshot.thinkingLines || [], routedLabel);
            }
          }
        }

        const terminal = kind === "done" || kind === "error";
        if (terminal || toolFrame.reset || ["thinking", "status", "tool_call", "tool_result"].includes(kind) ||
            (kind === "delta" && traceEvents.at(-1)?.kind !== "delta")) {
          for (const prev of traceEvents) {
            if (prev.status !== "running") continue;
            if (toolFrame.ambiguous?.has(prev)) prev.ambiguous = true;
            if (prev.kind === "tool_call" && (toolFrame.reset || (terminal && prev.ambiguous))) prev.status = "unknown";
            else if (terminal || ["thinking", "status"].includes(prev.kind)) prev.status = terminal && status === "error" ? "error" : "ok";
            else continue;
            paintTraceRow(prev);
          }
        }

        const rowKey = !toolFrame.toolKey && evId && (kind === "delta" || kind === "done" ? kind + ":" + evId : evId);
        let target = toolFrame.match || (rowKey ? traceRowById.get(rowKey) : null);
        if (!target && kind === "delta" && traceEvents.length) {
          const last = traceEvents[traceEvents.length - 1];
          if (last && last.kind === "delta" && last.status === "running" && !last.id && !evId) {
            target = last;
          }
        }

        if (kind === "tool_result" && target?.kind === "tool_call") {
          const command = target.command ?? target.detail;
          target.command = command;
          target.status = status;
          target.detail = [command, detail !== command && detail].filter(Boolean).join("\n");
          target.preview = detail !== command ? detail.replace(/\s+/g, " ").slice(0, 120) : "";
          paintTraceRow(target);
        } else if (target) {
          if (title && kind !== "delta") target.title = title;
          if (detail) {
            target.detail = kind === "delta" ? (target.detail || "") + detail : detail;
          }
          target.status = status;
          paintTraceRow(target);
        } else {
          const entry = { id: evId, kind, title, detail, status };
          if (toolFrame.toolKey) Object.assign(entry, { toolKey: toolFrame.toolKey, toolLabel: toolFrame.toolLabel });
          const rowEl = buildTraceRowElement(entry);
          Object.defineProperty(entry, "_el", { value: rowEl, enumerable: false, writable: true });
          traceEvents.push(entry);
          if (rowKey) traceRowById.set(rowKey, entry);
          traceFeed.appendChild(rowEl);
        }

        if (kind === "tool_call" || kind === "tool_result") {
          setExecutionPhase(traceEvents.some(row => row.kind === "tool_call" && row.status === "running")
            ? "Running tool" : "Executing");
        } else if (kind === "thinking") setExecutionPhase("Thinking");
        else if (kind === "delta") setExecutionPhase("Responding");
        else if (kind === "status" && /^(Running .+ CLI|Session \u00b7)/i.test(title)) setExecutionPhase("Executing");
        traceFeed.hidden = traceEvents.length === 0;
        inFrame(wrap, () => fwRecentWork(wrap, { traceEvents }));
        if (terminal) window.fwChatViewport?.flush();
        if (traceEvents.length > 0 && !thinkDetails.dataset.userToggled) {
          thinkDetails.open = false;
        }
        if (traceEvents.length > 0 && !tasksDetails.dataset.userToggled) {
          tasksDetails.open = false;
        }
        if (!traceScrollPending && wrap.isConnected && stream) {
          traceScrollPending = true;
          if (window.requestAnimationFrame) window.requestAnimationFrame(followTrace);
          else followTrace();
        }
        if (typeof window.fwOrbitEmitRealTrace === "function") {
          try {
            window.fwOrbitEmitRealTrace({
              kind,
              status,
              title,
              detail: kind === "delta" ? "" : detail.slice(0, 120),
              mirrored: true,
              id: evId ? String(evId) : "",
              promptId: promptId || "",
              provider: raw.provider || raw.model || "",
              tool: raw.tool || raw.name || ""
            });
          } catch (_) {}
        }
        try {
          emitStoreEvent(new CustomEvent("fw:orch-trace-event", {
            detail: {
              promptId: promptId || "",
              kind,
              status,
              title,
              detail,
              id: evId,
              toolKey: toolFrame.toolKey,
              provider: raw.provider || "",
              model: raw.model || "",
              tool: raw.tool || raw.name || "",
              elapsed_ms: typeof raw.elapsed_ms === "number" ? raw.elapsed_ms : Math.max(0, Date.now() - fwWorkStartedAt),
              raw
            }
          }));
        } catch (_) {}
      }

      thinkDetails.addEventListener("toggle", () => { thinkDetails.dataset.userToggled = "1"; });
      tasksDetails.addEventListener("toggle", () => { tasksDetails.dataset.userToggled = "1"; });

      const TRACE_TIMEOUT_MS = 4000;
      const tracePath = "/v1/prompt/trace?id=" + encodeURIComponent(promptId);
      let traceCursor = 0;
      let traceDone = false;
      function acceptTrace(item, seq) {
        if (!current() || (seq && seq <= traceCursor)) return;
        if (seq) traceCursor = seq;
        turn.accepted = true;
        if (String(item.kind || item.type).toLowerCase() === "error") {
          gemDot.className = "fw-gem-dot is-warn";
          titleText.textContent = "Failed";
        }
        ingestTraceEvent(item);
      }
      async function pollPromptTrace(recovering = false) {
        const streaming = turn.traceSource && turn.traceSource.readyState === window.EventSource.OPEN;
        if (!promptId || (!recovering && (traceDone || streaming))) return;
        const res = await fetch(tracePath + "&after=" + traceCursor, { cache: "no-store", signal: AbortSignal.timeout(TRACE_TIMEOUT_MS) });
        if (!res.ok) return;
        const snap = await res.json();
        if (!current() || snap.prompt_id !== promptId) return;
        if (snap.found === false) return snap;
        if (!snap.found || !Array.isArray(snap.events)) return;
        const base = snap.next_index - snap.events.length;
        if (!Number.isSafeInteger(base) || base < 0) return;
        snap.events.forEach((item, i) => acceptTrace(item, base + i + 1));
        traceDone ||= snap.done === true;
        return snap;
      }

      const threadPath = "/v1/threads/" + encodeURIComponent(threadId);
