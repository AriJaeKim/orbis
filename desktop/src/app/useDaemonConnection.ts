// Polls the daemon for the dashboard, providers and pacing, and owns retry and wake handling.

import { useCallback, useEffect, useRef, useState, type MutableRefObject } from "react";
import { api, isLiveTauri, isOfflineError, OFFLINE } from "../api";
import { isBrowserDaemonActive, isBrowserHostedOrigin, probeBrowserDaemon } from "../browserDaemonTransport";
import { CACHED_SNAPSHOT_REASON, loadCachedSnapshot, saveCachedSnapshot } from "../cachedSnapshot";
import {
  connectionStatus,
  createConnectionRuntime,
  type ConnectionSnapshot,
  type WakeTrigger,
} from "../connectionRuntime";
import { connectionOutcome, fetchSourcedDashboard, sourceFromResult, type DataSource } from "../daemonApi";
import { DEMO_PROVIDERS, DEMO_PROVIDERS_PACING, demoSnapshot } from "../demo";
import { shareSnapshot } from "../pollSnapshot";
import { changePacing } from "../providersPacing";
import { getBrowserStorage } from "../shellState";
import type { DashboardSnapshot, PacingMode, ProviderConfig, ProvidersPacingView } from "../types";
import { isPageHidden, startVisibleInterval } from "../useIdlePreload";
import { applyLoadResult, type LoadState } from "./loadState";

/// Window events that wake the connection runtime (it probes a connected link instead of reconnecting blindly).
const WAKE_EVENTS: readonly ("focus" | "online")[] = ["focus", "online"];

/// `browserDaemonSeen` records whether this browser page has ever reached its daemon.
export function useDaemonConnection(browserDaemonSeen: MutableRefObject<boolean>) {
  const initialCachedRef = useRef(isLiveTauri() ? loadCachedSnapshot(getBrowserStorage()) : null);
  const [cachedSnapshotAtMs, setCachedSnapshotAtMs] = useState<number | null>(
    () => initialCachedRef.current?.cachedAtMs ?? null,
  );
  const [snap, setSnap] = useState<LoadState<DashboardSnapshot> | null>(() =>
    initialCachedRef.current
      ? { data: initialCachedRef.current.snapshot, offline: null, error: null, errorCode: null }
      : null,
  );
  const [providers, setProviders] = useState<LoadState<ProviderConfig> | null>(null);
  const [pacing, setPacing] = useState<LoadState<ProvidersPacingView> | null>(null);
  const [pendingId, setPendingId] = useState<string | null>(null);
  const [pacingError, setPacingError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [now, setNow] = useState(Date.now());
  const [source, setSource] = useState<DataSource | null>(() =>
    initialCachedRef.current ? { kind: "snapshot", reason: CACHED_SNAPSHOT_REASON } : null,
  );
  const [liveStatus, setLiveStatus] = useState<Record<string, unknown> | null>(null);
  const [initialCycleSettled, setInitialCycleSettled] = useState(false);
  const inFlight = useRef(false);
  const pendingManual = useRef(false);
  const mounted = useRef(false);
  const earlyWakeUsed = useRef(false);
  const pacingRevision = useRef(0);
  // Step 13: the single owner of daemon retry state, and its one pending retry timer.
  const connection = useRef(createConnectionRuntime());
  const retryTimer = useRef<number | null>(null);
  const [conn, setConn] = useState<ConnectionSnapshot | null>(null);

  const runCycle = useCallback(async (trigger: WakeTrigger) => {
    if (inFlight.current) {
      if (trigger === "manual") pendingManual.current = true;
      return;
    }
    const tauri = isLiveTauri();
    const browser = !tauri && isBrowserHostedOrigin();
    const tracked = tauri || browser;
    if (tracked) {
      // Give a resumed browser one immediate probe without letting focus storms bypass backoff.
      const resume = browser && (trigger === "online" || trigger === "focus");
      const early = resume && !earlyWakeUsed.current && connection.current.retryDelayMs() !== null;
      if (connection.current.wake(early ? "manual" : trigger) === "wait") {
        rearmRetry();
        return;
      }
      earlyWakeUsed.current = early;
    } else if (trigger !== "manual") {
      return;
    }
    inFlight.current = true;
    setBusy(true);
    // A suspended tab may have missed the clock tick that made its last snapshot stale.
    if (browser) setNow(Date.now());
    // Revalidate even a cached positive or negative probe. Provider calls require an active browser transport.
    const reachable = !browser || await probeBrowserDaemon({ force: true });
    if (!mounted.current) return;
    if (browser && reachable) browserDaemonSeen.current = true;
    const offlineEnv = !tracked || (browser && !browserDaemonSeen.current);
    const unavailable: PromiseRejectedResult = {
      status: "rejected",
      reason: offlineEnv ? OFFLINE : { code: "unreachable", message: "The daemon health check failed." },
    };
    const readRevision = pacingRevision.current;
    const [sourcedRes, provRes, pacingRes] = reachable ? await Promise.allSettled([
      fetchSourcedDashboard(api.liveView, api.dashboard).then((result) => ({
        ...result,
        receivedAtMs: result.source.kind === "live" ? (result.receivedAtMs ?? Date.now()) : result.receivedAtMs,
      })),
      api.providers(), api.providersPacing(),
    ]) : [unavailable, unavailable, unavailable] as const;
    if (!mounted.current) return;
    const dashRes: PromiseSettledResult<DashboardSnapshot> =
      sourcedRes.status === "fulfilled" ? { status: "fulfilled", value: sourcedRes.value.snapshot } : sourcedRes;
    if (tracked) {
      const outcome = connectionOutcome(sourcedRes, Date.now());
      if (outcome === null && browser) connection.current.fail("transient");
      else if (outcome === null) connection.current.cancel();
      else if (outcome.ok) connection.current.deliver(outcome.dataAsOfMs);
      else connection.current.fail(outcome.kind);
      const nextConnection = connection.current.snapshot();
      setConn(prev => shareSnapshot(prev, nextConnection));
      rearmRetry();
    }
    const completedAtMs = Date.now();
    // Only a live poll advances the cached receipt time or overwrites the saved snapshot.
    if (sourcedRes.status === "fulfilled") {
      const { snapshot, source, receivedAtMs, liveStatus: nextStatus } = sourcedRes.value;
      if (snapshot.demo) {
        setCachedSnapshotAtMs(null);
        setLiveStatus(null);
      } else if (source.kind === "live") {
        setLiveStatus(nextStatus ?? null);
        if (typeof receivedAtMs === "number") {
          setCachedSnapshotAtMs(receivedAtMs);
          saveCachedSnapshot(snapshot, receivedAtMs, getBrowserStorage());
        }
      } else {
        setLiveStatus(null);
      }
    } else if (offlineEnv && isOfflineError(sourcedRes.reason)) {
      setLiveStatus(null);
    }
    setSnap((prev) => applyLoadResult(dashRes, prev, () => demoSnapshot(), offlineEnv));
    setSource((prev) => shareSnapshot(prev, sourceFromResult(sourcedRes, prev, offlineEnv)));
    setProviders((prev) => applyLoadResult(provRes, prev, () => DEMO_PROVIDERS, offlineEnv));
    if (readRevision === pacingRevision.current) {
      setPacing((prev) => offlineEnv && prev?.offline
        ? prev
        : applyLoadResult(pacingRes, prev, () => DEMO_PROVIDERS_PACING, offlineEnv));
      setPacingError(null);
    }
    setNow(completedAtMs);
    setInitialCycleSettled(true);
    setBusy(false);
    inFlight.current = false;
    if (pendingManual.current && mounted.current && !isPageHidden()) {
      pendingManual.current = false;
      void runCycle("manual");
    }
  }, []);

  /// Keep exactly one retry timer, armed from the runtime's pending retry (if any). Touches refs only.
  function rearmRetry() {
    if (retryTimer.current !== null) window.clearTimeout(retryTimer.current);
    // No retry is armed while hidden; showing the window runs a cycle that arms it again.
    const delay = isPageHidden() ? null : connection.current.retryDelayMs();
    retryTimer.current = delay === null ? null : window.setTimeout(() => void runCycle("retry_timer"), delay);
  }

  const refresh = useCallback(() => runCycle("manual"), [runCycle]);

  const setPacingMode = useCallback(async (providerId: string, mode: PacingMode) => {
    setPendingId(providerId);
    setPacingError(null);
    const change = await changePacing(pacing, providerId, mode, !isLiveTauri() && !isBrowserDaemonActive());
    // A refresh started before the save settled may still carry the old mode.
    pacingRevision.current++;
    if (!change.actionError) setPacing(change.state);
    setPacingError(change.actionError);
    setPendingId(null);
  }, [pacing]);

  // eslint-disable-next-line no-restricted-syntax -- first daemon read after mount; the cleanup stops late replies from setting state.
  useEffect(() => {
    mounted.current = true;
    void refresh();
    return () => { mounted.current = false; };
  }, [refresh]);
  // eslint-disable-next-line no-restricted-syntax -- refresh timer plus window focus/online and document visibility listeners.
  useEffect(() => {
    if (!isLiveTauri() && !isBrowserHostedOrigin()) return undefined;
    // The visibility handler below already refreshes on return, so the interval does not tick on resume.
    const stopRefreshTimer = startVisibleInterval(
      () => void runCycle("periodic"), connection.current.config.staleThresholdMs / 2, false,
    );
    const handlers = WAKE_EVENTS.map((name) => [name, () => { if (!isPageHidden()) void runCycle(name); }] as const);
    handlers.forEach(([name, h]) => window.addEventListener(name, h));
    const onVisibility = () => {
      if (isPageHidden()) {
        if (retryTimer.current !== null) window.clearTimeout(retryTimer.current);
        retryTimer.current = null;
        return;
      }
      if (document.visibilityState === "visible") void runCycle("focus");
    };
    document.addEventListener("visibilitychange", onVisibility);
    return () => {
      stopRefreshTimer();
      document.removeEventListener("visibilitychange", onVisibility);
      handlers.forEach(([name, h]) => window.removeEventListener(name, h));
      if (retryTimer.current !== null) window.clearTimeout(retryTimer.current);
      retryTimer.current = null;
    };
  }, [runCycle]);
  const connStatus = conn === null ? null : connectionStatus(conn, now, connection.current.config);

  return {
    mounted, snap, source, liveStatus, initialCycleSettled, providers, pacing, pacingError,
    pendingId, busy, now, setNow, cachedSnapshotAtMs, connStatus, refresh, setPacingMode,
  };
}
