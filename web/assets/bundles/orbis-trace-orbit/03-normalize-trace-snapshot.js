  function normalizeTraceSnapshot(snapshot, extraAdhocThreads, extraSubagents) {
    const model = createEmptyTraceModel();
    const snap = snapshot && typeof snapshot === "object" ? snapshot : null;

    const rawEvents = snap && Array.isArray(snap.events)
      ? snap.events.slice(-LIMITS_CONFIG.MAX_CONSOLE_EVENTS)
      : [];

    const rawSubagents = [];
    if (snap && Array.isArray(snap.subagents)) rawSubagents.push.apply(rawSubagents, snap.subagents);
    if (snap && Array.isArray(snap.workers)) rawSubagents.push.apply(rawSubagents, snap.workers);
    if (snap && Array.isArray(snap.delegates)) rawSubagents.push.apply(rawSubagents, snap.delegates);
    if (Array.isArray(extraSubagents) && rawSubagents.length === ZERO) {
      rawSubagents.push.apply(rawSubagents, extraSubagents);
    }

    const rawAdhoc = [];
    if (snap && Array.isArray(snap.adhoc)) rawAdhoc.push.apply(rawAdhoc, snap.adhoc);
    if (snap && Array.isArray(snap.adhocThreads)) rawAdhoc.push.apply(rawAdhoc, snap.adhocThreads);
    if (snap && Array.isArray(snap.threads)) rawAdhoc.push.apply(rawAdhoc, snap.threads);
    if (Array.isArray(extraAdhocThreads) && rawAdhoc.length === ZERO) {
      rawAdhoc.push.apply(rawAdhoc, extraAdhocThreads);
    }

    const isPendingConnection = Boolean(
      snap && (
        snap.pending_connection === true ||
        normalizeStatus(snap.status, NODE_STATUS.PENDING) === NODE_STATUS.PENDING_CONNECTION
      )
    );

    const hasExplicitPrompt = Boolean(
      snap && (
        isPendingConnection ||
        snap.prompt_id ||
        snap.promptId ||
        snap.prompt ||
        snap.prompt_preview ||
        snap.found === true ||
        rawEvents.length > ZERO ||
        snap.done === true ||
        snap.provider ||
        snap.model ||
        snap.rag ||
        snap.auto_route ||
        snap.routing
      )
    );

    const hasAnyRealActivity = hasExplicitPrompt || rawSubagents.length > ZERO || rawAdhoc.length > ZERO;
    model.hasTrace = hasAnyRealActivity;

    if (!hasAnyRealActivity) {
      return model;
    }

    const promptId = snap ? (snap.prompt_id || snap.promptId || null) : null;
    const promptText = snap ? redactSnippet(snap.prompt || snap.prompt_preview || snap.title || "", LIMITS_CONFIG.MAX_SNIPPET_CHARS) : "";
    const topProvider = snap ? (snap.provider || (snap.auto_route && snap.auto_route.provider) || (snap.routing && snap.routing.provider) || null) : null;
    const topModel = snap ? (snap.model || (snap.auto_route && snap.auto_route.model) || (snap.routing && snap.routing.model) || null) : null;
    const topEffort = snap ? (snap.effort || (snap.auto_route && snap.auto_route.effort) || (snap.routing && snap.routing.effort) || null) : null;

    model.promptId = promptId ? String(promptId) : null;
    model.promptText = promptText;
    model.providerModel = formatProviderModel(topProvider, topModel, topEffort);

    if (snap && typeof snap.started_at_ms === "number" && Number.isFinite(snap.started_at_ms)) {
      model.startedAtMs = snap.started_at_ms;
    } else if (snap && typeof snap.startedAt === "number" && Number.isFinite(snap.startedAt)) {
      model.startedAtMs = snap.startedAt;
    }
    if (snap && typeof snap.finished_at_ms === "number" && Number.isFinite(snap.finished_at_ms)) {
      model.finishedAtMs = snap.finished_at_ms;
    } else if (snap && typeof snap.finishedAt === "number" && Number.isFinite(snap.finishedAt)) {
      model.finishedAtMs = snap.finishedAt;
    }

    let maxEventElapsedMs = null;
    const normalizedEvents = [];
    const seenToolSatellites = new Map();

    for (let i = ZERO; i < rawEvents.length; i += ONE) {
      const ev = rawEvents[i];
      if (!ev || typeof ev !== "object") continue;
      const kind = String(ev.kind || ev.type || "status").toLowerCase();
      const stageId = classifyEventStage(ev);
      const status = normalizeStatus(
        ev.status || (kind === "error" ? "error" : (kind === "done" || kind === "prompt_end" ? "ok" : "running")),
        NODE_STATUS.ACTIVE
      );
      const title = truncateText(ev.title || ev.name || ev.tool || kind, LIMITS_CONFIG.MAX_TITLE_CHARS);
      const detail = redactSnippet(
        ev.detail != null ? ev.detail : (ev.text != null ? ev.text : (ev.delta != null ? ev.delta : "")),
        LIMITS_CONFIG.MAX_DETAIL_CHARS
      );
      const elapsedMs = typeof ev.elapsed_ms === "number" && Number.isFinite(ev.elapsed_ms) ? ev.elapsed_ms : null;
      if (elapsedMs != null && (maxEventElapsedMs == null || elapsedMs > maxEventElapsedMs)) {
        maxEventElapsedMs = elapsedMs;
      }

      const normEv = {
        index: i,
        id: ev.id || ev.event_id || ev.call_id || String(i),
        kind: kind,
        stageId: stageId,
        title: title,
        detail: detail,
        status: status,
        elapsedMs: elapsedMs,
        provider: ev.provider ? String(ev.provider) : null,
        model: ev.model ? String(ev.model) : null
      };
      normalizedEvents.push(normEv);

      const stage = model.stageById[stageId];
      if (stage) {
        stage.eventCount += ONE;
        if (elapsedMs != null) stage.elapsedMs = elapsedMs;
        if (normEv.provider || normEv.model) {
          stage.provider = normEv.provider || stage.provider;
          stage.model = normEv.model || stage.model;
          stage.providerModel = formatProviderModel(stage.provider, stage.model, null);
        }
        const combinedSnippet = detail ? (title + ": " + detail) : title;
        if (combinedSnippet) stage.snippet = redactSnippet(combinedSnippet, LIMITS_CONFIG.MAX_SNIPPET_CHARS);
        if (status === NODE_STATUS.FAILED) {
          stage.status = NODE_STATUS.FAILED;
        } else if (status === NODE_STATUS.NEEDS_INPUT || REGEX_STAGE.NEEDS_INPUT.test(combinedSnippet)) {
          stage.status = NODE_STATUS.NEEDS_INPUT;
        } else if (status === NODE_STATUS.ACTIVE) {
          stage.status = NODE_STATUS.ACTIVE;
        } else if (status === NODE_STATUS.COMPLETED && stage.status !== NODE_STATUS.FAILED) {
          stage.status = NODE_STATUS.COMPLETED;
        }
      }

      if ((kind === "tool_call" || kind === "tool_result") && stageId === STAGE_IDS.WORKERS) {
        const key = String(ev.call_id || ev.id || title || ("tool-" + i));
        const existingTool = seenToolSatellites.get(key);
        if (existingTool) {
          existingTool.status = kind === "tool_result" ? (status === NODE_STATUS.FAILED ? NODE_STATUS.FAILED : NODE_STATUS.COMPLETED) : status;
          if (elapsedMs != null) existingTool.elapsedMs = elapsedMs;
          if (detail) existingTool.snippet = redactSnippet(detail, LIMITS_CONFIG.MAX_SNIPPET_CHARS);
        } else {
          seenToolSatellites.set(key, {
            id: key,
            title: title,
            status: kind === "tool_result" ? (status === NODE_STATUS.FAILED ? NODE_STATUS.FAILED : NODE_STATUS.COMPLETED) : status,
            provider: normEv.provider || topProvider,
            model: normEv.model || topModel,
            elapsed_ms: elapsedMs,
            detail: detail
          });
        }
      }
    }

    model.events = normalizedEvents;

    /* Populate Prompt stage from real snapshot */
    const stPrompt = model.stageById[STAGE_IDS.PROMPT];
    if (isPendingConnection) {
      stPrompt.status = NODE_STATUS.PENDING_CONNECTION;
      stPrompt.snippet = promptText
        ? (STATUS_LABELS.pending_connection + " — " + promptText)
        : STATUS_LABELS.pending_connection;
      stPrompt.elapsedMs = null;
    } else if (hasExplicitPrompt) {
      stPrompt.status = normalizedEvents.length > ZERO || topProvider || topModel || (snap && snap.done)
        ? NODE_STATUS.COMPLETED
        : NODE_STATUS.ACTIVE;
      stPrompt.snippet = promptText || (model.promptId ? ("Prompt ID: " + model.promptId) : "");
      stPrompt.elapsedMs = stPrompt.elapsedMs != null ? stPrompt.elapsedMs : (normalizedEvents.length > ZERO ? ZERO : null);
    }

    /* Populate Auto-Route stage from real snapshot fields */
    const stRoute = model.stageById[STAGE_IDS.AUTO_ROUTE];
    const routeObj = snap && (snap.auto_route || snap.routing) ? (snap.auto_route || snap.routing) : null;
    if (routeObj || topProvider || topModel || (snap && snap.category)) {
      const rProv = (routeObj && routeObj.provider) || topProvider;
      const rMod = (routeObj && routeObj.model) || topModel;
      const rEff = (routeObj && routeObj.effort) || topEffort;
      const rTier = routeObj && routeObj.tier ? String(routeObj.tier) : null;
      const rCat = (routeObj && routeObj.category) || (snap && snap.category) || null;
      stRoute.provider = rProv ? String(rProv) : null;
      stRoute.model = rMod ? String(rMod) : null;
      stRoute.providerModel = formatProviderModel(rProv, rMod, rEff);
      if (routeObj && typeof routeObj.elapsed_ms === "number") stRoute.elapsedMs = routeObj.elapsed_ms;
      const routeParts = [];
      if (stRoute.providerModel) routeParts.push("Routed to " + stRoute.providerModel);
      if (rTier) routeParts.push("Tier: " + rTier);
      if (rCat) routeParts.push("Category: " + rCat);
      if (routeObj && routeObj.reason) routeParts.push(String(routeObj.reason));
      if (routeParts.length > ZERO && !stRoute.snippet) {
        stRoute.snippet = redactSnippet(routeParts.join(" | "), LIMITS_CONFIG.MAX_SNIPPET_CHARS);
      }
      stRoute.status = routeObj && routeObj.status
        ? normalizeStatus(routeObj.status, NODE_STATUS.COMPLETED)
        : (stRoute.status === NODE_STATUS.PENDING ? NODE_STATUS.COMPLETED : stRoute.status);
    }

    /* Populate Dynamic RAG stage from real snapshot fields (never fabricated) */
    const stRag = model.stageById[STAGE_IDS.DYNAMIC_RAG];
    const ragObj = snap?.rag_trace || snap?.rag || null;
    const ragStatusRaw = ragObj?.status ?? ragObj?.rag_status ?? snap?.rag_status ?? null;
    const ragHitsRaw = ragObj && typeof ragObj.hits === "number"
      ? ragObj.hits
      : (snap && typeof snap.rag_hits === "number" ? snap.rag_hits : null);
    const ragLatencyRaw = ragObj && typeof ragObj.latency_ms === "number"
      ? ragObj.latency_ms
      : (snap && typeof snap.rag_latency_ms === "number" ? snap.rag_latency_ms : null);
    const ragSourcesRaw = ragObj && Array.isArray(ragObj.sources)
      ? ragObj.sources
      : (snap && Array.isArray(snap.rag_sources) ? snap.rag_sources : null);
    const ragBackendRaw = ragObj && ragObj.backend
      ? String(ragObj.backend)
      : (snap && snap.rag_backend ? String(snap.rag_backend) : null);

    if (ragObj || ragStatusRaw != null || ragHitsRaw != null || ragLatencyRaw != null || ragSourcesRaw != null) {
      if (ragLatencyRaw != null) stRag.elapsedMs = ragLatencyRaw;
      if (ragBackendRaw) stRag.providerModel = ragBackendRaw;
      if (ragStatusRaw != null) {
        stRag.status = normalizeStatus(ragStatusRaw, NODE_STATUS.UNKNOWN);
      } else if (ragHitsRaw != null) {
        stRag.status = ragHitsRaw > ZERO ? NODE_STATUS.COMPLETED : NODE_STATUS.SKIPPED;
      }
      const ragBits = [];
      if (ragBackendRaw) ragBits.push("Backend: " + ragBackendRaw);
      if (ragHitsRaw != null) ragBits.push("Hits: " + ragHitsRaw);
      if (ragLatencyRaw != null) ragBits.push("Latency: " + formatElapsedMs(ragLatencyRaw));
      if (ragSourcesRaw && ragSourcesRaw.length > ZERO) {
        ragBits.push("Sources: " + ragSourcesRaw.slice(ZERO, LIMITS_CONFIG.MAX_RAG_SOURCES_PREVIEW).join(", "));
      }
      if (ragStatusRaw === "unavailable") ragBits.push("Status: unavailable (failed open)");
      if (ragStatusRaw === "skipped" || ragStatusRaw === "none") ragBits.push("Skipped · " + (ragObj?.reason || ragObj?.rag_reason || snap?.rag_reason || "reason unknown"));
      if (ragBits.length > ZERO) {
        stRag.snippet = redactSnippet(ragBits.join(" | "), LIMITS_CONFIG.MAX_SNIPPET_CHARS);
      }
      stRag.meta = {
        hits: ragHitsRaw,
        latencyMs: ragLatencyRaw,
        sources: ragSourcesRaw ? ragSourcesRaw.slice(ZERO, LIMITS_CONFIG.MAX_RAG_SOURCES_META) : null,
        backend: ragBackendRaw
      };
    }

    /* Populate Build & Lint, Tests, and Gate & Review stages from real verification/gate fields */
    const stLint = model.stageById[STAGE_IDS.BUILD_LINT];
    const stTests = model.stageById[STAGE_IDS.TESTS];
    const stVerify = model.stageById[STAGE_IDS.VERIFICATION];
    const verifyObj = snap && (snap.verification || snap.checks) ? (snap.verification || snap.checks) : null;
    const runningGates = snap && snap.gate_queue && Array.isArray(snap.gate_queue.running) ? snap.gate_queue.running : [];
    const GATE_LINT_PHASE_S = 25;
    const GATE_TEST_PHASE_S = 95;
    if (verifyObj && typeof verifyObj === "object") {
      const vStatus = normalizeStatus(verifyObj.status, stVerify.status === NODE_STATUS.PENDING ? NODE_STATUS.UNKNOWN : stVerify.status);
      const vBlob = String(verifyObj.summary || verifyObj.detail || "");
      const targetStage = REGEX_STAGE.BUILD_LINT.test(vBlob)
        ? stLint
        : (REGEX_STAGE.TESTS.test(vBlob) ? stTests : stVerify);
      if (targetStage === stTests && stLint.status === NODE_STATUS.PENDING) stLint.status = NODE_STATUS.COMPLETED;
      if (targetStage === stVerify) {
        if (stLint.status === NODE_STATUS.PENDING) stLint.status = NODE_STATUS.COMPLETED;
        if (stTests.status === NODE_STATUS.PENDING) stTests.status = NODE_STATUS.COMPLETED;
      }
      targetStage.status = vStatus;
      if (typeof verifyObj.elapsed_ms === "number") targetStage.elapsedMs = verifyObj.elapsed_ms;
      if (vBlob) targetStage.snippet = redactSnippet(vBlob, LIMITS_CONFIG.MAX_SNIPPET_CHARS);
    } else if (runningGates.length > ZERO) {
      const g0 = runningGates[ZERO];
      const gStageText = String(g0.stage || g0.phase || "");
      const gElapsed = typeof g0.elapsed_s === "number" ? g0.elapsed_s : 0;
      let activeGateStage = stVerify;
      if (REGEX_STAGE.BUILD_LINT.test(gStageText) || (!gStageText && gElapsed < GATE_LINT_PHASE_S)) {
        activeGateStage = stLint;
      } else if (REGEX_STAGE.TESTS.test(gStageText) || (!gStageText && gElapsed < GATE_TEST_PHASE_S)) {
        activeGateStage = stTests;
        if (stLint.status === NODE_STATUS.PENDING) stLint.status = NODE_STATUS.COMPLETED;
      } else {
        activeGateStage = stVerify;
        if (stLint.status === NODE_STATUS.PENDING) stLint.status = NODE_STATUS.COMPLETED;
        if (stTests.status === NODE_STATUS.PENDING) stTests.status = NODE_STATUS.COMPLETED;
      }
      activeGateStage.status = NODE_STATUS.ACTIVE;
      activeGateStage.providerModel = g0.runner_host ? ("Runner: " + g0.runner_host) : null;
      if (typeof g0.elapsed_s === "number") activeGateStage.elapsedMs = g0.elapsed_s * TIMING_CONFIG.MS_PER_SECOND;
      activeGateStage.snippet = redactSnippet(
        "CORE #" + String(g0.pr || "?") + (g0.head_short ? (" @ " + g0.head_short) : ""),
        LIMITS_CONFIG.MAX_SNIPPET_CHARS
      );
    }

    /* Assemble real orbiting satellites (subagents + Ad-Hoc threads + active tools) */
    const satellites = [];
    const seenSatIds = new Set();
    const pushSat = (raw, kind) => {
      if (satellites.length >= ORBIT_GEOMETRY.MAX_VISIBLE_SATELLITES) return;
      const norm = normalizeSatelliteRecord(raw, kind, satellites.length);
      if (!norm || seenSatIds.has(norm.id)) return;
      seenSatIds.add(norm.id);
      satellites.push(norm);
    };

    for (let i = ZERO; i < rawSubagents.length; i += ONE) {
      pushSat(rawSubagents[i], "subagent");
    }
    for (let i = ZERO; i < rawAdhoc.length; i += ONE) {
      pushSat(rawAdhoc[i], "adhoc");
    }
    if (satellites.length === ZERO && seenToolSatellites.size > ZERO) {
      seenToolSatellites.forEach((toolRec) => {
        pushSat(toolRec, "tool");
      });
    }

    model.satellites = satellites;
    model.subagentCount = rawSubagents.length;
    model.adhocCount = rawAdhoc.length;
    model.runningSatelliteCount = satellites.filter((s) => s.status === NODE_STATUS.ACTIVE).length;

    /* Populate Active Workers stage from real subagents/adhoc/events */
    const stWorkers = model.stageById[STAGE_IDS.WORKERS];
    if (!stWorkers.providerModel && model.providerModel) {
      stWorkers.providerModel = model.providerModel;
    }
    if (satellites.length > ZERO) {
      const hasFailedSat = satellites.some((s) => s.status === NODE_STATUS.FAILED);
      const hasNeedsInputSat = satellites.some((s) => s.status === NODE_STATUS.NEEDS_INPUT);
      if (model.runningSatelliteCount > ZERO) {
        stWorkers.status = NODE_STATUS.ACTIVE;
      } else if (hasNeedsInputSat) {
        stWorkers.status = NODE_STATUS.NEEDS_INPUT;
      } else if (hasFailedSat) {
        stWorkers.status = NODE_STATUS.FAILED;
      } else if (satellites.every((s) => s.status === NODE_STATUS.COMPLETED)) {
        stWorkers.status = NODE_STATUS.COMPLETED;
      }
      if (!stWorkers.snippet) {
        stWorkers.snippet = redactSnippet(
          satellites.map((s) => s.label + " (" + STATUS_LABELS[s.status] + ")").join(", "),
          LIMITS_CONFIG.MAX_SNIPPET_CHARS
        );
      }
    }

    /* Populate Reply stage & overall completion/failure truth */
    const stReply = model.stageById[STAGE_IDS.REPLY];
    const hasTerminalErrorEvent = normalizedEvents.some((e) => e.kind === "error" || e.status === NODE_STATUS.FAILED);
    const hasTerminalDoneEvent = normalizedEvents.some((e) => e.kind === "done" || e.kind === "prompt_end");
    const explicitError = snap && snap.error ? redactSnippet(snap.error, LIMITS_CONFIG.MAX_SNIPPET_CHARS) : "";
    const explicitReply = snap && (snap.reply || snap.response) ? redactSnippet(snap.reply || snap.response, LIMITS_CONFIG.MAX_SNIPPET_CHARS) : "";

    const isDone = Boolean(
      (snap && (snap.done === true || normalizeStatus(snap.status, NODE_STATUS.PENDING) === NODE_STATUS.COMPLETED)) ||
      hasTerminalDoneEvent ||
      explicitReply
    );
    const isFailed = Boolean(
      explicitError ||
      (snap && normalizeStatus(snap.status, NODE_STATUS.PENDING) === NODE_STATUS.FAILED) ||
      (hasTerminalErrorEvent && !isDone)
    );
    const isNeedsInput = Boolean(
      (snap && normalizeStatus(snap.status, NODE_STATUS.PENDING) === NODE_STATUS.NEEDS_INPUT) ||
      model.stages.some((st) => st.status === NODE_STATUS.NEEDS_INPUT) ||
      satellites.some((s) => s.status === NODE_STATUS.NEEDS_INPUT)
    );

    if (explicitError) {
      stReply.status = NODE_STATUS.FAILED;
      stReply.snippet = explicitError;
    } else if (isDone) {
      stReply.status = isFailed ? NODE_STATUS.FAILED : NODE_STATUS.COMPLETED;
      if (explicitReply) stReply.snippet = explicitReply;
      if (!stReply.providerModel && model.providerModel) stReply.providerModel = model.providerModel;
    }

    /* Settle earlier active stages when later stages have completed cleanly;
       leave unobserved stages strictly as pending or unknown (never faked!) */
    let highestObservedIndex = -ONE;
    for (let i = ZERO; i < model.stages.length; i += ONE) {
      const st = model.stages[i];
      if (st.status !== NODE_STATUS.PENDING && st.status !== NODE_STATUS.UNKNOWN) {
        highestObservedIndex = i;
      }
    }

    for (let i = ZERO; i < model.stages.length; i += ONE) {
      const st = model.stages[i];
      if (isDone && st.status === NODE_STATUS.ACTIVE) {
        st.status = NODE_STATUS.COMPLETED;
      } else if (i < highestObservedIndex && st.status === NODE_STATUS.ACTIVE && !(st.id === STAGE_IDS.WORKERS && model.runningSatelliteCount > ZERO)) {
        st.status = NODE_STATUS.COMPLETED;
      } else if ((isDone || i < highestObservedIndex) && st.status === NODE_STATUS.PENDING) {
        st.status = NODE_STATUS.UNKNOWN;
      }
    }

    /* Elapsed time strictly from real timestamps or trace event timings */
    if (snap && typeof snap.elapsed_ms === "number" && Number.isFinite(snap.elapsed_ms)) {
      model.elapsedMs = snap.elapsed_ms;
    } else if (snap && typeof snap.duration_ms === "number" && Number.isFinite(snap.duration_ms)) {
      model.elapsedMs = snap.duration_ms;
    } else if (model.startedAtMs != null) {
      const endTs = model.finishedAtMs != null ? model.finishedAtMs : (isDone || isFailed ? null : Date.now());
      if (endTs != null && endTs >= model.startedAtMs) {
        model.elapsedMs = endTs - model.startedAtMs;
      }
    } else if (maxEventElapsedMs != null) {
      model.elapsedMs = maxEventElapsedMs;
    }

    model.done = !isPendingConnection && isDone && model.runningSatelliteCount === ZERO;
    model.failed = isFailed;
    model.needsInput = isNeedsInput;
    model.pendingConnection = isPendingConnection;

    /* Determine currently executing stage for Auto-Follow camera focus */
    let activeStageId = null;
    if (isPendingConnection) {
      activeStageId = STAGE_IDS.PROMPT;
    } else {
      for (let i = model.stages.length - ONE; i >= ZERO; i -= ONE) {
        if (
          model.stages[i].status === NODE_STATUS.ACTIVE ||
          model.stages[i].status === NODE_STATUS.NEEDS_INPUT ||
          model.stages[i].status === NODE_STATUS.PENDING_CONNECTION
        ) {
          activeStageId = model.stages[i].id;
          break;
        }
      }
    }
    model.activeStageId = activeStageId;

    /* Core status mirrors overall real trace state */
    model.core.status = isPendingConnection
      ? NODE_STATUS.PENDING_CONNECTION
      : (isFailed
        ? NODE_STATUS.FAILED
        : (isNeedsInput
          ? NODE_STATUS.NEEDS_INPUT
          : (model.done
            ? NODE_STATUS.COMPLETED
            : (activeStageId || model.runningSatelliteCount > ZERO ? NODE_STATUS.ACTIVE : NODE_STATUS.PENDING))));
    model.core.providerModel = model.providerModel;
    model.core.elapsedMs = model.elapsedMs;
    model.core.snippet = isPendingConnection
      ? (promptText ? (STATUS_LABELS.pending_connection + " — " + promptText) : STATUS_LABELS.pending_connection)
      : (promptText || (model.promptId ? ("Trace ID: " + model.promptId) : "Waiting for live request telemetry"));

    return model;
  }

  /* ── 3D Projection Math ──────────────────────────────────────────────── */

