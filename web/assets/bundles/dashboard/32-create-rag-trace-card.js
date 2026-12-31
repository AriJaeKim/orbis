  function fwCreateRagTraceCard(rawTrace, fallbackContextPreview) {
    const trace = fwNormalizeRagTrace(rawTrace, fallbackContextPreview);
    if (!trace) return null;
    const details = document.createElement("details");
    details.className = "fw-rag-trace-card";
    details.setAttribute("data-rag-engine", trace.engine);
    details.setAttribute("data-rag-status", trace.status);

    const summary = document.createElement("summary");
    summary.className = "fw-rag-trace-summary";
    const pill = document.createElement("span");
    pill.className = "fw-rag-trace-pill";
    const dot = document.createElement("span");
    dot.className = "fw-rag-trace-dot";
    dot.setAttribute("aria-hidden", "true");
    const sumText = document.createElement("span");
    sumText.textContent = fwFormatRagTraceSummary(trace);
    pill.append(dot, sumText);
    summary.appendChild(pill);
    details.appendChild(summary);

    const body = document.createElement("div");
    body.className = "fw-rag-trace-body";

    const metaRow = document.createElement("div");
    metaRow.className = "fw-rag-trace-meta-row";
    const metrics = document.createElement("div");
    metrics.className = "fw-rag-trace-metrics";
    const chips = [
      "engine: " + trace.engine,
      "status: " + trace.status,
      trace.hits === null ? (RAG_TRACE_UI.unknownLabel + " hits") : (Math.trunc(trace.hits) + " " + (Math.trunc(trace.hits) === 1 ? "hit" : "hits")),
      "latency: " + (trace.latencyMs === null ? RAG_TRACE_UI.unknownLabel : (Math.round(trace.latencyMs) + "ms")),
      "injected: " + (trace.injectedBytes === null ? RAG_TRACE_UI.unknownLabel : (Math.trunc(trace.injectedBytes) + " B"))
    ];
    if (trace.modeLabel) chips.push(trace.modeLabel);
    chips.forEach((label) => {
      const chip = document.createElement("span");
      chip.className = "fw-rag-trace-chip";
      chip.textContent = label;
      metrics.appendChild(chip);
    });

    const copyBtn = document.createElement("button");
    copyBtn.type = "button";
    copyBtn.className = "fw-rag-trace-copy";
    copyBtn.textContent = "Copy Trace";
    copyBtn.setAttribute("aria-label", "Copy RAG trace");
    copyBtn.addEventListener("click", (ev) => {
      ev.stopPropagation();
      const text = fwFormatRagTraceClipboard(trace);
      navigator.clipboard?.writeText(text).then(() => {
        copyBtn.textContent = "Copied";
        window.setTimeout(() => { copyBtn.textContent = "Copy Trace"; }, RAG_TRACE_UI.copyFeedbackMs);
      }).catch(() => {});
    });

    metaRow.append(metrics, copyBtn);
    body.appendChild(metaRow);
    if (trace.stages.length) {
      const stages = document.createElement("div");
      stages.className = "fw-rag-trace-metrics";
      stages.textContent = "Stages: " + trace.stages.join(" · ");
      body.appendChild(stages);
    }

    if (trace.items.length > 0) {
      const ul = document.createElement("ul");
      ul.className = "fw-rag-trace-items";
      ul.setAttribute("aria-label", "Retrieved RAG items");
      trace.items.forEach((item) => {
        const li = document.createElement("li");
        li.className = "fw-rag-trace-item";
        li.textContent = fwFormatRagTraceItemLine(item);
        ul.appendChild(li);
      });
      body.appendChild(ul);
    } else if (trace.retrievedContext) {
      const pre = document.createElement("pre");
      pre.className = "fw-rag-trace-context";
      pre.textContent = trace.retrievedContext;
      body.appendChild(pre);
    } else {
      const empty = document.createElement("div");
      empty.className = "fw-rag-trace-empty";
      empty.textContent = "No retrieved context injected (status: " + trace.status + ").";
      body.appendChild(empty);
    }

    details.appendChild(body);
    return details;
  }
  window.fwNormalizeRagTrace = fwNormalizeRagTrace;
  window.fwCreateRagTraceCard = fwCreateRagTraceCard;

  const ORCH_PAGE = {
    route: "#/orchestrator",
    draftKey: "fw.prompter.draft",
    mobile: "(width <= 720px)",
    streamLimit: 160,
    bottomGap: 32,
    demoReplyMs: 450
  };
  let syncOrchInlineDraft;
  let refreshOrchLiveStatus;

  function wireOrchestratorPage() {
    const dialog = $("orchPageOverlay");
    const pageEl = $("orchPage");
    const isOrchVisible = () => Boolean((dialog && dialog.open) || (pageEl && pageEl.classList.contains("is-docked-main") && document.getElementById("tab-overview")?.classList.contains("is-active")));
    const mode = dialog?.dataset.orchestratorPage;
    if (mode !== "live" && mode !== "demo") return;
    const demo = mode === "demo";
    const inline = $("composerTextarea");
    const trigger = $("orchOpen");
    const back = $("orchBack");
    const stream = $("orchStream");
    const chip = $("orchNew");
    const form = $("orchCompose");
    const draft = $("orchDraft");
    const send = $("orchSend");
    const stopInlineBtn = $("orchStopInlineBtn");
    const status = $("orchStatus");
    const clarify = $("orchClarify");
    const delegate = $("orchDelegate");
    const sheet = $("orchDelegateSheet");
    const sheetDone = $("orchDelegateDone");
    const delegateMode = $("orchDelegateMode");
    const delegateStreams = $("orchDelegateStreams");
    const delegateAgents = $("orchDelegateAgents");
    const voiceBtn = $("orchVoiceBtn");
    const customizeBtn = $("orchCustomizeBtn");
    const targetBtn = $("orchTargetBtn");
    const targetIcon = $("orchTargetIcon");
    const targetLabel = $("orchTargetLabel");
    const targetEffort = $("orchTargetEffort");
    const targetSheet = $("orchTargetSheet");
    const targetDone = $("orchTargetDone");
    const targetEnv = $("orchTargetEnv");
    const targetFamily = $("orchTargetFamily");
    const targetModel = $("orchTargetModel");
    const targetEffortSel = $("orchTargetEffortSel");
    const targetAccess = $("orchTargetAccess");
    const starters = $("orchStarters");
    const suggestBtn = $("orchSuggestBtn");
    const SUGGEST_KEY = "fw.suggestPrompts.v1";
    function isSuggestPromptsOn() {
      try { return localStorage.getItem(SUGGEST_KEY) !== "0"; } catch (_) { return true; }
    }
    function applySuggestPromptsState(on) {
      const enabled = Boolean(on);
      try { localStorage.setItem(SUGGEST_KEY, enabled ? "1" : "0"); } catch (_) {}
      if (starters) starters.hidden = true;
      const emptyEl = document.getElementById("fwGeminiEmpty");
      if (emptyEl) {
        emptyEl.classList.toggle("is-suggest-hidden", !enabled);
        emptyEl.querySelectorAll(".fw-gemini-sub, .fw-gemini-chips").forEach((el) => {
          el.hidden = !enabled;
        });
      }
      if (suggestBtn) {
        suggestBtn.setAttribute("aria-pressed", String(enabled));
        suggestBtn.setAttribute("aria-expanded", String(enabled));
        suggestBtn.classList.toggle("is-active", enabled);
        suggestBtn.classList.toggle("is-on", enabled);
        suggestBtn.textContent = "Suggest: " + (enabled ? "ON" : "OFF");
      }
    }
    window.__fwIsSuggestPromptsOn = isSuggestPromptsOn;
    window.__fwApplySuggestPromptsState = applySuggestPromptsState;
    function syncSuggestVisibility() {
      applySuggestPromptsState(isSuggestPromptsOn());
    }
    const mobile = matchMedia(ORCH_PAGE.mobile);
    let hasNew = false;
    let demoRunning = false;
    let demoTimerId = null;
    let awaitingClarification = false;
    let previousLiveStatus;

    // --- Claude permission mode (composer) ---
    (function fwClaudePermissionModeInit() {
      const STORAGE_KEY = "fw_orch_claude_permission_mode_v1";
      const MODES = Object.freeze({
        default: "Uses this thread's permission and any managed limit. With neither set, every tool runs without asking.",
        acceptEdits: "Auto-approves file edits. Other risky commands are still denied.",
        dontAsk: "Never prompts. Only pre-approved tools run; everything else is denied.",
        bypassPermissions: "Runs every tool without asking. Use only in a workspace you trust."
      });
      const isMode = (v) => typeof v === "string" && Object.prototype.hasOwnProperty.call(MODES, v);
      const UNSUPPORTED_HINT = "Daemon doesn't support Claude permission modes yet";
      // Set for the page session once an older daemon rejected `permission_mode`; never persisted.
      let unsupported = false;
      // "default" sets no extra limit and is never sent, so older daemons keep working.
      const stored = () => {
        try { const v = localStorage.getItem(STORAGE_KEY); return isMode(v) ? v : ""; } catch (_) { return ""; }
      };
      const api = {
        modes: MODES,
        get() { return stored() || "default"; },
        set(mode) {
          if (!isMode(mode)) return false;
          try { localStorage.setItem(STORAGE_KEY, mode); } catch (_) { return false; }
          api.sync();
          return true;
        },
        // Claude-only: ad-hoc, backlog and explicit non-Claude sends never carry a permission mode.
        promptFields({ provider, adHoc, backlog } = {}) {
          if (adHoc || backlog) return {};
          const p = String(provider || "").trim().toLowerCase();
          if (p && p !== "claude" && p !== "auto") return {};
          const m = stored();
          return m && m !== "default" && !unsupported ? { permission_mode: m } : {};
        },
        isUnsupported() { return unsupported; },
        markUnsupported() { unsupported = true; api.sync(); },
        // POST `body`; if an older daemon answers 400 invalid_request to a body carrying
        // `permission_mode`, retry once without it and show an inline hint.
        async postWithFallback(post, body, onFallback) {
          const resp = await post(body);
          if (resp.status !== 400) return resp;
          let parsed = null;
          try { parsed = JSON.parse(body); } catch (_) { return resp; }
          if (!parsed || typeof parsed !== "object" || !("permission_mode" in parsed)) return resp;
          let code = "";
          try {
            const data = await resp.clone().json();
            const err = data && data.error;
            code = err && typeof err === "object" ? err.code : err;
          } catch (_) { return resp; }
          if (code !== "invalid_request") return resp;
          delete parsed.permission_mode;
          api.markUnsupported();
          if (typeof onFallback === "function") onFallback(UNSUPPORTED_HINT);
          return post(JSON.stringify(parsed));
        },
        sync() {
          const mode = api.get();
          document.querySelectorAll("select[data-claude-perm]").forEach((sel) => {
            sel.value = mode;
            const hint = sel.parentElement && sel.parentElement.querySelector("[data-claude-perm-hint]");
            if (hint) hint.textContent = unsupported ? UNSUPPORTED_HINT : MODES[mode];
          });
        },
        bind() {
          document.querySelectorAll("select[data-claude-perm]").forEach((sel) => {
            sel.addEventListener("change", () => { api.set(sel.value); });
          });
          api.sync();
        }
      };
      window.fwClaudePermissionMode = api;
      if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", api.bind);
      else api.bind();
    })();
    // --- end Claude permission mode ---

    // --- Resolved route label (Thinking & Telemetry) ---
    const FW_PROVIDER_LABELS = Object.freeze({ claude: "Claude", codex: "Codex", gemini: "Gemini", antigravity: "Antigravity" });
    function fwProviderFromModelId(model) {
      const m = String(model || "").trim().toLowerCase();
      if (m.startsWith("claude")) return "claude";
      if (m.startsWith("gpt") || m.startsWith("codex")) return "codex";
      if (m.startsWith("gemini")) return "gemini";
      return "";
    }
    // Actual executed provider/model, e.g. "Auto → Claude · claude-sonnet-5-5". "" when neither is known.
    function fwResolvedRouteLabel(provider, model, wasAuto, effort) {
      const m = String(model || "").trim();
      const p = String(provider || "").trim() || fwProviderFromModelId(m);
      if (!p && !m) return "";
      const body = [FW_PROVIDER_LABELS[p.toLowerCase()] || p, m, effort].filter(Boolean).join(" · ");
      return wasAuto ? "Auto → " + body : body;
    }
    // Pull the executed model out of a trace event (`Session · <model>` status or explicit fields).
    function fwRouteFromTraceEvent(ev) {
      if (ev?.execution?.provider || ev?.execution?.model || ev?.execution?.effort) return ev.execution;
      if (!ev || typeof ev !== "object") return null;
      const title = String(ev.title || "");
      let model = String(ev.model || "").trim();
      const provider = String(ev.provider || "").trim();
      if (!model && String(ev.kind || "").toLowerCase() === "status" && /^Session · /.test(title)) {
        model = title.slice("Session · ".length).trim() || String(ev.detail || "").trim();
      }
      return model || provider ? { provider, model } : null;
    }
    // Replace the pre-route guess in saved telemetry lines with the executed route.
    function fwApplyRouteToTelemetryLines(lines, label) {
      if (!label) return lines;
      return lines.map((line) => /^(Provider \/ Model|Model):/.test(line) ? "Provider / Model: " + label : line);
    }
    let fwResolvedRoute = null;
    // --- end Resolved route label ---

    function getLiveRoutingTelemetry(turn = window.__fwWorkingTurn) {
      const targetLbl = (document.getElementById("orchTargetLabel")?.textContent || "Auto").trim();
      const targetEff = (document.getElementById("orchTargetEffort")?.textContent || "").trim();
      const envSel = document.getElementById("orchTargetEnv");
      const envLbl = envSel && envSel.selectedOptions && envSel.selectedOptions[0]
        ? envSel.selectedOptions[0].textContent.trim()
        : "";
      const delLbl = (document.getElementById("orchDelegate")?.textContent || "Auto-Delegate: Smart").trim();
      const projMode = localStorage.getItem("fw_project_mode_v1") || "auto";
      const adhocMode = window.__fwPromptRouting?.adhocMode || localStorage.getItem("fw_orch_adhoc_mode_v1") || "auto";
      const clarifyOn = document.getElementById("orchClarify")?.getAttribute("aria-checked") === "true";

      const direct = document.getElementById("orchDecision")?.value;
      const autoTarget = !targetLbl || /^auto(?:\s|$)/i.test(targetLbl);
      const target = turn?.sentTarget || window.FW_PROJECTS_API?.forThread?.(turn?.threadId || window.__fwActiveChatThreadId)?.target;
      const isAuto = target?.provider ? /^auto$/i.test(target.provider) : !direct && autoTarget;
      const pinned = !isAuto && target?.provider ? fwResolvedRouteLabel(target.provider, target.model, false, target.effort) : "";
      const resolvedLabel = fwResolvedRoute ? fwResolvedRouteLabel(fwResolvedRoute.provider, fwResolvedRoute.model, isAuto, fwResolvedRoute.effort) : "";
      const routedModel = resolvedLabel || pinned || (isAuto ? "Auto · awaiting decision" : autoTarget ? direct : targetLbl);
      const modelChip = !resolvedLabel && !pinned && targetEff && !/^auto$/i.test(targetEff)
        ? (routedModel + " · " + targetEff)
        : routedModel;

      let routeChip = delLbl.replace(/^Auto-Delegate:\s*/i, "Route: ");
      if (!/^Route:/i.test(routeChip)) routeChip = "Route: " + (routeChip || "Smart");

      const scopeChip = projMode === "create"
        ? "Project: Create"
        : (projMode === "existing"
            ? "Project: Existing"
            : (adhocMode === "adhoc" ? "Scope: Ad-Hoc" : (adhocMode === "off" ? "Scope: Direct" : "Scope: Auto RAG")));

      const extraChip = clarifyOn ? "Clarify ON" : (envLbl && !/local|default|this/i.test(envLbl) ? envLbl : (isAuto ? "Pace-aware" : "Pinned"));
      return { modelChip, routeChip, scopeChip, extraChip, isAuto };
    }

    // Every chat thread owns at most one live turn: bubble, trace stream, timer and abort controller.
    const fwWorkingTurns = window.__fwWorkingTurns = new Map();
    const FW_MAIN_TURN_KEY = "__main__";
    const MAX_TURN_STORE_EVENTS = 500;
    const fwTurnKey = (threadId) => String(threadId || "") || FW_MAIN_TURN_KEY;
    const fwViewedTurnKey = () => fwTurnKey(window.__fwActiveChatThreadId);
    // The viewed thread's turn, or null when that thread is idle. Other threads' turns keep running in the Map.
    Object.defineProperty(window, "__fwWorkingTurn", {
      configurable: true,
      get: () => fwWorkingTurns.get(fwViewedTurnKey()) || null
    });
    const liveRunning = () => fwWorkingTurns.has(fwViewedTurnKey());
    // The shared trace store follows one turn at a time; this is the turn it currently shows.
    let fwStoreOwner = null;
    function fwSetStoreOwner(turn) {
      fwStoreOwner = turn;
      window.__fwLastPromptText = turn?.promptText || "";
    }

    function fwBeginTurn(threadId, promptId, abortController = null) {
      const key = fwTurnKey(threadId);
      let turn = fwWorkingTurns.get(key);
      if (!turn) {
        turn = { key, threadId: String(threadId || ""), promptId, wrap: null, startedAt: 0, traceSource: null, timerId: 0,
          abortController, accepted: false, recoverReply: null, storeEvents: [] };
        fwWorkingTurns.set(key, turn);
      }
      return turn;
    }

    function fwReleaseTurn(turn) {
      if (turn.traceSource) {
        try { turn.traceSource.close(); } catch (_) {}
        turn.traceSource = null;
      }
      if (turn.timerId) { fwStopInterval(turn.timerId); turn.timerId = 0; }
      if (turn.wrap) turn.wrap.remove();
    }

    // Re-seeds the shared trace store with a turn the user switched to, replaying what it already received.
    function fwAdoptStore(turn, mountedBubble) {
      if (!turn?.adoptStore || fwStoreOwner === turn) return;
      fwSetStoreOwner(turn);
      fwResolvedRoute = turn.route || null;
      // Restoring the still-mounted turn must not replay its existing trace a second time.
      if (turn.wrap !== mountedBubble) turn.adoptStore();
    }
    window.__fwAdoptWorkingTurn = fwAdoptStore;

    function fmtWorkElapsed(ms) {
      const secs = Math.max(0, Math.floor((ms || 0) / 1000));
      return Math.floor(secs / 60) + ":" + String(secs % 60).padStart(2, "0");
    }

    function fmtTraceDuration(ms) {
      const secs = Math.max(0, Math.floor((ms || 0) / 1000));
      return Math.floor(secs / 60) + "m " + (secs % 60) + "s";
    }

    function getTraceIconMeta(ev) {
      const kind = String((ev && ev.kind) || "status").toLowerCase();
      const status = String((ev && ev.status) || "ok").toLowerCase();
      const title = String((ev && ev.title) || "");
      const isError = status === "error" || kind === "error";
      const isRead = (kind === "tool_call" || kind === "tool_result")
        && /^\s*(read|view|open|cat|get_file|read_file|inspect)\b/i.test(title);
      if (kind === "thinking") {
        return {
          cls: "is-thinking" + (isError ? " is-error" : ""),
          svg: '<svg width="13" height="13" viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M6.2 2.5a2.3 2.3 0 0 0-2.1 2.3c0 ' +
            '.3.06.57.16.82A2.2 2.2 0 0 0 3 7.6c0 .7.34 1.32.86 1.72a2.2 2.2 0 0 0 1.44 3.48c.5.1 1.02.04 1.48-.18.42.3.95.48 1.22.48s.8-.18 ' +
              '1.22-.48c.46.22.98.28 1.48.18a2.2 2.2 0 0 0 1.44-3.48c.52-.4.86-1.02.86-1.72 0-.86-.5-1.6-1.26-1.98.1-.25.16-.52.16-.82a2.3 2.3 0 0 ' +
                '0-2.1-2.3c-.64 0-1.22.27-1.64.7-.15.16-.27.16-.32.16s-.17 0-.32-.16a2.3 2.3 0 0 0-1.64-.7Z" stroke="currentColor" ' +
                  'stroke-width="1.35" stroke-linejoin="round"/><path d="M8 3.6v9.2" stroke="currentColor" stroke-width="1.15" stroke-linecap="round" opacity=".65"/></svg>'
        };
      }
      if (isRead) {
        return {
          cls: "is-read" + (isError ? " is-error" : ""),
          svg: '<svg width="13" height="13" viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M1.6 8s2.3-4.2 6.4-4.2S14.4 8 14.4 8s-2.3 ' +
            '4.2-6.4 4.2S1.6 8 1.6 8Z" stroke="currentColor" stroke-width="1.35" stroke-linejoin="round"/><circle cx="8" cy="8" r="1.9" stroke="currentColor" stroke-width="1.35"/></svg>'
        };
      }
      if (kind === "tool_call" || kind === "tool_result" || kind === "error") {
        return {
          cls: "is-tool" + (isError ? " is-error" : ""),
          svg: '<svg width="13" height="13" viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M3 4.5 6.8 8 3 11.5M8 11.5h5" ' +
            'stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg>'
        };
      }
      if (kind === "done") {
        return {
          cls: "is-done" + (isError ? " is-error" : ""),
          svg: '<svg width="13" height="13" viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M3.5 8.3 6.5 11.3 12.5 5" ' +
            'stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></svg>'
        };
      }
      if (kind === "delta") {
        return {
          cls: "is-delta" + (isError ? " is-error" : ""),
          svg: '<svg width="13" height="13" viewBox="0 0 16 16" fill="none" aria-hidden="true"><path d="M8 2.2 9.4 6.1 13.3 7.5 9.4 8.9 8 12.8 6.6 ' +
            '8.9 2.7 7.5 6.6 6.1 8 2.2Z" stroke="currentColor" stroke-width="1.3" stroke-linejoin="round"/></svg>'
        };
      }
      return {
        cls: "is-status" + (isError ? " is-error" : ""),
        svg: '<svg width="13" height="13" viewBox="0 0 16 16" fill="none" aria-hidden="true"><circle cx="8" cy="8" r="3" stroke="currentColor" stroke-width="1.4"/></svg>'
      };
    }

