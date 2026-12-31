  async function flushOfflineQueue() {
    if (flushingOffline || offlineQueue.length === 0) return;
    if (isConnectionOffline()) return;
    if (typeof window.__fwOrchIsRunning === "function" && window.__fwOrchIsRunning()) return;
    if (typeof window.__fwOrchDispatchPrompt !== "function") return;

    flushingOffline = true;
    try {
      while (offlineQueue.length > 0 && !isConnectionOffline()) {
        if (typeof window.__fwOrchIsRunning === "function" && window.__fwOrchIsRunning()) break;
        const item = offlineQueue[0];
        if (item.failed) break;
        const current = window.__fwComposerSnapshot();
        if ((current.thread !== item.thread && current.thread !== item.target) || current.route !== item.route) {
          item.failed = "Return to the original thread and routing settings to retry.";
          break;
        }
        item.sending = true;
        const cancel = item.entry?.row?.querySelector(".fw-pending-conn-cancel");
        if (cancel) cancel.disabled = true;
        let result;
        try {
          result = await window.__fwOrchDispatchPrompt(item.text, {
            queued: true, existingEntry: item.entry, attachments: [], promptId: item.id,
            skipNlRoute: true, route: item.route, targetThreadId: item.target,
            skipEnsureThread: !!item.target, onTarget: id => { item.target = id; }
          });
        } catch { result = { networkError: true }; }
        finally {
          item.sending = false;
          if (cancel) cancel.disabled = false;
        }
        if (result?.ok !== true || result.aborted) {
          item.failed = result?.error || "Delivery unknown. Check the original thread.";
          if (item.entry?.pendingStateEl) item.entry.pendingStateEl.textContent = item.failed;
          break;
        }
        offlineQueue.shift();
        if (result.routedToSideChat) {
          if (item.entry?.pendingStateEl) item.entry.pendingStateEl.textContent = "Saved as Side Chat draft";
        } else markEntryFlushed(item.entry);
      }
    } catch (err) {
      if (offlineQueue.length) offlineQueue[0].failed = err.message || "Delivery unknown";
    } finally {
      flushingOffline = false;
      renderOfflinePendingBubble();
    }
  }
  window.__fwFlushOfflinePrompts = flushOfflineQueue;

  /* ── Event Listeners & Lifecycle Hooks ────────────────────────────────── */

  window.addEventListener("fw:orch-working-state", (ev) => {
    const d = (ev && ev.detail) || {};
    if (d.active && d.wrap) {
      // A background turn's first paint can arrive after we switched back to a live chat.
      const viewed = window.__fwWorkingTurn;
      if (viewed?.adoptStore && viewed.wrap !== d.wrap) {
        window.__fwAdoptWorkingTurn(viewed, activeStageCtl?.bubble);
        return;
      }
      if (offlineStageCtl) {
        offlineStageCtl.destroy();
        offlineStageCtl = null;
      }
      const offEl = document.getElementById("fwOrchOfflineBubble");
      if (offEl) offEl.remove();

      if (activeStageCtl) {
        activeStageCtl.destroy();
        activeStageCtl = null;
      }
      PromptTraceStore.startPrompt(d);
      activeStageCtl = mountStageInBubble(d.wrap, "Live execution stream");
      syncStageAdhoc();
    } else if (!d.active) {
      if (activeStageCtl) {
        activeStageCtl.destroy();
        activeStageCtl = null;
      }
      if (offlineQueue.length > 0) {
        renderOfflinePendingBubble();
      }
    }
  });

  window.addEventListener("fw:orch-trace-event", (ev) => {
    if (ev && ev.detail) {
      PromptTraceStore.ingestEvent(ev.detail);
    }
  });

  window.addEventListener("fw:orch-poll-snapshot", (ev) => {
    if (ev && ev.detail) {
      PromptTraceStore.syncPollSnapshot(ev.detail);
    }
  });

  window.addEventListener("fw:orch-prompt-finished", (ev) => {
    if (ev && ev.detail) {
      PromptTraceStore.finishPrompt(ev.detail);
    }
  });

  window.addEventListener("fw:subagents-updated", (ev) => {
    const subSnap = (ev && ev.detail) || window.__fwOrchSubagents;
    if (subSnap) {
      PromptTraceStore.syncSubagents(subSnap);
      processDelegateTransitions(subSnap);
    }
    if (typeof window.__fwRefreshSubsConsole === "function") {
      try { window.__fwRefreshSubsConsole(); } catch (_) {}
    }
  });

  window.addEventListener("fw:live-connected", (ev) => {
    window.__fwTailscaleOffline = false;
    if (ev && ev.detail) {
      PromptTraceStore.syncLive(ev.detail);
    }
    flushOfflineQueue();
  });

  const HEALTH_PROBE_TIMEOUT_MS = 4000;
  window.addEventListener("online", () => {
    if (offlineQueue.length === 0) return;
    const probeInit = { cache: "no-store", credentials: "same-origin" };
    if (typeof AbortSignal !== "undefined" && typeof AbortSignal.timeout === "function") {
      probeInit.signal = AbortSignal.timeout(HEALTH_PROBE_TIMEOUT_MS);
    }
    fetch("/v1/health", probeInit)
      .then((res) => {
        if (res && res.ok) {
          window.__fwTailscaleOffline = false;
          flushOfflineQueue();
        }
      })
      .catch(() => {});
  });

  /* Watch documentElement data-mode changes to sync Orbit vs Timeline default */
  if (typeof window.MutationObserver === "function" && document.documentElement) {
    const modeObs = new window.MutationObserver(() => {
      if (activeStageCtl) activeStageCtl.syncDefaultMode();
      if (offlineStageCtl) offlineStageCtl.syncDefaultMode();
    });
    modeObs.observe(document.documentElement, { attributes: true, attributeFilter: ["data-mode"] });
  }

  /* Watch #fwTailscaleReconnectPill hidden attribute as an additional reconnect signal */
  const reconnectPill = document.getElementById("fwTailscaleReconnectPill");
  if (reconnectPill && typeof window.MutationObserver === "function") {
    const pillObs = new window.MutationObserver(() => {
      if (reconnectPill.hidden && offlineQueue.length > 0 && !isConnectionOffline()) {
        flushOfflineQueue();
      }
    });
    pillObs.observe(reconnectPill, { attributes: true, attributeFilter: ["hidden"] });
  }

  /* Offline queue auto-probe */
  const OFFLINE_QUEUE_PROBE_MS = 3000;
  fwVisibleInterval(() => {
    if (document.hidden) return;
    if (offlineQueue.length > 0 && !offlineQueue[0].failed && !flushingOffline && typeof window.fetch === "function") {
      window.fetch("/v1/health", { cache: "no-store", credentials: "same-origin" })
        .then((r) => {
          if (r && r.ok) {
            window.__fwTailscaleOffline = false;
            flushOfflineQueue();
          }
        })
        .catch(() => {});
    }
  }, OFFLINE_QUEUE_PROBE_MS);

  async function syncStageAdhoc() {
    const stage = activeStageCtl;
    if (!stage) return;
    if (document.hidden || !stage.needsAdhoc()) {
      // Returning to this same stage must not wait for a pre-hide snapshot.
      if (stage.readingAdhoc && adhocSnapshot === stage.readingAdhoc) adhocSnapshot = null;
      stage.readingAdhoc = null;
      return;
    }
    if (stage.readingAdhoc) return;
    const epoch = (window.__fwAdhocFetchEpoch ??= 0);
    const read = fwReadAdhoc(true);
    const request = adhocSnapshot;
    stage.readingAdhoc = request;
    try {
      const data = await read;
      if (stage === activeStageCtl && stage.readingAdhoc === request &&
          epoch === window.__fwAdhocFetchEpoch && adhocSnapshot?.data === data) {
        PromptTraceStore.syncAdhoc(data.threads);
      }
    } catch (_) {
      // Keep the most recent successful read until the next tick.
    } finally {
      if (stage.readingAdhoc === request) stage.readingAdhoc = null;
    }
  }
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) syncStageAdhoc();
  });

  /* Seed initial host snapshots if already present */
  if (window.__fwOrchSubagents) {
    PromptTraceStore.syncSubagents(window.__fwOrchSubagents);
    processDelegateTransitions(window.__fwOrchSubagents);
  }
  if (window.liveData) {
    PromptTraceStore.syncLive(window.liveData);
  }
})();
