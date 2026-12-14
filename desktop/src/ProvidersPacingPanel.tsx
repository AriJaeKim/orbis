// Providers & Pacing: the schema-v1 provider registry (BYOK / BYO-sub) with per-provider pacing controls and quota
// cap readouts. Keys appear by environment-variable name only; their values never enter this window.

import type { LoadState } from "./App";
import { ErrorBanner, OfflineBanner } from "./Banners";
import { ProviderConfigEditor } from "./ProviderConfigEditor";
import {
  PACING_HINT, PACING_LABEL, PACING_MODES, PROTOCOL_LABEL, REGISTRY_AUTH_LABEL,
  burnPolicyText, capReadout, keyRef, modelsText, monthlyReadout, usageFor, type CapReadout,
} from "./providersPacing";
import type { MeterRow, NormalizedProviderV1, PacingMode, ProviderPacing, ProvidersPacingView } from "./types";

export interface ProvidersPacingProps {
  loaded: LoadState<ProvidersPacingView> | null;
  /// Live (or demo) meters for usage-vs-cap readouts; null when the snapshot is unavailable.
  meters: MeterRow[] | null;
  busy?: boolean;
  /// The provider whose mode change is in flight.
  pendingId?: string | null;
  actionError?: string | null;
  onSetMode?: (providerId: string, mode: PacingMode) => void;
  onRefresh?: () => void;
}

export function ProvidersPacing(props: ProvidersPacingProps) {
  const { loaded, meters, busy = false, pendingId = null, actionError = null, onSetMode, onRefresh } = props;
  const data = loaded?.data ?? null;
  const offline = loaded?.offline ?? null;
  const hasLiveData = data !== null && offline === null;
  const registry = data?.registry ?? null;
  const rows = registry?.ok ? (data?.pacing ?? []) : [];
  return (
    <section>
      <header className="head">
        <div>
          <h1>Providers &amp; Pacing</h1>
          <p className="muted">Bring your own key or subscription. Keys are referenced by environment variable name only.</p>
        </div>
        {onRefresh && (
          <div className="head-actions">
            <button className="btn" onClick={onRefresh} disabled={busy}>{busy ? "Refreshing…" : "Refresh"}</button>
          </div>
        )}
      </header>
      {!loaded && <p className="muted">Loading…</p>}
      <OfflineBanner reason={offline} />
      <ErrorBanner error={loaded?.error ?? null} hasLiveData={hasLiveData} subject="provider registry" />
      {actionError && <div className="banner error" role="alert" aria-live="polite"><strong>Pacing not changed.</strong> {actionError}</div>}
      {registry && !registry.ok && (
        <div className="banner error" role="alert" aria-live="polite">
          <strong>Provider registry blocked.</strong> config.json has {registry.errors.length} provider error
          {registry.errors.length === 1 ? "" : "s"}, so no provider is used until it is fixed.
          <ul className="errors">
            {registry.errors.map((e, i) => (
              <li key={`${e.path}-${i}`}><code>{e.path}</code> {e.message} <span className="muted small">({e.code})</span></li>
            ))}
          </ul>
        </div>
      )}
      {registry?.ok && rows.length === 0 && (
        <div className="banner">
          {registry.source === "missing" ? "No config.json yet; no providers are registered." : "No providers are registered in config.json."}
        </div>
      )}
      {data && rows.length > 0 && data.overrides_persisted && data.effective_verified === false && (
        <div className="banner" role="alert">
          Could not read the daemon's effective pacing. These modes come from config.json and are unverified: a persisted hold may still be enforced.
        </div>
      )}
      {data && rows.length > 0 && !data.overrides_persisted && (
        <p className="muted small">Demo data: pacing changes stay in this window and config.json is not changed. Connect to the daemon to save them.</p>
      )}
      {registry?.ok && rows.length > 0 && (
        <div className="grid">
          {rows.map((row) => {
            const provider = registry.providers[row.provider_id];
            if (!provider) return null;
            return (
              <ProviderCard
                key={row.provider_id}
                provider={provider}
                row={row}
                meter={usageFor(row.meter_source, meters)}
                disabled={busy || pendingId !== null}
                pending={pendingId === row.provider_id}
                persisted={data?.overrides_persisted === true}
                onSetMode={onSetMode}
              />
            );
          })}
        </div>
      )}
      <ProviderConfigEditor />
    </section>
  );
}

function ProviderCard(props: {
  provider: NormalizedProviderV1;
  row: ProviderPacing;
  meter: MeterRow | null;
  disabled: boolean;
  pending: boolean;
  persisted: boolean;
  onSetMode?: (providerId: string, mode: PacingMode) => void;
}) {
  const { provider: p, row, meter, disabled, pending, persisted, onSetMode } = props;
  const name = p.display_name ?? p.id;
  const liveMeter = meter?.live ? meter : null;
  return (
    <article className={`card${p.enabled ? "" : " muted-card"}`} data-provider={p.id}>
      <div className="card-head">
        <h2>{name}</h2>
        <div className="chips">
          <span className={`chip auth-${p.auth_mode}`}>{REGISTRY_AUTH_LABEL[p.auth_mode]}</span>
          {!p.enabled && <span className="chip">Disabled</span>}
          <span className={`chip pacing-${row.mode}`}>{PACING_LABEL[row.mode]}</span>
        </div>
      </div>
      <dl className="facts">
        <dt>ID</dt><dd><code>{p.id}</code></dd>
        <dt>Key</dt><dd>{keyRef(p)}</dd>
        <dt>Protocol</dt><dd>{PROTOCOL_LABEL[p.protocol]}</dd>
        <dt>Endpoint</dt><dd className="wrap">{p.base_url ?? "Provider default"}</dd>
        <dt>Models</dt><dd className="wrap">{modelsText(p.models)}</dd>
        <dt>Burn model</dt><dd>{burnPolicyText(p)}</dd>
      </dl>
      <div className="pacing">
        <div className="seg" role="radiogroup" aria-label={`Pacing for ${name}`}>
          {PACING_MODES.map((m) => (
            <button
              key={m}
              type="button"
              role="radio"
              aria-checked={row.mode === m}
              className={`seg-btn${row.mode === m ? " active" : ""}`}
              title={PACING_HINT[m]}
              disabled={disabled || !onSetMode}
              onClick={() => onSetMode?.(p.id, m)}
            >
              {PACING_LABEL[m]}
            </button>
          ))}
        </div>
        <p className="muted small">
          {pending ? "Applying…" : PACING_HINT[row.mode]}
          {row.session_override && (persisted
            ? ` Saved pacing override; config.json says ${PACING_LABEL[row.configured_mode]}.`
            : ` Demo override (not saved); config.json says ${PACING_LABEL[row.configured_mode]}.`)}
        </p>
      </div>
      <div className="caps">
        {p.unmetered ? (
          <p className="muted small">Unmetered (local compute): no quota to pace.</p>
        ) : (
          <>
            <CapLine label="Weekly" readout={capReadout(liveMeter?.week ?? null, p.caps.weekly_pct)} />
            <CapLine label="5 hours" readout={capReadout(liveMeter?.five_hour ?? null, p.caps.five_hour_pct)} />
          </>
        )}
        <CapLine label="Monthly" readout={monthlyReadout(p.caps.monthly_usd)} />
      </div>
    </article>
  );
}

function CapLine({ label, readout }: { label: string; readout: CapReadout }) {
  return (
    <div className={`cap cap-${readout.state}`}>
      <span className="cap-label">{label}</span>
      <span>{readout.text}</span>
    </div>
  );
}
