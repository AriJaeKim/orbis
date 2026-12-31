import { useEffect, useState } from "react";
import { incidentsClient, type IncidentsClient, type ScheduleIncident } from "./incidentsClient";

const KINDS: Readonly<Record<string, string>> = {
  failure: "Run failed", timeout: "Timed out", monitor_failure: "Monitor keeps failing", stalled: "Stalled",
};
const at = (ms: number | null) => (ms === null ? "at an unknown time" : new Date(ms).toLocaleString());

function outcome(row: ScheduleIncident): string {
  if (row.status === "resolved") return ` · ${row.recovered ? "recovered" : "resolved by hand"} ${at(row.resolvedAtMs)}`;
  return row.status === "acknowledged" ? ` · acknowledged ${at(row.acknowledgedAtMs)}` : "";
}

/** Failing schedules from the daemon's incident log, with acknowledge and resolve. */
export function ScheduleIncidents({ client = incidentsClient }: { client?: IncidentsClient }) {
  const [rows, setRows] = useState<ScheduleIncident[] | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  // eslint-disable-next-line no-restricted-syntax -- one-time load from the daemon
  useEffect(() => {
    let live = true;
    client.list().then(next => { if (live) setRows(next); }, () => { if (live) setError("Incidents are unavailable."); });
    return () => { live = false; };
  }, [client]);

  async function act(work: () => Promise<ScheduleIncident[]>, failure: string) {
    setBusy(true);
    setError("");
    try {
      setRows(await work());
    } catch {
      setError(failure);
    } finally {
      setBusy(false);
    }
  }
  const update = (id: number, status: "acknowledged" | "resolved") => act(async () => {
    const next = await client.update(id, status);
    return (rows ?? []).map(row => (row.id === id ? next : row));
  }, "Could not update the incident. Refresh and try again.");

  const unresolved = rows?.filter(row => row.status !== "resolved").length ?? 0;
  return (
    <details>
      <summary>{unresolved > 0 ? `Schedule incidents (${unresolved} unresolved)` : "Schedule incidents"}</summary>
      {error && <p role="alert">{error}</p>}
      {rows?.length === 0 && <p>No schedule incidents recorded.</p>}
      <ul>
        {rows?.map(row => (
          <li key={row.id}>
            <strong>{row.scheduleName || row.scheduleId}</strong>
            {` · ${KINDS[row.kind] ?? "Failed"} · ${row.failureCount === 1 ? "1 failure" : `${row.failureCount} failures`}`}
            <p>
              {`Opened ${at(row.openedAtMs)} · last failure ${at(row.lastFailureAtMs)}`}
              {row.reason && ` · reason: ${row.reason.replaceAll("_", " ")}`}
              {outcome(row)}
            </p>
            {row.status === "open" && (
              <button type="button" disabled={busy} onClick={() => update(row.id, "acknowledged")}>Acknowledge</button>
            )}
            {row.status !== "resolved" && (
              <button type="button" disabled={busy} onClick={() => update(row.id, "resolved")}>Resolve</button>
            )}
          </li>
        ))}
      </ul>
      <button type="button" disabled={busy}
        onClick={() => act(() => client.list(), "Incidents are unavailable.")}>Refresh incidents</button>
    </details>
  );
}
