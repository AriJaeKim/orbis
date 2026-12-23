import { useOnReshow } from "../../KeepAlive";
import { readView, writeView } from "../../viewCache";
import { useCallback, useEffect, useRef, useState } from "react";
import { loopsClient as defaultClient, type LoopCatalog, type LoopChange, type LoopEntry, type LoopsClient } from "./loopsClient";

/// The daemon's 24/7 loops, shown under the Schedules view. Every row and the scheduler line come from
/// `GET /v1/loops/catalog`; enabling, disabling and cadence or provider overrides go to `POST /v1/loops/toggle`,
/// and the row is replaced with the loop the daemon returns.

export interface ImprovementLoopsProps { client?: LoopsClient }

function schedulerText(catalog: LoopCatalog): string {
  const s = catalog.scheduler;
  if (!s) return "The daemon did not report the loop scheduler state.";
  const base = s.executes ? `Scheduler ${s.mode}: enabled loops run on their cadence.` : `Scheduler ${s.mode}: loops are not executed right now.`;
  return s.degraded || s.reason ? `${base} ${s.reason ?? "Degraded."}` : base;
}

function LoopRow({ loop, busy, onChange }: { loop: LoopEntry; busy: boolean; onChange: (change: LoopChange) => void }) {
  const [cadence, setCadence] = useState(loop.cadence);
  const [provider, setProvider] = useState(loop.provider);
  const cronOk = cadence.trim().split(/\s+/).length === 5;
  const dirty = cadence.trim() !== loop.cadence || provider.trim() !== loop.provider;
  const change: LoopChange = {};
  if (cadence.trim() !== loop.cadence) change.cadence = cadence.trim();
  if (provider.trim() !== loop.provider) change.provider = provider.trim() || null;
  return (
    <li className="scheduled-tasks__task" data-loop-id={loop.id}>
      <div className="scheduled-tasks__heading">
        <strong>{loop.name}</strong>
        <span className="scheduled-tasks__badge">{loop.effectiveActive ? "Active" : "Inactive"}</span>
        {loop.category && <span className="muted small">{loop.category}</span>}
      </div>
      {loop.description && <p className="muted small">{loop.description}</p>}
      {!loop.effectiveActive && loop.inactiveReason && <p className="muted small">Not running: {loop.inactiveReason}</p>}
      <fieldset className="scheduled-tasks__fields" disabled={busy}>
        <label>
          <input type="checkbox" checked={loop.enabled} onChange={(e) => onChange({ enabled: e.target.checked })} />
          Enabled
        </label>
        <label>Cron (UTC)<input value={cadence} onChange={(e) => setCadence(e.target.value)} placeholder={loop.defaultCadence} /></label>
        <label>Provider<input value={provider} onChange={(e) => setProvider(e.target.value)} placeholder={loop.defaultProvider} /></label>
        <button type="button" disabled={!dirty || !cronOk} onClick={() => onChange(change)}>Save</button>
        {loop.hasOverride && (
          <button type="button" onClick={() => onChange({ cadence: null, provider: null })}>Reset to default</button>
        )}
      </fieldset>
      {!cronOk && <p role="alert">Enter a five-field UTC cron expression.</p>}
    </li>
  );
}

export function ImprovementLoops({ client = defaultClient }: ImprovementLoopsProps) {
  const [catalog, setCatalog] = useState<LoopCatalog | null>(() => readView<LoopCatalog>(client));
  const [failed, setFailed] = useState(false);
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);
  const [message, setMessage] = useState<string | null>(null);
  const requestSeq = useRef(0);

  const load = useCallback(async () => {
    const seq = ++requestSeq.current;
    setLoading(true);
    setFailed(false);
    try {
      const next = await client.list();
      if (seq !== requestSeq.current) return;
      writeView(client, next);
      setCatalog(next);
    } catch {
      if (seq !== requestSeq.current) return;
      writeView(client, null);
      setCatalog(null);
      setFailed(true);
    } finally {
      if (seq === requestSeq.current) setLoading(false);
    }
  }, [client]);
  // eslint-disable-next-line no-restricted-syntax -- external sync: read the loop catalog from the daemon on mount.
  useEffect(() => {
    void load();
    return () => { requestSeq.current += 1; };
  }, [load]);

  // Shown again: reconcile behind the cached rows, unless a change is still waiting for the daemon.
  useOnReshow(() => { if (busy === null) void load(); });

  function showLoop(entry: LoopEntry) {
    setCatalog((current) => current && { ...current, loops: current.loops.map((l) => (l.id === entry.id ? entry : l)) });
  }

  async function update(id: string, change: LoopChange) {
    const seq = ++requestSeq.current;
    setBusy(id);
    setLoading(false);
    setMessage(null);
    const before = catalog?.loops.find((l) => l.id === id);
    if (before && change.enabled !== undefined) showLoop({ ...before, enabled: change.enabled });
    try {
      const loop = await client.update(id, change);
      if (seq !== requestSeq.current) return;
      showLoop(loop);
      if (catalog) writeView(client, { ...catalog, loops: catalog.loops.map((l) => (l.id === id ? loop : l)) });
      setMessage(`${loop.name} updated.`);
    } catch {
      if (seq !== requestSeq.current) return;
      if (before) showLoop(before);
      setMessage("The daemon did not confirm the loop change. Nothing was changed here.");
    } finally {
      if (seq === requestSeq.current) setBusy(null);
    }
  }

  return (
    <section className="scheduled-tasks" aria-labelledby="loops-heading" data-testid="improvement-loops">
      <div className="scheduled-tasks__heading">
        <h2 id="loops-heading">24/7 loops</h2>
        <button type="button" onClick={() => void load()} disabled={loading || busy !== null}>Refresh</button>
      </div>
      {failed && <p className="scheduled-tasks__notice" role="alert">Loops could not be read from the daemon.</p>}
      {!failed && !catalog && <p className="muted" role="status">Loading loops…</p>}
      {catalog && <p className="muted small" role="status" data-testid="loop-scheduler">{schedulerText(catalog)}</p>}
      {message && <p className="muted small" role="status">{message}</p>}
      {catalog && catalog.loops.length === 0 && <p className="muted">The daemon reports no loops.</p>}
      {catalog && catalog.loops.length > 0 && (
        <ul className="scheduled-tasks__list">
          {catalog.loops.map((loop) => (
            <LoopRow key={`${loop.id}:${loop.cadence}:${loop.provider}`} loop={loop} busy={busy !== null} onChange={(change) => void update(loop.id, change)} />
          ))}
        </ul>
      )}
    </section>
  );
}
