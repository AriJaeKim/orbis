import { useEffect, useMemo, useState } from "react";
import { NON_DELEGATE_PROVIDERS, SCHEDULE_ID_PATTERN, type Cadence, type ScheduleClient, type ScheduleInput, type ScheduleRoute } from "./scheduleClient";

const ROUTE_LABELS: Record<ScheduleRoute, string> = {
  console: "Console thread",
  delegate: "Delegate agent",
  direct: "Direct to provider",
};

interface Props {
  initial?: ScheduleInput;
  preview: ScheduleClient["preview"];
  busy: boolean;
  save: (input: ScheduleInput) => void;
  cancel: () => void;
}

export function ScheduleForm({ initial, preview, busy, save, cancel }: Props) {
  const [title, setTitle] = useState(initial?.name ?? "");
  const [prompt, setPrompt] = useState(initial?.prompt ?? "");
  const [mode, setMode] = useState<Cadence["kind"]>(initial?.cadence.kind ?? "interval");
  const initialSeconds = initial?.cadence.kind === "interval" ? initial.cadence.interval_secs : 3600;
  const [unit, setUnit] = useState(initialSeconds % 60 === 0 ? "minutes" : "seconds");
  const [interval, setIntervalValue] = useState(String(unit === "minutes" ? initialSeconds / 60 : initialSeconds));
  const [cron, setCron] = useState(initial?.cadence.kind === "cron" ? initial.cadence.expression : "0 9 * * *");
  const [provider, setProvider] = useState(initial?.provider ?? "");
  const [model, setModel] = useState(initial?.model ?? "");
  const [route, setRoute] = useState<ScheduleRoute>(initial?.route ?? "console");
  const [zone, setZone] = useState(() => Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC");
  const cadence = useMemo((): Cadence | null => {
    if (mode === "cron") return cron.trim().split(/\s+/).length === 5 ? { kind: "cron", expression: cron.trim() } : null;
    const seconds = Number(interval) * (unit === "minutes" ? 60 : 1);
    return Number.isInteger(seconds) && seconds >= 60 && seconds <= 31536000
      ? { kind: "interval", interval_secs: seconds } : null;
  }, [mode, cron, interval, unit]);
  const previewZone = zone.trim();
  const [retry, setRetry] = useState(0);
  const [result, setResult] = useState<{ cadence: Cadence; zone: string; runs: string[] | null }>();
  useEffect(() => {
    if (!cadence || !previewZone) return;
    let current = true;
    const timer = window.setTimeout(async () => {
      try {
        const runs = await preview(cadence, previewZone);
        if (current) setResult({ cadence, zone: previewZone, runs });
      } catch {
        if (current) setResult({ cadence, zone: previewZone, runs: null });
      }
    }, 250);
    return () => { current = false; window.clearTimeout(timer); };
  }, [cadence, previewZone, preview, retry]);
  const runs = result && result.cadence === cadence && result.zone === previewZone ? result.runs : undefined;
  const validText = title.trim() && prompt.trim() &&
    new TextEncoder().encode(title.trim()).length <= 96 && new TextEncoder().encode(prompt.trim()).length <= 8192;
  const idProblem = [provider, model].some(v => v.trim() && !SCHEDULE_ID_PATTERN.test(v.trim()))
    ? "Provider and model ids use up to 128 letters, digits, dashes, underscores, colons or dots."
    : route === "delegate" && NON_DELEGATE_PROVIDERS.has(provider.trim().toLowerCase())
      ? "Local providers cannot take a delegate run. Pick Console thread or Direct to provider." : null;
  const canSave = Boolean(validText && !idProblem && cadence && runs && !busy);

  return <form className="scheduled-tasks__form" aria-label={initial ? "Edit schedule" : "New schedule"}
    onSubmit={event => {
      event.preventDefault();
      if (!canSave || !cadence) return;
      const input: ScheduleInput = { name: title.trim(), prompt: prompt.trim(), cadence };
      if (provider.trim()) input.provider = provider.trim();
      if (model.trim()) input.model = model.trim();
      if (route !== "console") input.route = route;
      save(input);
    }}>
    <fieldset disabled={busy}>
      <legend>{initial ? "Edit schedule" : "New schedule"}</legend>
      <label>Title<input autoFocus required maxLength={96} value={title} onChange={e => setTitle(e.target.value)} /></label>
      <label>Cadence<select value={mode} onChange={e => setMode(e.target.value as Cadence["kind"])}>
        <option value="interval">Interval</option><option value="cron">Cron</option>
      </select></label>
      {mode === "interval" ? <div className="scheduled-tasks__fields">
        <label>Every<input type="number" min={unit === "minutes" ? 1 : 60} step="1" value={interval} required
          onChange={e => setIntervalValue(e.target.value)} /></label>
        <label>Unit<select value={unit} onChange={e => setUnit(e.target.value)}>
          <option value="minutes">Minutes</option><option value="seconds">Seconds</option>
        </select></label>
      </div> : <label>Cron expression (5 fields, UTC)<input required value={cron} onChange={e => setCron(e.target.value)} /></label>}
      <label>Preview timezone<input required value={zone} onChange={e => setZone(e.target.value)} /></label>
      <div role="status"><strong>Next 3 runs</strong>
        {!cadence || !previewZone ? <p>{!previewZone ? "Enter a preview timezone." : mode === "cron"
          ? "Enter a five-field UTC cron expression." : "Enter an interval from 60 seconds to 365 days."}</p> :
          runs === undefined ? <p>Loading preview…</p> :
          runs === null ? <><p>Preview unavailable. Check the cadence, timezone, and daemon connection.</p>
            <button type="button" onClick={() => { setResult(undefined); setRetry(n => n + 1); }}>Retry preview</button></> :
          <ol>{runs.map((run, index) => <li key={index}>{run}</li>)}</ol>}
      </div>
      <div className="scheduled-tasks__fields">
        <label>Route<select value={route} onChange={e => setRoute(e.target.value as ScheduleRoute)}>
          {(Object.keys(ROUTE_LABELS) as ScheduleRoute[]).map(id => <option key={id} value={id}>{ROUTE_LABELS[id]}</option>)}
        </select></label>
        <label>Provider<input value={provider} placeholder="Daemon default" maxLength={128} onChange={e => setProvider(e.target.value)} /></label>
        <label>Model<input value={model} placeholder="Provider default" maxLength={128} onChange={e => setModel(e.target.value)} /></label>
      </div>
      {idProblem && <p role="alert">{idProblem}</p>}
      <label>Prompt<textarea required rows={4} value={prompt} onChange={e => setPrompt(e.target.value)} /></label>
      {title.trim() && prompt.trim() && !validText && <p role="alert">Use up to 96 UTF-8 bytes for the title and 8192 for the prompt.</p>}
      <div className="scheduled-tasks__actions">
        <button type="submit" disabled={!canSave}>{busy ? "Saving…" : "Save"}</button>
        <button type="button" onClick={cancel}>Cancel</button>
      </div>
    </fieldset>
  </form>;
}
