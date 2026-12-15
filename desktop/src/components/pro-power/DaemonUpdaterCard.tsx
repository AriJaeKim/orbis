import { useCallback, useEffect, useState } from "react";
import { daemonUpdater } from "../../updatesApi";

/// Pro power reads and restores updater state through daemonUpdater.
/// It fails closed: until the daemon confirms a status, the rollback SHA is unknown and restore is off.
/// Restore clears removal while preserving managed policy. The daemon has no route that rolls a build back.

export type DaemonUpdaterStatus = Awaited<ReturnType<typeof daemonUpdater>>;
export type DaemonUpdaterLoad = (action?: "restore") => Promise<DaemonUpdaterStatus>;

const UNKNOWN = "Unknown";

export function DaemonUpdaterCard({ load = daemonUpdater }: { load?: DaemonUpdaterLoad }) {
  const [status, setStatus] = useState<DaemonUpdaterStatus | null>(null);
  const [busy, setBusy] = useState(true);
  const [failure, setFailure] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  const request = useCallback(async (action?: "restore") => {
    setBusy(true);
    setFailure(null);
    setNotice(null);
    try {
      const next = await load(action);
      setStatus(next);
      if (action) setNotice("The daemon confirmed the auto-updater is restored.");
    } catch {
      setStatus(null);
      setFailure(action
        ? "The daemon did not confirm the restore. Updater and rollback state are unknown until a refresh succeeds."
        : "Updater status is unavailable. Rollback state is unknown, so restore is off.");
    } finally {
      setBusy(false);
    }
  }, [load]);

  // eslint-disable-next-line no-restricted-syntax -- read live updater status when the daemon client is attached.
  useEffect(() => { void request(); }, [request]);

  return (
    <article className="card pp-card" data-testid="daemon-updater-card" aria-labelledby="pp-updater-heading">
      <div className="pp-card-head">
        <div>
          <h2 id="pp-updater-heading">Daemon updater &amp; rollback</h2>
          <p className="muted small">
            Read from the daemon. Restore allows checks when policy permits. It does not roll a build back.
          </p>
        </div>
      </div>
      {busy && <p role="status">Checking daemon updater…</p>}
      {failure && <p role="alert" data-testid="daemon-updater-failure">{failure}</p>}
      {notice && <p role="status" data-testid="daemon-updater-notice">{notice}</p>}
      <dl className="facts" data-testid="daemon-updater-facts">
        <dt>Auto-updater</dt><dd>{status ? (status.removed ? "Removed" : status.enabled ? "Enabled" : "Disabled by policy") : UNKNOWN}</dd>
        <dt>Last-known-good SHA</dt><dd><code>{status?.rollbackSha ?? UNKNOWN}</code></dd>
        <dt>Rollback binary SHA-256</dt><dd><code>{status?.binarySha ?? UNKNOWN}</code></dd>
      </dl>
      <div className="pp-actions">
        {status?.removed && (
          <button type="button" className="btn" disabled={busy} onClick={() => void request("restore")}>
            Restore auto-updater
          </button>
        )}
        <button type="button" className="btn" disabled={busy} onClick={() => void request()}>Refresh updater</button>
      </div>
    </article>
  );
}
