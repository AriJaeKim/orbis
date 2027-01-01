import { useOnReshow } from "./KeepAlive";
import { useCallback, useEffect, useRef, useState } from "react";
import { isLiveTauri } from "./api";
import { ErrorBanner, OfflineBanner } from "./Banners";
import { bytes, UNKNOWN } from "./format";
import { SettingRow, SettingsPage } from "./SettingsPrimitives";
import {
  CHANNELS,
  daemonUpdater,
  type UpdaterAction,
  type CheckState,
  DEFAULT_AIRGAP,
  DEFAULT_CHANNEL,
  loadUpdateStatus,
  MAX_SOURCE_CHARS,
  REASON_TEXT,
  runUpdateCheck,
  type StatusState,
  type UpdateCheck,
  type Verdict,
  VERDICT_LABEL,
} from "./updatesApi";

const VERDICT_CLASS: Record<Verdict, string> = { stay: "ok", update: "ok", warn: "err", refused: "err" };

function text(value: string | null | undefined): string {
  return value ? value : UNKNOWN;
}

function StatusCards({ status }: { status: StatusState | null }) {
  const data = status?.data ?? null;
  return (
    <>
      <article className="card">
        <div className="card-head"><h2>Installed</h2>{data?.demo && <span className="chip">Demo</span>}</div>
        {!status && <p className="muted">Loading…</p>}
        <OfflineBanner reason={status?.offline ?? null} />
        <ErrorBanner error={status?.error ?? null} hasLiveData={data !== null} subject="update status" />
        {data && (
          <dl className="facts">
            <dt>Version</dt><dd>{text(data.installed)}</dd>
            <dt>Update key</dt><dd>{data.key_fingerprint ? <code>{data.key_fingerprint}…</code> : "Unreadable"}</dd>
            <dt>Network checks</dt><dd>{data.network_checks ? "On" : "Off"}</dd>
            <dt>Last check</dt><dd>{text(data.last_check)}{data.last_status ? ` (${data.last_status})` : ""}</dd>
          </dl>
        )}
      </article>
      <article className="card">
        <div className="card-head"><h2>Rollback status</h2></div>
        {data && (
          <>
            <dl className="facts">
              <dt>Rollback</dt>
              <dd className={data.rollback_available ? "ok" : undefined}>{data.rollback_available ? "Available" : "No backups"}</dd>
              <dt>Would restore</dt><dd>{text(data.rollback_target)}</dd>
              <dt>Backups</dt>
              <dd>{data.backups.length === 0 ? "None" : data.backups.map((b) => <div key={b.name}><code>{b.name}</code></div>)}</dd>
            </dl>
            {data.rollback_available && (
              <p className="muted small">For a manual rollback, close Fleet Watch. {data.rollback_command}.</p>
            )}
          </>
        )}
      </article>
    </>
  );
}

type UpdaterState = Awaited<ReturnType<typeof daemonUpdater>>;

function AutoUpdater() {
  const [status, setStatus] = useState<UpdaterState | null>(null);
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(true);
  const [failed, setFailed] = useState(false);

  const request = useCallback(async (action?: UpdaterAction) => {
    setBusy(true);
    setConfirm(false);
    setFailed(false);
    try {
      setStatus(await daemonUpdater(action));
    } catch {
      setStatus(null);
      setFailed(true);
    } finally {
      setBusy(false);
    }
  }, []);

  // eslint-disable-next-line no-restricted-syntax -- read the updater state from the daemon on mount.
  useEffect(() => { void request(); }, [request]);
  useOnReshow(() => { if (!busy) void request(); });

  return (
    <article className="card">
      <div className="card-head"><h2>Daemon auto-updater</h2></div>
      {busy && <p role="status">Checking updater state…</p>}
      {failed && <p role="alert">Could not confirm the updater state. Refresh before retrying.</p>}
      {!busy && status && <>
        <dl className="facts">
          <dt>Auto-updater</dt><dd>{status.removed ? "Removed" : status.enabled ? "Enabled" : "Disabled by policy"}</dd>
          <dt>Rollback SHA</dt><dd><code>{text(status.rollbackSha)}</code></dd>
          <dt>Rollback binary SHA-256</dt><dd><code>{text(status.binarySha)}</code></dd>
          {status.cleared !== null && <><dt>Schedules cleared</dt><dd>{status.cleared}</dd></>}
        </dl>
        {status.removed
          ? <button type="button" className="btn" onClick={() => void request("restore")}>Restore auto-updater</button>
          : confirm ? <>
            <p role="alert">Removal clears updater schedules. Restoring the updater leaves those schedules deleted.</p>
            <button type="button" className="btn" onClick={() => void request("remove")}>Confirm removal</button>
            <button type="button" className="btn" onClick={() => setConfirm(false)}>Cancel</button>
          </> : <button type="button" className="btn" onClick={() => setConfirm(true)}>Remove auto-updater</button>}
      </>}
      <button type="button" className="btn" disabled={busy} onClick={() => void request()}>Refresh updater</button>
    </article>
  );
}

export function CheckResult({ check }: { check: UpdateCheck }) {
  const a = check.artifact;
  return (
    <div data-testid="update-result">
      <div className="fw-result-row">
        <span className={`badge ${VERDICT_CLASS[check.verdict]}`}>{VERDICT_LABEL[check.verdict]}</span>
        {check.required && <span className="badge err">Required</span>}
        {check.demo && <span className="chip">Demo</span>}
        <span className="chip">{check.signature_verified ? "Signature verified" : "Not verified"}</span>
      </div>
      <p>{REASON_TEXT[check.reason]}</p>
      {check.signature_verified && (
        <dl className="facts">
          <dt>Installed</dt><dd>{text(check.installed)}</dd>
          <dt>Latest</dt><dd>{text(check.latest)}</dd>
          <dt>Minimum supported</dt><dd>{text(check.min_supported)}</dd>
          <dt>Channel</dt><dd>{text(check.channel)}</dd>
          <dt>Published</dt><dd>{text(check.published)}</dd>
          <dt>Artifact</dt>
          <dd>{a ? `${a.kind === "patch" ? "Patch" : "Full package"}: ${a.file} (${bytes(a.size)})` : UNKNOWN}</dd>
          <dt>Artifact SHA-256</dt><dd>{a ? <code>{a.sha256}</code> : UNKNOWN}</dd>
          <dt>Rollback SHA</dt><dd>{check.rollback_sha ? <code>{check.rollback_sha}</code> : UNKNOWN}</dd>
          <dt>Release notes</dt><dd>{text(check.notes_summary)}</dd>
        </dl>
      )}
      {check.update_command && (
        <p className="muted small">
          Nothing was downloaded or installed. Check the installed version with <code>{check.update_command}</code>, then install the verified platform release.
        </p>
      )}
    </div>
  );
}

export interface UpdatesViewProps {
  status: StatusState | null;
  path: string;
  channel: string;
  airgap: boolean;
  checking: boolean;
  result: CheckState | null;
  embedded?: boolean;
  onPath?: (v: string) => void;
  onChannel?: (v: string) => void;
  onAirgap?: (v: boolean) => void;
  onCheck?: () => void;
}

/// Pure view for tests and the stateful panel.
export function UpdatesView(p: UpdatesViewProps) {
  const body = (
    <section>
      {!p.embedded && (
        <div className="head">
          <div>
            <h1>Updates</h1>
            <p className="muted">Check a signed release manifest from a local file. Nothing is downloaded or installed here.</p>
          </div>
        </div>
      )}
      <div className="grid two">
        <StatusCards status={p.status} />
      </div>
      <AutoUpdater />
      <article className="card fw-check-card">
        <div className="card-head"><h2>Check a manifest</h2></div>
        <SettingRow label="Release channel" description="Which signed release stream the manifest is checked against." htmlFor="update-channel">
          <select id="update-channel" value={p.channel} onChange={(e) => p.onChannel?.(e.target.value)} aria-label="Release channel">
            {CHANNELS.map((c) => <option key={c} value={c}>{c}</option>)}
          </select>
        </SettingRow>
        <SettingRow label="Airgap mode" description="Local files only; no network access is attempted." htmlFor="update-airgap">
          <input id="update-airgap" className="fw-toggle" type="checkbox" checked={p.airgap} onChange={(e) => p.onAirgap?.(e.target.checked)} aria-label="Airgap mode" />
        </SettingRow>
        <SettingRow label="Manifest file" description="Full path to a signed .json manifest." htmlFor="manifest-path" wide>
          <input
            id="manifest-path"
            type="text"
            value={p.path}
            maxLength={MAX_SOURCE_CHARS}
            placeholder="C:\releases\fleet-watch-manifest.json"
            spellCheck={false}
            autoComplete="off"
            onChange={(e) => p.onPath?.(e.target.value)}
          />
        </SettingRow>
        <div className="fw-settings-actions">
          <button type="button" className="btn primary" onClick={p.onCheck} disabled={p.checking}>{p.checking ? "Checking…" : "Check Update"}</button>
        </div>
        {p.result?.error && (
          <div className="banner error fw-result-block" role="alert" aria-live="polite">
            <strong>Check failed.</strong> {p.result.error}
          </div>
        )}
        {p.result?.check && <div className="fw-result-block"><CheckResult check={p.result.check} /></div>}
      </article>
    </section>
  );
  if (p.embedded) return <div className="fw-updates">{body}</div>;
  return <SettingsPage className="fw-updates">{body}</SettingsPage>;
}

export function UpdatesPanel({ embedded = false }: { embedded?: boolean } = {}) {
  const [status, setStatus] = useState<StatusState | null>(null);
  const [path, setPath] = useState("");
  const [channel, setChannel] = useState<string>(DEFAULT_CHANNEL);
  const [airgap, setAirgap] = useState(DEFAULT_AIRGAP);
  const [checking, setChecking] = useState(false);
  const [result, setResult] = useState<CheckState | null>(null);
  const checkGeneration = useRef(0);
  useOnReshow(() => { void loadUpdateStatus(null, !isLiveTauri()).then(setStatus); });

  // eslint-disable-next-line no-restricted-syntax -- read the update status from the daemon on mount.
  useEffect(() => {
    let live = true;
    void loadUpdateStatus(null, !isLiveTauri()).then((s) => live && setStatus(s));
    return () => {
      live = false;
    };
  }, []);

  const onCheck = useCallback(async () => {
    const generation = ++checkGeneration.current;
    setChecking(true);
    try {
      const next = await runUpdateCheck(path, channel, airgap, !isLiveTauri());
      if (generation === checkGeneration.current) setResult(next);
    } finally {
      if (generation === checkGeneration.current) setChecking(false);
    }
  }, [path, channel, airgap]);

  const clear = <T,>(set: (v: T) => void) => (v: T) => {
    checkGeneration.current += 1;
    setChecking(false);
    set(v);
    setResult(null);
  };

  return (
    <UpdatesView
      status={status}
      path={path}
      channel={channel}
      airgap={airgap}
      checking={checking}
      result={result}
      embedded={embedded}
      onPath={clear(setPath)}
      onChannel={clear(setChannel)}
      onAirgap={clear(setAirgap)}
      onCheck={() => void onCheck()}
    />
  );
}
