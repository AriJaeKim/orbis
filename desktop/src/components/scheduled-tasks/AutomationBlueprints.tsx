import { useEffect, useRef, useState, type FormEvent } from "react";
import {
  blueprintsClient, slotValues, WEEKDAYS, type Blueprint, type BlueprintField, type BlueprintsClient, type SlotValue,
} from "./blueprintsClient";

function initialValue(field: BlueprintField): SlotValue {
  if (field.type === "weekdays") return Array.isArray(field.default) ? field.default : [];
  if (typeof field.default === "string") return field.default;
  return field.type === "enum" ? field.options[0] ?? "" : "";
}

function Slot({ field, value, onChange }: { field: BlueprintField; value: SlotValue; onChange: (value: SlotValue) => void }) {
  if (field.type === "weekdays") {
    const days = Array.isArray(value) ? value : [];
    return (
      <fieldset>
        <legend>{field.label}</legend>
        {WEEKDAYS.map(day => (
          <label key={day}>
            <input type="checkbox" checked={days.includes(day)}
              onChange={event => onChange(WEEKDAYS.filter(d => (d === day ? event.target.checked : days.includes(d))))} />
            {` ${day} `}
          </label>
        ))}
      </fieldset>
    );
  }
  const text = typeof value === "string" ? value : "";
  return (
    <label>
      {`${field.label} `}
      {field.type === "enum" ? (
        <select value={text} onChange={event => onChange(event.target.value)}>
          {field.options.map(option => <option key={option}>{option}</option>)}
        </select>
      ) : (
        <input type={field.type === "time" ? "time" : "text"} maxLength={500} required={field.default === undefined}
          value={text} onChange={event => onChange(event.target.value)} />
      )}
    </label>
  );
}

function BlueprintForm({ blueprint, client, onCreated }: { blueprint: Blueprint; client: BlueprintsClient; onCreated: () => void }) {
  const [values, setValues] = useState<Record<string, SlotValue>>(
    () => Object.fromEntries(blueprint.fields.map(field => [field.name, initialValue(field)])));
  const [status, setStatus] = useState("");
  const [busy, setBusy] = useState(false);
  // One request id per filled form, so a retry after a lost reply does not create a second schedule.
  const requestId = useRef<string | null>(null);

  async function submit(event: FormEvent) {
    event.preventDefault();
    setBusy(true);
    setStatus("");
    requestId.current ??= `blueprint-${crypto.randomUUID()}`;
    try {
      await client.instantiate(blueprint.key, requestId.current, slotValues(Object.entries(values)));
      setStatus("Created a paused schedule. Review it above, then resume it.");
      onCreated();
    } catch (error) {
      setStatus(error instanceof Error ? error.message : "Could not create the schedule. Check the values and try again.");
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit} aria-label={blueprint.title}>
      <strong>{blueprint.title}</strong>
      <p>{blueprint.description}</p>
      {blueprint.fields.map(field => (
        <Slot key={field.name} field={field} value={values[field.name] ?? ""}
          onChange={value => { requestId.current = null; setValues(current => ({ ...current, [field.name]: value })); }} />
      ))}
      <button type="submit" disabled={busy}>Create paused schedule</button>
      <p role="status">{status}</p>
    </form>
  );
}

export function AutomationBlueprints({ client = blueprintsClient, onCreated }: {
  client?: BlueprintsClient; onCreated: () => void;
}) {
  const [data, setData] = useState<Awaited<ReturnType<BlueprintsClient["list"]>> | null>(null);
  const [failed, setFailed] = useState(false);
  // eslint-disable-next-line no-restricted-syntax -- one-time load from the daemon
  useEffect(() => {
    let live = true;
    client.list().then(next => { if (live) setData(next); }, () => { if (live) setFailed(true); });
    return () => { live = false; };
  }, [client]);

  return (
    <details>
      <summary>Automation blueprints</summary>
      {failed && <p role="alert">Blueprints are unavailable.</p>}
      {data?.customUnavailable && <p role="alert">Custom blueprints could not be read.</p>}
      {data?.blueprints.map(blueprint => (
        <BlueprintForm key={blueprint.key} blueprint={blueprint} client={client} onCreated={onCreated} />
      ))}
    </details>
  );
}
