import { useEffect, useState } from "react";

// Snapshot in ring order (oldest first). IDs must be strings to preserve all 128 bits.
// { retention: { capacity, retained_count, oldest, newest }, records: [...] }
// Grouped traces with { trace_id, spans } are also accepted.
const hops = ["cli", "hooks", "mcp", "http", "peer", "delegate"];
const limit = 50;
function field(value: unknown) {
  return typeof value === "string" && value.trim() ? value : null;
}
function count(value: unknown) {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? value : null;
}
function object(value: unknown): Record<string, unknown> {
  return value && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : {};
}
function parseSnapshot(input: unknown) {
  const data = object(input);
  const retention = object(data.retention);
  const capacity = count(retention.capacity);
  const retained = count(retention.retained_count);
  const oldest = field(retention.oldest);
  const newest = field(retention.newest);
  const summary = `Ring: ${retained ?? "unknown"} retained / ${capacity ?? "unknown"} capacity`;
  const windowText = `Oldest: ${oldest ?? "unknown"} · Newest: ${newest ?? "unknown"}`;
  const rows = data.records ?? data.traces;
  const traces = new Map<string, Map<string, string[]>>();
  if (Array.isArray(rows)) {
    let remaining = 1024;
    for (const row of rows.slice(-remaining).reverse()) {
      if (!remaining) break;
      const record = object(row);
      const id = field(record.trace_id);
      if (!id || (!traces.has(id) && traces.size >= limit)) continue;
      const spans = traces.get(id) ?? new Map<string, string[]>();
      traces.set(id, spans);
      const items = Array.isArray(record.spans) ? record.spans.slice(-remaining) : [record];
      remaining -= items.length;
      for (const item of items) {
        const span = object(item);
        const name = field(span.hop)?.toLowerCase();
        const hop = name === "hook" ? "hooks" : name === "daemon" ? "http" : name;
        if (!hop || !hops.includes(hop)) continue;
        const ms = span.duration_ms;
        const latency = typeof ms === "number" && Number.isFinite(ms) && ms >= 0 ? `${ms} ms` : "unknown";
        const error = field(span.error) ?? (span.status === "error" ? "error" : null);
        const values = spans.get(hop) ?? [];
        values.push([field(span.label), latency, error].filter(Boolean).join(" · "));
        spans.set(hop, values);
      }
    }
  }
  const empty = Array.isArray(rows) && rows.length === 0;
  return { summary, windowText, traces, empty };
}

type Loader = (signal: AbortSignal) => Promise<unknown>;
type Snapshot = ReturnType<typeof parseSnapshot>;

function TraceId({ id }: { id: string }) {
  const [message, setMessage] = useState("");
  async function copy() {
    try {
      await navigator.clipboard.writeText(id);
      setMessage("Trace ID copied.");
    } catch {
      setMessage("Clipboard unavailable. Select and copy the trace ID manually.");
    }
  }
  return <>
    <code style={{ userSelect: "all" }}>{id}</code>{" "}
    <button type="button" onClick={copy}>Copy trace ID</button>
    <span role="status">{message}</span>
  </>;
}

export function TraceInspectorCard({ load }: { load: Loader }) {
  const [generation, setGeneration] = useState(0);
  const [result, setResult] = useState<{ load: Loader; generation: number; data: Snapshot | null }>();
  // eslint-disable-next-line no-restricted-syntax -- Fetch the daemon ring on mount or refresh and discard stale replies on cleanup.
  useEffect(() => {
    const request = new AbortController();
    async function fetchHistory() {
      let data = null;
      try {
        const input = await load(request.signal);
        if (request.signal.aborted) return;
        data = parseSnapshot(input);
      } catch {
        // Transport errors may contain sensitive details.
      }
      if (!request.signal.aborted) setResult({ load, generation, data });
    }
    void fetchHistory();
    return () => request.abort();
  }, [load, generation]);

  const snapshot = result?.load === load && result.generation === generation ? result.data : undefined;
  return <section aria-label="Trace inspector" style={{ overflowWrap: "anywhere" }}>
    <h3>Trace history</h3>
    <button type="button" onClick={() => setGeneration(n => n + 1)}>
      {snapshot === null ? "Retry" : "Refresh"}
    </button>
    {snapshot === undefined ? <p role="status">Loading traces…</p> :
      snapshot === null ? <p role="alert">Could not load trace history.</p> : <>
        <p>{snapshot.summary}<br />{snapshot.windowText}</p>
        {!snapshot.traces.size && <p role="status">{snapshot.empty ? "No traces retained." : "Trace history unknown."}</p>}
        {snapshot.traces.size > 0 && <p>Newest first · Up to {limit} traces</p>}
        {Array.from(snapshot.traces, ([id, spans]) => <article key={id}>
          <TraceId id={id} />
          <dl style={{ display: "grid", gridTemplateColumns: "repeat(auto-fit, minmax(7rem, 1fr))" }}>
            {hops.map(hop => <div key={hop}>
              <dt>{hop}</dt>
              <dd style={{ margin: 0 }}>{spans.get(hop)?.join(", ") ?? "unknown"}</dd>
            </div>)}
          </dl>
        </article>)}
      </>}
  </section>;
}
