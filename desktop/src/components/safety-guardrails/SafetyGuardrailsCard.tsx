import { useState } from "react";

import { LiveFeed } from "../../panelWorkbench/LiveFeed";
import {
  GUARDRAILS, loadGuardrails, saveGuardrail, type GuardrailKey, type Guardrails,
} from "./safetyGuardrails";

function GuardrailSwitches({ initial }: { initial: Guardrails }) {
  const [values, setValues] = useState(initial);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  function toggle(key: GuardrailKey, label: string, next: boolean) {
    setSaving(true);
    setError(null);
    saveGuardrail(key, next).then(
      (confirmed) => { setValues(confirmed); setSaving(false); },
      () => {
        setError(`Could not confirm the change to ${label}. Refresh to check the saved setting.`);
        setSaving(false);
      },
    );
  }

  return (
    <>
      {GUARDRAILS.map(({ key, label }) => (
        <label key={key} style={{ display: "flex", gap: 8, alignItems: "center" }}>
          <input
            type="checkbox"
            role="switch"
            aria-label={label}
            checked={values[key] === true}
            disabled={saving || values[key] === null}
            onChange={(e) => toggle(key, label, e.target.checked)}
          />
          <span>{label}</span>
          <span className="muted">{values[key] === null ? "Unknown" : values[key] ? "On" : "Off"}</span>
        </label>
      ))}
      {error && <p role="alert">{error}</p>}
    </>
  );
}

/** Anti-sabotage guardrail switches, read from and saved to the daemon toggles. */
export function SafetyGuardrailsCard() {
  return (
    <section data-testid="safety-guardrails-card" aria-label="Safety guardrails">
      <h3>Safety guardrails</h3>
      <LiveFeed source="Safety guardrails" load={loadGuardrails}
        render={(values) => values && <GuardrailSwitches initial={values} />} />
    </section>
  );
}
