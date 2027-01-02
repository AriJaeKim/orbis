import { isPageHidden } from "../useIdlePreload";
import { readView, writeView } from "../viewCache";
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";

/// Loads one daemon feed for a workbench panel and renders the panel with it.
///
/// While the request is in flight, or after it fails, the panel renders with `null`, so it shows its own
/// fail-closed "unavailable" state. A failure is reported with a retry button. Nothing is ever filled in with
/// sample data.

type FeedState<T> =
  | { kind: "loading"; revision: number; refreshRevision: number }
  | { kind: "ready" | "stale" | "cached"; data: T; revision: number; refreshRevision: number }
  | { kind: "error"; revision: number; refreshRevision: number };

export interface LiveFeedProps<T> {
  /// Short name of the daemon source, shown in status text ("RAG index", "Provider sign-in status").
  source: string;
  load: () => Promise<T>;
  pollMs?: number;
  /// `reload` reads the feed again. `revision` increments on every live load; `refreshRevision` increments on explicit reload.
  render: (data: T | null, reload: () => void, revision: number, refreshRevision: number) => ReactNode;
}

function lastReading<T>(load: () => Promise<T>, revision: number, refreshRevision: number): FeedState<T> {
  const data = readView<T>(load);
  return data === null
    ? { kind: "loading", revision, refreshRevision }
    : { kind: "cached", data, revision, refreshRevision };
}

function serializeReading(data: unknown): string | null {
  if (data === null || data === undefined) return null;
  try {
    return JSON.stringify(data);
  } catch {
    return null;
  }
}

export function LiveFeed<T>({ source, load, render, pollMs }: LiveFeedProps<T>) {
  const revisionRef = useRef(0);
  const refreshRevRef = useRef(0);
  const prevLoadRef = useRef(load);
  const lastJsonRef = useRef<string | null>(serializeReading(readView<T>(load)));
  const [state, setState] = useState<FeedState<T>>(() => lastReading(load, 0, 0));
  const [attempt, setAttempt] = useState(0);
  const retry = useCallback(() => setAttempt((n) => n + 1), []);

  // eslint-disable-next-line no-restricted-syntax -- external sync: fetch the daemon feed, pause polling while hidden, and drop stale replies.
  useEffect(() => {
    let alive = true;
    let inFlight = false;
    let deferredWhileHidden = false;
    let pendingVisibleRefresh = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    let isManualRefresh = attempt > 0;
    if (prevLoadRef.current !== load) {
      prevLoadRef.current = load;
      lastJsonRef.current = serializeReading(readView<T>(load));
    }
    const clearPollTimer = () => {
      if (timer !== undefined) {
        clearTimeout(timer);
        timer = undefined;
      }
    };
    const scheduleNext = () => {
      clearPollTimer();
      if (alive && pollMs && !isPageHidden()) {
        timer = setTimeout(() => {
          timer = undefined;
          void refresh();
        }, pollMs);
      }
    };
    async function refresh() {
      if (!alive || inFlight) return;
      if (!isManualRefresh && isPageHidden()) {
        deferredWhileHidden = true;
        clearPollTimer();
        return;
      }
      deferredWhileHidden = false;
      inFlight = true;
      clearPollTimer();
      try {
        const data = await load();
        if (alive) {
          writeView(load, data);
          const nextJson = serializeReading(data);
          const contentChanged = nextJson === null || nextJson !== lastJsonRef.current;
          lastJsonRef.current = nextJson;
          if (contentChanged) {
            revisionRef.current += 1;
          }
          if (isManualRefresh) {
            refreshRevRef.current += 1;
            isManualRefresh = false;
          }
          setState({ kind: "ready", data, revision: revisionRef.current, refreshRevision: refreshRevRef.current });
        }
      } catch {
        if (alive) {
          writeView(load, null);
          // Only data this mount saw live may show as stale; an unverified cached reading fails closed.
          setState((prev) => {
            if (prev.kind === "ready" || prev.kind === "stale") {
              return { kind: "stale", data: prev.data, revision: prev.revision, refreshRevision: prev.refreshRevision };
            }
            lastJsonRef.current = null;
            return { kind: "error", revision: revisionRef.current, refreshRevision: refreshRevRef.current };
          });
        }
      } finally {
        inFlight = false;
      }
      if (pendingVisibleRefresh && alive && !isPageHidden()) {
        pendingVisibleRefresh = false;
        void refresh();
        return;
      }
      scheduleNext();
    }
    const onVisibilityChange = () => {
      if (!alive) return;
      if (isPageHidden()) {
        pendingVisibleRefresh = false;
        clearPollTimer();
      } else if (pollMs || deferredWhileHidden) {
        if (inFlight) {
          pendingVisibleRefresh = true;
        } else {
          void refresh();
        }
      }
    };
    if (!pollMs) setState(lastReading(load, revisionRef.current, refreshRevRef.current));
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", onVisibilityChange);
    }
    void refresh();
    return () => {
      alive = false;
      clearPollTimer();
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", onVisibilityChange);
      }
    };
  }, [load, attempt, pollMs]);

  return (
    <div className="live-feed" data-testid="live-feed" data-feed-state={state.kind}>
      {state.kind === "loading" && <p className="muted small" role="status">Reading {source} from the daemon…</p>}
      {state.kind === "cached" && <p className="muted small" role="status">Showing the last reading while {source} refreshes.</p>}
      {state.kind === "stale" && (
        <p className="banner" role="alert">
          {source} is stale. Showing the last successful snapshot. <button type="button" onClick={retry}>Retry</button>
        </p>
      )}
      {state.kind === "error" && (
        <p className="banner" role="alert" data-testid="live-feed-error">
          {source} could not be read from the daemon.{" "}
          <button type="button" onClick={retry}>Retry</button>
        </p>
      )}
      {state.kind === "ready" && (
        <p className="muted small" role="status">
          Live from the daemon. <button type="button" onClick={retry}>Refresh</button>
        </p>
      )}
      {render("data" in state ? state.data : null, retry, state.revision, state.refreshRevision)}
    </div>
  );
}
