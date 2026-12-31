import { MAX_ACTIVE_STREAMS_MAX, MAX_ACTIVE_STREAMS_MIN } from "./refillHookModel";

/** Optional burn-mode stream floor (`slot_refill.burn_min_streams`); blank keeps the default. */
export function BurnMinStreamsField({ value, raw, error, onChange }: {
  value: number | null;
  raw: string;
  error: string | null;
  onChange: (raw: string) => void;
}) {
  return (
    <div className={`rh-field-card${error ? " is-invalid" : ""}`} data-testid="refill-hook-burn-card">
      <div className="rh-field-head">
        <label className="rh-field-title" htmlFor="rh-burn-streams-input">
          Burn-mode minimum streams
        </label>
        <span className="rh-pill">{value ?? "Default"}</span>
      </div>
      <p className="rh-hint">
        Minimum streams for a provider in burn mode ({MAX_ACTIVE_STREAMS_MIN}–
        {MAX_ACTIVE_STREAMS_MAX}, no higher than the maximum). Leave blank to use the configured default.
      </p>
      <div className="rh-input-row">
        <input
          id="rh-burn-streams-input"
          type="text"
          inputMode="numeric"
          className={`rh-input${error ? " is-invalid" : ""}`}
          placeholder="Default"
          aria-invalid={Boolean(error)}
          aria-describedby={error ? "rh-burn-streams-error" : undefined}
          data-testid="refill-hook-burn-input"
          value={raw}
          onChange={(e) => onChange(e.target.value)}
        />
      </div>
      {error && (
        <p id="rh-burn-streams-error" className="rh-error" role="alert" data-testid="refill-hook-burn-error">
          {error}
        </p>
      )}
    </div>
  );
}
