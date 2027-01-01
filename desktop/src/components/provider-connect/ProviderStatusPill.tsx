import { useSyncExternalStore } from "react";
import {
  CONNECT_STATUS_LABELS,
  normalizeConnectStatus,
  type ConnectProviderObservation,
} from "./providerConnectPanelModel";

const CLOCK_TICK_MS = 1_000;

const listeners = new Set<() => void>();
let clockVersion = 0;
let timer: ReturnType<typeof setInterval> | null = null;
let listeningVisibility = false;

function isDocumentHidden(): boolean {
  return typeof document !== "undefined" && document.hidden === true;
}

function notifyListeners() {
  clockVersion += 1;
  for (const listener of listeners) {
    listener();
  }
}

function stopTimer() {
  if (timer === null) return;
  clearInterval(timer);
  timer = null;
}

function startTimer() {
  if (timer !== null || listeners.size === 0 || isDocumentHidden()) return;
  timer = setInterval(() => {
    if (isDocumentHidden()) {
      stopTimer();
      return;
    }
    notifyListeners();
  }, CLOCK_TICK_MS);
}

function onVisibilityChange() {
  if (isDocumentHidden()) {
    stopTimer();
    return;
  }
  notifyListeners();
  startTimer();
}

function attachVisibilityListener() {
  if (listeningVisibility || typeof document === "undefined") return;
  document.addEventListener("visibilitychange", onVisibilityChange);
  listeningVisibility = true;
}

function detachVisibilityListener() {
  if (!listeningVisibility || typeof document === "undefined") return;
  document.removeEventListener("visibilitychange", onVisibilityChange);
  listeningVisibility = false;
}

function subscribeClock(listener: () => void): () => void {
  listeners.add(listener);
  attachVisibilityListener();
  startTimer();
  return () => {
    listeners.delete(listener);
    if (listeners.size === 0) {
      stopTimer();
      detachVisibilityListener();
    }
  };
}

function subscribeNoop(): () => void {
  return () => {};
}

function getClockVersion(): number {
  return clockVersion;
}

function getZeroVersion(): number {
  return 0;
}

export interface ProviderStatusPillProps {
  observation?: ConnectProviderObservation;
  nowMs?: number;
  staleAfterMs?: number;
  futureSkewToleranceMs?: number;
}

export function ProviderStatusPill({
  observation,
  nowMs,
  staleAfterMs,
  futureSkewToleranceMs,
}: ProviderStatusPillProps) {
  const effectiveNowMs = nowMs === undefined ? Date.now() : nowMs;
  const status = normalizeConnectStatus(observation, {
    nowMs: effectiveNowMs,
    staleAfterMs,
    futureSkewToleranceMs,
  });
  const shouldTick = nowMs === undefined && status !== "unknown";

  useSyncExternalStore(
    shouldTick ? subscribeClock : subscribeNoop,
    getClockVersion,
    getZeroVersion,
  );

  return (
    <span className={`pc-status-pill is-${status}`} data-status={status}>
      {CONNECT_STATUS_LABELS[status]}
    </span>
  );
}
