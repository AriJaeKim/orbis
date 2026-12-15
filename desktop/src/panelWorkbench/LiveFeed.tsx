import { useCallback, useEffect, useState, type ReactNode } from "react";

/// Loads one daemon feed for a workbench panel and renders the panel with it.
///
/// While the request is in flight, or after it fails, the panel renders with `null`, so it shows its own
/// fail-closed "unavailable" state. A failure is reported with a retry button. Nothing is ever filled in with
/// sample data.

type FeedState<T> = { kind: "loading" } | { kind: "ready"; data: T } | { kind: "error" };

export interface LiveFeedProps<T> {
  /// Short name of the daemon source, shown in status text ("RAG index", "Provider sign-in status").
  source: string;
  load: () => Promise<T>;
  render: (data: T | null) => ReactNode;
}

export function LiveFeed<T>({ source, load, render }: LiveFeedProps<T>) {
  const [state, setState] = useState<FeedState<T>>({ kind: "loading" });
  const [attempt, setAttempt] = useState(0);
  const retry = useCallback(() => setAttempt((n) => n + 1), []);

  // eslint-disable-next-line no-restricted-syntax -- external sync: fetch the daemon feed and drop a stale reply.
  useEffect(() => {
    let alive = true;
    setState({ kind: "loading" });
    load().then(
      (data) => { if (alive) setState({ kind: "ready", data }); },
      () => { if (alive) setState({ kind: "error" }); },
    );
    return () => { alive = false; };
  }, [load, attempt]);

  return (
    <div className="live-feed" data-testid="live-feed" data-feed-state={state.kind}>
      {state.kind === "loading" && <p className="muted small" role="status">Reading {source} from the daemon…</p>}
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
      {render(state.kind === "ready" ? state.data : null)}
    </div>
  );
}
