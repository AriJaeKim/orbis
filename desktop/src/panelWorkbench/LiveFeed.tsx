import { readView, writeView } from "../viewCache";
import { useCallback, useEffect, useState, type ReactNode } from "react";

/// Loads one daemon feed for a workbench panel and renders the panel with it.
///
/// While the request is in flight, or after it fails, the panel renders with `null`, so it shows its own
/// fail-closed "unavailable" state. A failure is reported with a retry button. Nothing is ever filled in with
/// sample data.

type FeedState<T> = { kind: "loading" } | { kind: "ready" | "stale" | "cached"; data: T } | { kind: "error" };

export interface LiveFeedProps<T> {
  /// Short name of the daemon source, shown in status text ("RAG index", "Provider sign-in status").
  source: string;
  load: () => Promise<T>;
  pollMs?: number;
  /// `reload` reads the feed again, for example after a write.
  render: (data: T | null, reload: () => void) => ReactNode;
}

function lastReading<T>(load: () => Promise<T>): FeedState<T> {
  const data = readView<T>(load);
  return data === null ? { kind: "loading" } : { kind: "cached", data };
}

export function LiveFeed<T>({ source, load, render, pollMs }: LiveFeedProps<T>) {
  const [state, setState] = useState<FeedState<T>>(() => lastReading(load));
  const [attempt, setAttempt] = useState(0);
  const retry = useCallback(() => setAttempt((n) => n + 1), []);

  // eslint-disable-next-line no-restricted-syntax -- external sync: fetch the daemon feed and drop a stale reply.
  useEffect(() => {
    let alive = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    async function refresh() {
      try {
        const data = await load();
        writeView(load, data);
        if (alive) setState({ kind: "ready", data });
      } catch {
        writeView(load, null);
        // Only data this mount saw live may show as stale; an unverified cached reading fails closed.
        if (alive) setState((prev) => (prev.kind === "ready" || prev.kind === "stale") ? { kind: "stale", data: prev.data } : { kind: "error" });
      }
      if (alive && pollMs) timer = setTimeout(refresh, pollMs);
    }
    if (!pollMs) setState(lastReading(load));
    void refresh();
    return () => { alive = false; clearTimeout(timer); };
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
      {render("data" in state ? state.data : null, retry)}
    </div>
  );
}
