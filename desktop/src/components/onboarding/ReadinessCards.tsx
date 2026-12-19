// Onboarding cards shared by the first-run modal:
//   "Check this computer"            GET /v1/doctor (generated V1_ROUTES.getDoctor)
//   "Pick a project folder & start"  GET /v1/projects roots, then the app's normal project save
import { useCallback, useEffect, useState } from "react";
import { V1_ROUTES } from "../../generated/v1-client";
import type { DoctorResponse } from "../../generated/v1-contract";
import { listDaemonProjectRoots } from "../../daemonPersistence";
import { s4Json } from "../../panelS4Feeds";
import { readinessRows, UNKNOWN, type DaemonReach, type ReadinessRow } from "./readinessModel";

export interface DoctorResult {
  reach: DaemonReach;
  doctor: DoctorResponse | null;
}

/** Reads the daemon's doctor report. A refusal still proves the daemon is there; no answer means unreachable. */
export async function loadDoctor(): Promise<DoctorResult> {
  try {
    const reply = await s4Json("GET", V1_ROUTES.getDoctor);
    return { reach: "connected", doctor: reply as unknown as DoctorResponse };
  } catch (error) {
    const text = String((error as { code?: unknown; message?: unknown })?.code ?? (error as Error)?.message ?? error);
    return { reach: /unauthor|401|403|forbidden/i.test(text) ? "locked" : "unreachable", doctor: null };
  }
}

export interface CheckComputerCardProps {
  load?: () => Promise<DoctorResult>;
}

export function CheckComputerCard({ load = loadDoctor }: CheckComputerCardProps) {
  const [rows, setRows] = useState<ReadinessRow[] | null>(null);
  const refresh = useCallback(() => {
    setRows(null);
    void load().then(
      (result) => setRows(readinessRows(result.doctor, result.reach)),
      () => setRows(readinessRows(null, "unreachable")),
    );
  }, [load]);
  // eslint-disable-next-line no-restricted-syntax -- external sync: read the daemon's doctor report on mount.
  useEffect(refresh, [refresh]);
  return (
    <section className="ob-section" aria-labelledby="ob-check-title" data-testid="check-computer-card">
      <div className="ob-section-head">
        <h3 className="ob-section-title" id="ob-check-title">Check this computer</h3>
        <button type="button" className="btn" onClick={refresh}>Check again</button>
      </div>
      <p className="ob-mode-desc">What Orbis found here. Nothing is sent anywhere.</p>
      <div className="ob-pro-stack" role="list" aria-live="polite">
        {rows === null && <div role="listitem" className="ob-option-row">Checking…</div>}
        {rows?.map((row) => (
          <div key={row.id} role="listitem" className="ob-option-row" data-check={row.id}>
            <span>{row.label}</span>
            <span className="chip mono">{row.value}</span>
          </div>
        ))}
      </div>
    </section>
  );
}

export interface FirstProjectCardProps {
  /** Saves the project and opens its thread. Resolves to an error line, or null when it started. */
  onStart: (workspace: string) => Promise<string | null>;
  loadRoots?: () => Promise<string[]>;
}

export function FirstProjectCard({ onStart, loadRoots = listDaemonProjectRoots }: FirstProjectCardProps) {
  const [roots, setRoots] = useState<string[] | null | undefined>(undefined);
  const [folder, setFolder] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // eslint-disable-next-line no-restricted-syntax -- external sync: read the daemon's project folders on mount.
  useEffect(() => {
    let live = true;
    void loadRoots().then(
      (found) => { if (live) { setRoots(found); setFolder(found[0] ?? ""); } },
      () => { if (live) setRoots(null); },
    );
    return () => { live = false; };
  }, [loadRoots]);
  const start = () => {
    setBusy(true);
    setError(null);
    void onStart(folder).then(setError, (e: unknown) => setError(String((e as Error)?.message ?? e)))
      .finally(() => setBusy(false));
  };
  const note = roots === undefined ? "Looking for project folders…"
    : roots === null ? `Project folders: ${UNKNOWN}. Orbis did not answer.`
      : roots.length ? "Orbis works inside the folder you pick."
        : "No project folders are set up yet. You can start without one and add a folder later.";
  return (
    <section className="ob-section" aria-labelledby="ob-start-title" data-testid="first-project-card">
      <h3 className="ob-section-title" id="ob-start-title">Pick a project folder &amp; start</h3>
      <div className="ob-section-head">
        <select
          aria-label="Project folder" value={folder}
          disabled={!roots?.length} onChange={(e) => setFolder(e.target.value)}
        >
          {(roots ?? []).map((root) => <option key={root} value={root}>{root}</option>)}
        </select>
        <button type="button" className="btn primary" disabled={busy || roots === undefined} onClick={start}>
          {busy ? "Starting…" : "Start"}
        </button>
      </div>
      <p className="ob-mode-desc" role="status">{error ?? note}</p>
    </section>
  );
}
