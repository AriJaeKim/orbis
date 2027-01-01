// "Diagnostics & License": offline license status and activation, and the redacted diagnostics export.
// The container owns state and IPC; LicenseDiagnosticsView is a pure render of that state (unit-tested directly).

import { useOnReshow } from "./KeepAlive";
import { useCallback, useEffect, useState } from "react";
import { isLiveTauri } from "./api";
import { applyLoadResult, type LoadState } from "./App";
import { ErrorBanner, OfflineBanner } from "./Banners";
import { bytes, errorText, LICENSE_LABEL, reasonText, UNKNOWN } from "./format";
import {
  activateToken, DEMO_LICENSE_DETAILS, DEMO_TOKEN, exportReport, licenseDiagApi, verifyToken,
  type DiagnosticsReport, type LicenseDetails, type LicenseTokenCheck, type Outcome,
} from "./licenseDiagApi";

/// The token check shown under the paste box, tied to the exact text it checked.
export interface TokenState {
  checkedToken: string;
  check: LicenseTokenCheck;
  activated: boolean;
  demo: boolean;
}

import { TraceInspectorCard } from "./components/TraceInspectorCard";
import { apiJson } from "./panelWorkbench/panelFeeds";
import { V1_ROUTES } from "./generated/v1-client";

const loadSpans = () => apiJson("GET", V1_ROUTES.getTracesId.replace("{id}", "spans"));

export interface LicenseDiagnosticsState {
  details: LoadState<LicenseDetails> | null;
  token: string;
  tokenResult: TokenState | null;
  tokenError: string | null;
  report: Outcome<DiagnosticsReport> | null;
  reportError: string | null;
  busy: { details: boolean; verify: boolean; activate: boolean; export: boolean };
}

export interface LicenseDiagnosticsHandlers {
  onRefresh: () => void;
  onTokenChange: (token: string) => void;
  onVerify: () => void;
  onActivate: () => void;
  onExport: () => void;
  onUseDemoToken?: () => void;
}

export const INITIAL_STATE: LicenseDiagnosticsState = {
  details: null,
  token: "",
  tokenResult: null,
  tokenError: null,
  report: null,
  reportError: null,
  busy: { details: false, verify: false, activate: false, export: false },
};

/// Activation needs a successful verification of exactly the text now in the box.
export function canActivate(state: Pick<LicenseDiagnosticsState, "token" | "tokenResult" | "busy">): boolean {
  const r = state.tokenResult;
  return Boolean(r && !r.activated && r.check.valid && r.checkedToken === state.token.trim())
    && !state.busy.verify && !state.busy.activate;
}

export function LicenseDiagnosticsPanel({ embedded = false }: { embedded?: boolean } = {}) {
  const [state, setState] = useState<LicenseDiagnosticsState>(INITIAL_STATE);
  const patch = (p: Partial<LicenseDiagnosticsState>) => setState((s) => ({ ...s, ...p }));
  const setBusy = (key: keyof LicenseDiagnosticsState["busy"], value: boolean) =>
    setState((s) => ({ ...s, busy: { ...s.busy, [key]: value } }));

  const refresh = useCallback(async () => {
    setState((s) => ({ ...s, busy: { ...s.busy, details: true } }));
    const offlineEnv = !isLiveTauri();
    const [res] = await Promise.allSettled([licenseDiagApi.details()]);
    // Same rule as the other views: demo only when offline; a live error keeps the last live details.
    setState((s) => ({
      ...s,
      details: applyLoadResult(res, s.details, () => DEMO_LICENSE_DETAILS, offlineEnv),
      busy: { ...s.busy, details: false },
    }));
  }, []);

  // eslint-disable-next-line no-restricted-syntax -- read license state from the daemon on mount.
  useEffect(() => { void refresh(); }, [refresh]);
  useOnReshow(() => { void refresh(); });

  const runToken = async (mode: "verify" | "activate") => {
    const token = state.token.trim();
    setBusy(mode, true);
    patch({ tokenError: null });
    try {
      if (mode === "verify") {
        const out = await verifyToken(token);
        patch({ tokenResult: { checkedToken: token, check: out.value, activated: false, demo: out.demo } });
      } else {
        const out = await activateToken(token);
        const { activated, check, details } = out.value;
        // A successful activation drops the token from memory; the installed license is shown instead.
        setState((s) => ({
          ...s,
          token: activated ? "" : s.token,
          tokenResult: { checkedToken: activated ? "" : token, check, activated, demo: out.demo },
          details: activated && details
            ? { data: details, offline: out.demo ? s.details?.offline ?? null : null, error: null, errorCode: null }
            : s.details,
        }));
      }
    } catch (e) {
      patch({ tokenResult: null, tokenError: errorText(e) });
    }
    setBusy(mode, false);
  };

  const runExport = async () => {
    setBusy("export", true);
    patch({ reportError: null });
    try {
      patch({ report: await exportReport() });
    } catch (e) {
      patch({ report: null, reportError: errorText(e) });
    }
    setBusy("export", false);
  };

  const offline = state.details?.offline != null;
  return (
    <LicenseDiagnosticsView
      state={state}
      embedded={embedded}
      onRefresh={refresh}
      onTokenChange={(token) => patch({ token })}
      onVerify={() => void runToken("verify")}
      onActivate={() => void runToken("activate")}
      onExport={runExport}
      onUseDemoToken={offline ? () => patch({ token: DEMO_TOKEN }) : undefined}
    />
  );
}

export function LicenseDiagnosticsView(props: { state: LicenseDiagnosticsState; embedded?: boolean } & LicenseDiagnosticsHandlers) {
  const { state, embedded = false, onRefresh, onTokenChange, onVerify, onActivate, onExport, onUseDemoToken } = props;
  const Heading = embedded ? "h2" : "h1";
  return (
    <section>
      <header className="head">
        <div>
          <Heading>Diagnostics &amp; License</Heading>
          <p className="muted">Everything here works offline. Nothing is sent anywhere.</p>
        </div>
        <div className="head-actions">
          <button className="btn" onClick={onRefresh} disabled={state.busy.details}>
            {state.busy.details ? "Checking…" : "Refresh"}
          </button>
        </div>
      </header>
      <div className="grid two">
        <LicenseStatusCard details={state.details} />
        <ActivationCard state={state} onTokenChange={onTokenChange} onVerify={onVerify} onActivate={onActivate}
                        onUseDemoToken={onUseDemoToken} />
        <TraceInspectorCard load={loadSpans} />
        <DiagnosticsCard report={state.report} error={state.reportError} busy={state.busy.export} onExport={onExport} />
      </div>
    </section>
  );
}

function Features({ features }: { features: string[] }) {
  if (features.length === 0) return <>{"Edition defaults"}</>;
  return <span className="chips start">{features.map((f) => <span key={f} className="chip">{f}</span>)}</span>;
}

export function LicenseStatusCard({ details }: { details: LoadState<LicenseDetails> | null }) {
  const d = details?.data ?? null;
  const hasLiveData = d !== null && details?.offline === null;
  return (
    <article className="card">
      <div className="card-head">
        <h2>License</h2>
        {d && <span className={`badge license-${d.status.mode}`}>{LICENSE_LABEL[d.status.mode]}</span>}
      </div>
      {!details && <p className="muted">Loading…</p>}
      <OfflineBanner reason={details?.offline ?? null} />
      <ErrorBanner error={details?.error ?? null} hasLiveData={hasLiveData} subject="license details" />
      {d && (
        <dl className="facts">
          <dt>Plan</dt><dd>{d.plan ?? UNKNOWN}</dd>
          <dt>Expires</dt><dd>{d.expiry ?? UNKNOWN}</dd>
          <dt>Seats</dt><dd>{d.seats ?? UNKNOWN}</dd>
          <dt>Features</dt><dd><Features features={d.features} /></dd>
          <dt>Key fingerprint</dt><dd className="mono">{d.key_fingerprint ?? "No public key installed"}</dd>
          <dt>Signature</dt>
          <dd className={d.verified ? "ok" : d.present ? "err" : undefined}>
            {d.verified ? "Verified offline" : d.present ? `Not verified: ${reasonText(d.verification_reason)}` : "No license installed"}
          </dd>
          <dt>Enforcement</dt><dd>{d.status.enforced ? "On" : "Off"}</dd>
          <dt>Reason</dt><dd>{reasonText(d.status.reason)}</dd>
        </dl>
      )}
      <p className="muted small">Only the public key&rsquo;s fingerprint is shown. Private keys never enter this window.</p>
    </article>
  );
}

function ActivationCard(props: {
  state: LicenseDiagnosticsState;
  onTokenChange: (token: string) => void;
  onVerify: () => void;
  onActivate: () => void;
  onUseDemoToken?: () => void;
}) {
  const { state, onTokenChange, onVerify, onActivate, onUseDemoToken } = props;
  const r = state.tokenResult;
  const empty = state.token.trim() === "";
  return (
    <article className="card">
      <div className="card-head"><h2>Activate offline license</h2></div>
      <p className="muted">Paste the license token you received. It is checked on this computer against the bundled public key.</p>
      <textarea
        className="token"
        aria-label="Offline license token"
        placeholder="FWL1.… or the license JSON"
        autoComplete="off"
        spellCheck={false}
        rows={4}
        value={state.token}
        onChange={(e) => onTokenChange(e.target.value)}
      />
      <div className="actions">
        <button className="btn" onClick={onVerify} disabled={empty || state.busy.verify || state.busy.activate}>
          {state.busy.verify ? "Verifying…" : "Verify"}
        </button>
        <button className="btn primary" onClick={onActivate} disabled={!canActivate(state)}>
          {state.busy.activate ? "Activating…" : "Activate"}
        </button>
        {onUseDemoToken && <button className="btn" onClick={onUseDemoToken}>Paste demo token</button>}
      </div>
      {r && <TokenReadout result={r} stale={!r.activated && r.checkedToken !== state.token.trim()} />}
      {state.tokenError && <p className="err" role="alert" aria-live="polite">{state.tokenError}</p>}
    </article>
  );
}

function TokenReadout({ result, stale }: { result: TokenState; stale: boolean }) {
  const { check, activated, demo } = result;
  const summary = [check.plan, check.expiry && `expires ${check.expiry}`, check.seats !== null && `${check.seats} seats`]
    .filter(Boolean)
    .join(" · ");
  return (
    <div className="readout" role="status" aria-live="polite">
      {demo && <p className="muted small">Demo result: no signature was checked.</p>}
      {activated ? (
        <p className="ok">License activated. {summary}</p>
      ) : check.valid ? (
        <p className="ok">Valid license. {summary}</p>
      ) : (
        <p className="err">Not valid: {reasonText(check.reason)}{summary ? ` (${summary})` : ""}</p>
      )}
      {check.features.length > 0 && <Features features={check.features} />}
      {stale && <p className="muted small">The token changed since it was checked. Verify again to activate.</p>}
    </div>
  );
}

function DiagnosticsCard(props: {
  report: Outcome<DiagnosticsReport> | null;
  error: string | null;
  busy: boolean;
  onExport: () => void;
}) {
  const { report, error, busy, onExport } = props;
  const r = report?.value ?? null;
  return (
    <article className="card">
      <div className="card-head"><h2>Diagnostics bundle</h2></div>
      <p className="muted">A redacted, read-only zip of config, status and recent events for support.</p>
      <button className="btn primary" onClick={onExport} disabled={busy}>
        {busy ? "Exporting…" : "Export redacted diagnostics"}
      </button>
      {report?.demo && <OfflineBanner reason="Demo export: no file was written." />}
      {r && (
        <div className="readout" role="status" aria-live="polite">
          <p className="ok">Saved {r.export.file_name} to {r.export.folder_label} ({bytes(r.export.zip_bytes)}).</p>
          <dl className="facts">
            <dt>SHA-256</dt>
            <dd>
              <code className="mono hash">{r.sha256}</code>{" "}
              <span className={`chip ${r.sha256_verified ? "ok" : "err"}`}>
                {r.sha256_verified ? "Matches exporter" : "Does not match exporter"}
              </span>
            </dd>
            <dt>Redacted</dt><dd>{r.redaction.redacted_files} of {r.redaction.included_files} files</dd>
            <dt>Truncated</dt><dd>{r.redaction.truncated_files}</dd>
            <dt>Skipped</dt><dd>{r.redaction.skipped_files}</dd>
            <dt>Missing</dt><dd>{r.redaction.missing_files}</dd>
            <dt>Size</dt><dd>{bytes(r.redaction.original_bytes)} read, {bytes(r.redaction.included_bytes)} kept</dd>
          </dl>
          {r.entries.length > 0 && (
            <ul className="entries">
              {r.entries.map((e) => (
                <li key={e.archive_path}>
                  <code className="mono">{e.archive_path}</code>{" "}
                  <span className="muted small">
                    {reasonText(e.status)}{e.redacted ? " · redacted" : ""}{e.truncated ? " · truncated" : ""}
                  </span>
                </li>
              ))}
            </ul>
          )}
        </div>
      )}
      {error && <p className="err" role="alert" aria-live="polite">{error}</p>}
    </article>
  );
}
