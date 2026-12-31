    try {
    window.liveData = data;
    state.providers = applySavedProviderCustomization(buildLiveProviders(data));
    state.inboxItems = buildLiveInbox(data);
    state.machines = buildLiveMachines(data);
    populateComposerComputers((data && data.fleet && Array.isArray(data.fleet.nodes)) ? data.fleet.nodes : []);

    const hooks = data.hooks || {};
    const hookMods = guardModules(hooks);

    // Real audit log from run-log.jsonl
    const rawAudit = Array.isArray(data.audit_log) ? data.audit_log : [];
    state.audit = rawAudit.map((ev) => ({
      ts: fmtClockShort(ev.ts),
      rule: ev.rule || "gate",
      action: ev.action || "HOLD",
      detail: ev.detail || "—"
    }));

    // Real CORE Gate loops (running + queued + recent completed)
    const gq = data.gate_queue || {};
    const teLoops = data.timeline_estimates || {};
    const teLoopRunMap = {};
    const teLoopQMap = {};
    (teLoops.running || []).forEach((x) => { teLoopRunMap[String(x.pr)] = x; });
    (teLoops.queued || []).forEach((x) => { teLoopQMap[String(x.pr)] = x; });
    const DEFAULT_CORE_EST_SECS = 240;
    const MAX_CORE_PROGRESS_PCT = 95;
    const MIN_CORE_PROGRESS_PCT = 4;
    const passDurs = (gq.recent_completed || [])
      .filter((d) => d && d.state !== "failed" && typeof d.duration_s === "number" && d.duration_s > 0)
      .map((d) => d.duration_s)
      .sort((a, b) => a - b);
    const medianPassSec = passDurs.length > 0 ? passDurs[Math.floor(passDurs.length / 2)] : DEFAULT_CORE_EST_SECS;
    const loops = [];
    (gq.running || []).forEach((r) => {
      const rEst = teLoopRunMap[String(r.pr)] || null;
      const elapsedSec = typeof (rEst && rEst.elapsed_s) === "number" ? rEst.elapsed_s : (typeof r.elapsed_s === "number" ? r.elapsed_s : 0);
      const estTotalSec = (rEst && typeof rEst.rem_p50_s === "number" && (elapsedSec + rEst.rem_p50_s) > 0)
        ? (elapsedSec + rEst.rem_p50_s)
        : medianPassSec;
      const progressPct = Math.max(
        MIN_CORE_PROGRESS_PCT,
        Math.min(MAX_CORE_PROGRESS_PCT, Math.round((elapsedSec / Math.max(1, estTotalSec)) * 100))
      );
      const etaTxt = rEst
        ? (fmtEtaMins(rEst.elapsed_s) + " elapsed · " + fmtEtaRange(rEst.rem_p50_s, rEst.rem_p80_s) + " left (" + rEst.confidence + (rEst.n > 0 ? (" · n=" + rEst.n) : "") + ")")
        : fmtDurShort(r.elapsed_s);
      loops.push({
        id: "run-" + r.id,
        name: "PR #" + r.pr + " (" + (r.head_short || "—") + ")",
        worktree: "slot:" + (r.slot || "core") + " · " + (r.runner_host || "local"),
        model: "PID " + (r.runner_pid || "—"),
        state: "RUNNING",
        pct: etaTxt,
        progressPct: progressPct
      });
    });
    (gq.queued || []).forEach((q, idx) => {
      const qEst = teLoopQMap[String(q.pr)] || null;
      const qEtaTxt = qEst
        ? (fmtEtaRange(qEst.dur_p50_s, qEst.dur_p80_s) + " · ETA " + fmtEtaClockRange(qEst.finish_p50_ts, qEst.finish_p80_ts))
        : "waiting";
      loops.push({
        id: "q-" + q.id,
        name: "PR #" + q.pr + " (" + (q.head_short || "—") + ")",
        worktree: "slot:" + (q.slot || "core") + " · Queue #" + (idx + 1),
        model: "Added " + fmtClockShort(q.added_at),
        state: "QUEUED",
        pct: qEtaTxt
      });
    });
    (gq.recent_completed || []).slice().reverse().slice(0, 5).forEach((d) => {
      loops.push({
        id: "done-" + d.id,
        name: "PR #" + d.pr + " (" + (d.head_short || "—") + ")",
        worktree: (d.ran != null ? (d.ran + " ran · " + (d.failed || 0) + " fail") : "completed"),
        model: fmtDurShort(d.duration_s),
        state: d.state === "failed" ? "FAILED" : "PASS",
        pct: fmtClockShort(d.finished_at)
      });
    });
    state.loops = loops;
    if (typeof window.__fwRefreshOrchPipeline === "function") {
      try { window.__fwRefreshOrchPipeline(); } catch (_) {}
    }

    // Real daemon schedules
    const daemon = (data.providers && data.providers.daemon) || {};
    state.schedules = [
      {
        id: "live-usage-daemon",
        name: "Usage Ledger Daemon",
        cron: "every " + (daemon.interval_s || 30) + "s · PID " + (daemon.pid || "—"),
        active: !!(data.services && data.services.usage_daemon && data.services.usage_daemon.up),
        next: data.services && data.services.usage_daemon && data.services.usage_daemon.age_s != null
          ? ("age " + data.services.usage_daemon.age_s + "s")
          : "unknown"
      },
      {
        id: "live-core-runner",
        name: "CORE Gate Queue Runner",
        cron: "slot:core · PID " + ((gq.runner && gq.runner.pid) || "idle"),
        active: (gq.runner && gq.runner.state === "running"),
        next: (gq.runner && gq.runner.state === "running") ? ("running (" + (gq.queued || []).length + " queued)") : "idle"
      },
      {
        id: "live-personal-collector",
        name: "Native Rust Daemon (fw-daemon)",
        cron: "native Rust :39180 · live poll 5s",
        active: true,
        next: "poll " + fmtClockShort(data.generated_at)
      }
    ];

    // Real probed services + hook modules in Plugins/Services tab
    const svcs = data.services || {};
    state.plugins = [
      { id: "svc-t3", name: "t3-code (:3773)", desc: svcs.t3_code && svcs.t3_code.up ? ("TCP UP · " + svcs.t3_code.latency_ms + "ms") : "TCP OFFLINE", enabled: !!(svcs.t3_code && svcs.t3_code.up) },
      { id: "svc-bonsai", name: "bonsai-27b (:8089)", desc: svcs.bonsai && svcs.bonsai.up ? ("TCP UP · " + svcs.bonsai.latency_ms + "ms") : "TCP OFFLINE", enabled: !!(svcs.bonsai && svcs.bonsai.up) },
      { id: "svc-ollama", name: "ollama (:11434)", desc: svcs.ollama && svcs.ollama.up ? ("TCP UP · " + svcs.ollama.latency_ms + "ms") : "TCP OFFLINE", enabled: !!(svcs.ollama && svcs.ollama.up) },
      { id: "svc-daemon", name: "usage-ledger-daemon", desc: svcs.usage_daemon && svcs.usage_daemon.up ? ("Online · age " + svcs.usage_daemon.age_s + "s" + (daemon.pid ? (
        " · PID " + daemon.pid) : "")) : "Stale or stopped", enabled: !!(svcs.usage_daemon && svcs.usage_daemon.up) }
    ].concat(hookMods.map((m) => ({
      id: "hk-" + m.key,
      name: "hook/" + m.key,
      desc: "Guard preference · enforcement unverified",
      guard: true,
      enabled: m.enabled
    })));

    // Discovery alone does not authorize cross-provider sharing.
    state.skills = (window.fwSkillCatalog?.() || (Array.isArray(data.skills) ? data.skills : []))
      .map(sk => ({ id: sk.name, name: sk.name, desc: sk.desc, enabled: sk.enabled === true }));

    // Per-provider Unknown ≠ 0% fail-closed: only lock out entire mode if ALL cloud providers are unknown
    state.maximizeUsage.telemetryUnknown = computeMaxUsageProjection().telemetryUnknown;

    updateLivePrioritizationItems(data);

    // Update all views cleanly (skip unchanged DOM subtrees unless forceRender is set)
    renderOverviewStatus(forceRender);

    const overviewStreamFp = fwSliceFingerprint({
      gq: data && data.gate_queue,
      prs: [data?.open_prs?.ok, data?.open_prs?.count, prItemsSnap],
      merged: data && data.merged_prs,
      audit: data && data.audit_log,
      traces: data && data.thinking_traces
    });
    if (forceRender || liveRenderFp.overviewStream !== overviewStreamFp) {
      liveRenderFp.overviewStream = overviewStreamFp;
      renderLiveOverviewStream(data);
    }

    renderQuotas(forceRender);

    const swimlanesFp = swimlaneZoom + "|" + swimlaneGroupMode + "|" + fwSliceFingerprint({
      gq: data && data.gate_queue,
      prs: data && data.open_prs,
      te: data && data.timeline_estimates,
      wt: data && data.worktrees
    });
    if (forceRender || liveRenderFp.swimlanes !== swimlanesFp) {
      liveRenderFp.swimlanes = swimlanesFp;
      renderLiveSwimlanes(data);
    }

    renderPrioritizationPanel();
    renderMaximizeUsage();
    const pipelineFp = fwSliceFingerprint({
      prs: [data?.open_prs?.ok, data?.open_prs?.count, prItemsSnap],
      loops: state.loops,
      gq: data && data.gate_queue,
      te: data && data.timeline_estimates
    });
    if (forceRender || liveRenderFp.pipeline !== pipelineFp) {
      liveRenderFp.pipeline = pipelineFp;
      renderPipeline();
    }

    const safetyFp = state.hooksEnabled + "|" + fwSliceFingerprint({
      cached: liveUsingCachedSnapshot,
      hooks: data && data.hooks,
      audit: state.audit
    });
    if (forceRender || liveRenderFp.safety !== safetyFp) {
      liveRenderFp.safety = safetyFp;
      renderHooksControl();
      renderSafety();
    }

    renderFleet(forceRender);

    const inboxFp = fwSliceFingerprint(state.inboxItems);
    if (forceRender || liveRenderFp.inbox !== inboxFp) {
      liveRenderFp.inbox = inboxFp;
      renderInbox();
    }

    renderCustomizeModal();
    renderCompanionWidget();
    syncPromptConsoleWithLive(data);

    const teamGateFp = fwSliceFingerprint(data && data.team_gate);
    if (forceRender || liveRenderFp.teamGate !== teamGateFp) {
      liveRenderFp.teamGate = teamGateFp;
      const safety = $("safetyTeamGateBody");
      const pools = safety || $("timelineTeamGateBody");
      const duplicate = $("timelineTeamGatePanel");
      if (duplicate) duplicate.hidden = Boolean(safety);
      if (pools) pools.innerHTML = renderTeamGatePoolsMarkup(data.team_gate);
    }

    if (orbitEngine && typeof orbitEngine.updateLive === "function") {
      orbitEngine.updateLive(data);
    }
    if (typeof renderDefaultFleetHubLive === "function") {
      renderDefaultFleetHubLive(data);
    }
    updateLiveHeaderStatus();
    } finally {
      restorePollUiState(uiSnap);
    }
    markApplied();
  }
  async function fetchLive(force) {
    if (fwDemoActive()) return;
    const epoch = globalThis.fwOssOnboarding?.generation ?? 0;
    const origin = globalThis.location?.origin;
    if (liveInFlight && liveInFlight.epoch === epoch && liveInFlight.origin === origin && !force) return;
    if (!force && typeof window.__fwOrchIsRunning === "function" && window.__fwOrchIsRunning()
        && isSlowNetworkConnection() && Date.now() - liveLastOkMs < LIVE_POLL_INFLIGHT_PROMPT_MS) return;
    const request = { epoch, origin };
    liveInFlight = request;
    const reqEpoch = window.__fwLivePollEpoch;
    const fetchStartedAt = Date.now();
    const btn = force && $("fwStatusRefresh");
    if (btn) btn.classList.add("is-loading");
    try {
      if (force) fwPanelReadsInvalidate(window.fwLivePath);
      const { data, retained, unchanged } = await fwPanelRead(force ? "/v1/live?refresh=1" : "/v1/live");
      if (request !== liveInFlight || origin !== globalThis.location?.origin || fwDemoActive() || epoch !== (globalThis.fwOssOnboarding?.generation ?? 0)) return;
      if (fwSyntheticSnapshot(data)) {
        window.fwOssOnboarding?.enterDemoMode(data);
        return;
      }
      liveLastDurationMs = Date.now() - fetchStartedAt;
      liveLastOkMs = Date.now();
      liveConsecutiveErrors = 0;
      window.__fwTailscaleOffline = false;
      const stale = isPollResponseStale(reqEpoch, !!force);
      const wasCached = !stale && liveUsingCachedSnapshot;
      liveUsingCachedSnapshot = false;
      liveLiveSyncedOnce = true;
      liveCachedSavedAtMs = 0;
      liveFetchErr = null;
      if (!unchanged) saveLiveSnapshotCache(data);
      let changed = !unchanged;
      try {
        if (stale) {
          if (retained) liveRenderFp.applied = null;
          updateLiveHeaderStatus();
        } else {
          changed = hydrateFromLive(data, { force: !!force || wasCached, retained, unchanged }) !== false;
        }
      } catch (hydrateErr) {
        // A renderer can throw after setting a slice fingerprint. Retry every slice.
        for (const key of Object.keys(liveRenderFp)) liveRenderFp[key] = null;
        if (typeof console !== "undefined" && console.error) {
          console.error("hydrateFromLive error:", hydrateErr);
        }
        updateLiveHeaderStatus();
      }
      window.__fwTailscaleOffline = false;
      if (changed) {
        try {
          window.dispatchEvent(new CustomEvent("fw:live-connected", { detail: data }));
        } catch (_) {}
        try { if (!stale) window.__fwRefreshSidebarWorkers?.(); } catch (_) {}
      } else {
        // Delivery retries must continue even when there is nothing new to paint.
        try { window.__fwFlushOfflinePrompts?.(); } catch (_) {}
      }
      if (typeof window.__fwPollPendingSecrets === "function") {
        try { window.__fwPollPendingSecrets(); } catch (_) {}
      }
      if (force) showToast("Live telemetry refreshed (" + fmtClockShort(data.generated_at) + ")");
    } catch (err) {
      if (request !== liveInFlight || origin !== globalThis.location?.origin || epoch !== (globalThis.fwOssOnboarding?.generation ?? 0)) return;
      liveLastDurationMs = Date.now() - fetchStartedAt;
      liveConsecutiveErrors += 1;
      liveFetchErr = String(err && err.message ? err.message : err);
      window.fwRemoteAccess?.checkLiveFailure?.(liveFetchErr);
      liveRenderFp.applied = liveRenderFp.snapshot = liveRenderFp.safety = null;
      renderGuardSettings();
      const browserOffline = typeof navigator !== "undefined" && navigator.onLine === false;
      const markedOffline = browserOffline || liveConsecutiveErrors >= LIVE_OFFLINE_FAILURE_THRESHOLD;
      if (markedOffline) {
        window.__fwTailscaleOffline = true;
      }
      updateLiveHeaderStatus();
      if (!liveData || liveConsecutiveErrors === 1) renderOverviewProviders();
      if (markedOffline) {
        try {
          window.dispatchEvent(new CustomEvent("fw:live-disconnected", { detail: { error: liveFetchErr } }));
        } catch (_) {}
      }
      if (force && !window.fwPairing?.needsLogin?.()) {
        showToast(window.fwRemoteAccess?.pillText?.() || "Reconnecting to Tailscale (" + liveFetchErr + ")");
      }
    } finally {
      if (request === liveInFlight) {
        liveInFlight = false;
        if (btn) btn.classList.remove("is-loading");
      }
    }
  }

  function buildAuxFetchInit() {
    const init = { cache: "no-store", credentials: "same-origin" };
    if (typeof AbortSignal !== "undefined" && typeof AbortSignal.timeout === "function") {
      init.signal = AbortSignal.timeout(LIVE_AUX_FETCH_TIMEOUT_MS);
    }
    return init;
  }

  function initLocalLlmControls() {
    const card = $("localLlmControl");
    const badge = $("localLlmStatus");
    const toggle = $("localLlmToggle");
    const externalHelp = $("localLlmExternalHelp");
    const summary = $("localLlmSummary");
    const feedback = $("localLlmFeedback");
    const form = $("localLlmForm");
    const reset = $("localLlmReset");
    const save = form.querySelector("[type=submit]");
    const fields = form.elements;
    const STATUS_POLL_MS = 2500;
    const views = {
      running: ["Running", "ok"],
      starting: ["Starting", "warn"],
      stopped: ["Stopped", ""],
      unknown: ["Unknown", "warn"]
    };
    let snapshot;
    let bearer;
    let pending;
    let busy = false;
    let dirty = false;

    function render() {
      const state = snapshot?.status || "unknown";
      const [label, tone] = views[state] || views.unknown;
      if (badge.textContent !== label) badge.textContent = label;
      badge.className = "tag mono " + tone;
      const managed = snapshot?.managed_pid != null;
      const external = !managed && (snapshot?.external || state === "running" || state === "starting");
      toggle.textContent = managed || external ? "Stop" : "Start";
      toggle.disabled = busy || !bearer || (!managed && (state !== "stopped" || snapshot?.can_start === false));
      toggle.title = external ? "Started outside Orbis. Stop it in the app that started it." : "";
      externalHelp.textContent = toggle.title;
      externalHelp.hidden = !external;
      reset.disabled = save.disabled = busy || !bearer || managed;
      const details = [];
      if (snapshot?.model_name) details.push(snapshot.model_label || snapshot.model_name);
      summary.title = snapshot?.model_name || "";
      if (snapshot?.port != null) details.push("Port " + snapshot.port);
      if (snapshot?.message) details.push(snapshot.message);
      if (snapshot?.managed_pid != null && form.closest("details").open) {
        details.push("Stop the managed server before saving changes.");
      }
      summary.textContent = details.join(" · ");
      summary.hidden = !summary.textContent;
      if (!dirty && snapshot?.config) {
        const config = snapshot.config;
        for (const name of ["binary_path", "model_path", "host", "port", "alias"]) {
          fields[name].value = config[name] ?? "";
        }
        const colibri = snapshot.runtime === "Colibri";
        fields.binary_path.placeholder = colibri ? "Managed by Colibri" : snapshot.resolved_binary_path || "Auto-discover llama-server";
        fields.model_path.placeholder = colibri ? snapshot.model_name : snapshot.resolved_model_path || "Auto-discover GGUF model";
        fields.extra_args.value = config.extra_args.join("\n");
      }
    }

    async function request(url, options, retryBusy = true) {
      const response = await fetch(url, { ...buildAuxFetchInit(), ...options });
      const data = await response.json().catch(() => ({}));
      if (retryBusy && response.status === 503 && (data.error?.code ?? data.error) === "local_llm_busy") {
        await new Promise(resolve => setTimeout(resolve, 400));
        return request(url, options, false);
      }
      if (!response.ok) throw new Error(data.message || "Local LLM request failed (HTTP " + response.status + ").");
      if (!options?.method || options.method === "GET") {
        bearer = response.headers.get("X-Orbis-Local-LLM-Bearer");
      }
      return data;
    }

    function poll() {
      if (!busy && !pending && !document.hidden && card.getClientRects().length) {
        pending = (async () => {
          const { V1_ROUTES } = await import("/assets/generated/v1-routes.js");
          snapshot = await request(V1_ROUTES.getLocalLlmStatus);
        })().catch(() => {
          bearer = null;
          snapshot = { status: "unknown", message: "Local LLM status is unavailable." };
        }).finally(() => {
          pending = null;
          render();
        });
      }
    }

    async function change(action, config) {
      if (busy) return;
      busy = true;
      feedback.hidden = true;
      render();
      try {
        await pending;
        if (!bearer) throw new Error("Local LLM authorization is unavailable. Retry when status reconnects.");
        const { V1_ROUTES } = await import("/assets/generated/v1-routes.js");
        const headers = { Authorization: "Bearer " + bearer };
        if (config) headers["Content-Type"] = "application/json";
        const options = {method: "POST", headers};
        if (config) snapshot = await request(V1_ROUTES.putLocalLlmConfig, {method: "PUT", headers, body: JSON.stringify(config)});
        else if (action === "start") snapshot = await request(V1_ROUTES.postLocalLlmStart, options);
        else if (action === "stop") snapshot = await request(V1_ROUTES.postLocalLlmStop, options);
        else throw new Error("Unknown Local LLM action.");
        if (config) {
          dirty = false;
          feedback.textContent = "Configuration saved.";
          feedback.hidden = false;
        }
      } catch (error) {
        feedback.textContent = error.message;
        feedback.hidden = false;
      } finally {
        busy = false;
        render();
        poll();
      }
    }

    toggle.addEventListener("click", () => change(snapshot?.managed_pid != null ? "stop" : "start"));
    reset.addEventListener("click", () => change("config", {}));
    form.closest("details").addEventListener("toggle", render);
    form.addEventListener("input", () => { dirty = true; });
    form.addEventListener("submit", event => {
      event.preventDefault();
      change("config", {
        ...(snapshot?.config?.dflash2 ? {dflash2: snapshot.config.dflash2} : {}),
        binary_path: fields.binary_path.value.trim() || null,
        model_path: fields.model_path.value.trim() || null,
        host: fields.host.value,
        port: fields.port.valueAsNumber,
        alias: fields.alias.value.trim() || null,
        extra_args: fields.extra_args.value.split(/\r?\n/).filter(arg => arg.trim())
      });
    });
    poll();
    fwVisibleInterval(poll, STATUS_POLL_MS);
  }

