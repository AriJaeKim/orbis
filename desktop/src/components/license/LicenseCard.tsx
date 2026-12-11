// Perpetual license & edition status card. Shows the edition state from the Rust verifier and offers an
// offline `license.json` paste/import screen. No outcome here ever disables a local feature.
import { useId, useState, type FormEvent } from "react";
import "./license.css";
import {
  deriveLicenseState,
  formatExpiry,
  screenLicenseText,
  type LicenseFields,
  type LicenseImportResult,
  type LicenseSnapshot,
} from "./licenseModel";

export interface LicenseCardProps {
  /// The installed license as the Rust verifier reported it; `null` when none is installed.
  snapshot: LicenseSnapshot | null;
  nowUnixSecs: number;
  /// Receives a screened (still unverified) license; the caller hands it to the Rust verifier.
  onImport?: (fields: LicenseFields, licenseText: string) => void;
}

export function LicenseCard({ snapshot, nowUnixSecs, onImport }: LicenseCardProps) {
  const titleId = useId();
  const state = deriveLicenseState(snapshot, nowUnixSecs);
  const fields = snapshot?.fields ?? null;
  const [draft, setDraft] = useState("");
  const [result, setResult] = useState<LicenseImportResult | null>(null);

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const screened = screenLicenseText(draft);
    setResult(screened);
    if (screened.ok) {
      onImport?.(screened.fields, draft);
      setDraft("");
    }
  };

  return (
    <section className="license-card" aria-labelledby={titleId} data-license-state={state.kind}>
      <header className="license-card-head">
        <h2 id={titleId}>License &amp; Edition</h2>
        <p role="status" aria-live="polite" className={`license-badge license-badge-${state.tone}`}>
          {state.label}
        </p>
      </header>
      <p className="license-detail">{state.detail}</p>
      <ul className="license-guarantees" aria-label="What your license covers">
        <li>Local features: available</li>
        <li>Updates: {state.updatesIncluded ? "included" : "not included"}</li>
      </ul>
      {fields && <LicenseFieldList fields={fields} label={snapshot?.verification === "valid" || snapshot?.verification === "expired" ? "Installed license" : "Unverified license"} />}
      <LicenseImportPanel
        draft={draft}
        result={result}
        onDraftChange={(next) => {
          setDraft(next);
          setResult(null);
        }}
        onSubmit={submit}
      />
    </section>
  );
}

export function LicenseFieldList({ fields, label }: { fields: LicenseFields; label: string }) {
  return (
    <dl className="license-fields" aria-label={label}>
      <dt>Customer</dt>
      <dd>{fields.customer}</dd>
      <dt>Edition</dt>
      <dd>{fields.edition}</dd>
      <dt>Seats</dt>
      <dd>{fields.seats}</dd>
      <dt>Updates until</dt>
      <dd>
        <time dateTime={fields.expiry}>{formatExpiry(fields)}</time>
      </dd>
    </dl>
  );
}

export interface LicenseImportPanelProps {
  draft: string;
  result: LicenseImportResult | null;
  onDraftChange: (draft: string) => void;
  onSubmit: (event: FormEvent<HTMLFormElement>) => void;
}

/// Stateless paste/import form. Messages are fixed text; the pasted contents are never echoed back.
export function LicenseImportPanel({ draft, result, onDraftChange, onSubmit }: LicenseImportPanelProps) {
  const inputId = useId();
  const hintId = useId();
  const feedbackId = useId();
  const failed = result !== null && !result.ok;
  return (
    <form className="license-import" onSubmit={onSubmit} aria-label="Import license file" noValidate>
      <label htmlFor={inputId}>Paste license.json</label>
      <p id={hintId} className="license-hint">
        Checked offline on this device. Paste the license file only, never a signing key.
      </p>
      <textarea
        id={inputId}
        name="license-json"
        value={draft}
        onChange={(event) => onDraftChange(event.target.value)}
        rows={6}
        spellCheck={false}
        autoComplete="off"
        autoCapitalize="off"
        aria-describedby={result ? `${hintId} ${feedbackId}` : hintId}
        aria-invalid={failed}
      />
      <button type="submit">Check license</button>
      {result && !result.ok && (
        <p id={feedbackId} role="alert" className="license-error">
          {result.message}
        </p>
      )}
      {result?.ok && (
        <div id={feedbackId} role="status" className="license-screened">
          <p>License file looks well-formed. Signature check pending — shown as Unverified until it passes.</p>
          <LicenseFieldList fields={result.fields} label="Screened license" />
        </div>
      )}
    </form>
  );
}
