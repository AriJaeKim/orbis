import { useId, useState } from "react";
import { toggles } from "../../panelWorkbench/panelFeeds";
import { object } from "../../panelWorkbench/panelFeedModels";
import { REASONING_EFFORTS, REASONING_EFFORT_LABELS, validateProviderConfig,
  type QuickConnectProviderRow } from "./providerConnectPanelModel";

export function ProviderDefaults({ row, saved, loaded }: {
  row: QuickConnectProviderRow; saved: unknown; loaded: boolean;
}) {
  const list = useId();
  const [model, setModel] = useState<string>();
  const [effort, setEffort] = useState<string>();
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState("");
  const current = object(saved);
  const value = model ?? (typeof current.model === "string" ? current.model : "");
  const depth = effort ?? (typeof current.effort === "string" ? current.effort : "");
  const invalid = validateProviderConfig({ ...row.config, defaultModel: value })
    .find(error => error.field === "defaultModel");
  async function apply() {
    const patch = { model: value.trim(), ...(depth ? { effort: depth } : {}) };
    setSaving(true);
    try {
      const response = await toggles({ provider_granularity: { [row.id]: patch } });
      const confirmed = object(object(response.provider_granularity)[row.id]);
      if (confirmed.model !== patch.model || (depth && confirmed.effort !== depth)) throw new Error();
      setModel(patch.model);
      setNotice("Defaults saved.");
    } catch {
      setNotice("Could not confirm provider defaults.");
    } finally {
      setSaving(false);
    }
  }
  return <fieldset disabled={!loaded || saving}>
    <label>Default Model<input value={value} list={list} maxLength={80} placeholder="Provider default"
      onChange={e => { setModel(e.target.value); setNotice(""); }} /></label>
    <datalist id={list}>{row.modelSuggestions.map(id => <option key={id} value={id} />)}</datalist>
    {invalid && <p role="alert">{invalid.message}</p>}
    <label>Reasoning Effort<select value={depth}
      onChange={e => { setEffort(e.target.value); setNotice(""); }}>
      {!depth && <option value="">Provider default</option>}
      {REASONING_EFFORTS.map(level => <option key={level} value={level}>{REASONING_EFFORT_LABELS[level]}</option>)}
    </select></label>
    <button type="button" className="btn" disabled={Boolean(invalid)} onClick={apply}>Apply defaults</button>
    <span role="status">{notice}</span>
  </fieldset>;
}
