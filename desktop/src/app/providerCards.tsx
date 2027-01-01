import { memo } from "react";
import { LoadNotice, StatusSlot } from "../Banners";
import { AUTH_LABEL, BURN_LABEL, LICENSE_LABEL, reasonText } from "../format";
import type { LicenseStatus, ProviderConfig } from "../types";
import type { LoadState } from "./loadState";

export function Providers({
  loaded,
  busy = false,
  onRefresh,
}: {
  loaded: LoadState<ProviderConfig> | null;
  busy?: boolean;
  onRefresh?: () => void;
}) {
  const data = loaded?.data ?? null;
  const offline = loaded?.offline ?? null;
  return (
    <section>
      <header className="head">
        <div>
          <h2>Detected providers</h2>
          <p className="muted">Built-in meters and burn policy. Key values are never read into this window.</p>
        </div>
        {onRefresh && (
          <div className="head-actions">
            <button className="btn" onClick={onRefresh} disabled={busy}>{busy ? "Refreshing…" : "Refresh"}</button>
          </div>
        )}
      </header>
      {!loaded && <p className="muted">Loading…</p>}
      <LoadNotice subject="provider configuration" reading={loaded} />
      {data && !offline && !data.config_found && <div className="banner">No config.json yet; defaults are shown.</div>}
      {data && (
        <div className="table">
          <div className="tr th"><span>Provider</span><span>Auth</span><span>Meter</span><span>Burn policy</span></div>
          {data.providers.map((p) => {
            return (
              <div className="tr" key={p.id}>
                <span className="strong">{p.name}</span>
                <span>
                  <span className={`chip auth-${p.auth_mode}`}>{AUTH_LABEL[p.auth_mode]}</span>
                  {p.key_env_names.length > 0 && <span className="muted small"> {p.key_env_names.join(", ")}</span>}
                </span>
                <span>{p.metered ? "Live meter" : "—"}</span>
                <span>
                  {BURN_LABEL[p.burn_policy]}
                </span>
              </div>
            );
          })}
        </div>
      )}
    </section>
  );
}

export function LicenseCard({
  license,
  busy = false,
  onRefresh,
}: {
  license: LoadState<LicenseStatus> | null;
  busy?: boolean;
  onRefresh?: () => void;
}) {
  const data = license?.data ?? null;
  return (
    <article className="card">
      <div className="card-head">
        <h2>License</h2>
        <div className="head-actions">
          {data && <span className={`badge license-${data.mode}`}>{LICENSE_LABEL[data.mode]}</span>}
          {onRefresh && (
            <button className="btn" onClick={onRefresh} disabled={busy}>{busy ? "Checking…" : "Refresh"}</button>
          )}
        </div>
      </div>
      {!license && <p className="muted">Loading…</p>}
      <StatusSlot loads={[["license status", license]]} />
      {data && (
        <dl className="facts">
          <dt>Enforcement</dt><dd>{data.enforced ? "On" : "Off"}</dd>
          <dt>Reason</dt><dd>{reasonText(data.reason)}</dd>
        </dl>
      )}
    </article>
  );
}

export const StableProviders = memo(Providers);
