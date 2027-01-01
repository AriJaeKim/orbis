import { useEffect, useRef, useState, type FormEvent } from "react";
import { useOnReshow } from "../../KeepAlive";
import { formatDaemonError } from "../../prompterShell";
import {
  autoTaskRoutingClient, effortsByTier, isProRule, taskTiers,
  type Effort, type RoutingClient, type RoutingRule, type RoutingSettings, type TaskTier,
} from "./autoTaskRoutingClient";
import "../../settingsLayout.css";
import "./autoTaskRouting.css";

type DraftRule = Omit<RoutingRule, "match_keywords"> & { keywords: string };
const tierLabel: Record<TaskTier, string> = { light: "Light", standard: "Standard", complex: "Complex" };

function toDraft(settings: RoutingSettings): DraftRule[] {
  return settings.toggles.auto_routing_rules.filter((r): r is RoutingRule => !isProRule(r) && Array.isArray(r.match_keywords)).map(({ match_keywords, ...rule }) => ({
    ...rule, keywords: match_keywords.join("\n"),
  }));
}

export function AutoTaskRoutingSettings({ client = autoTaskRoutingClient }: { client?: RoutingClient }) {
  const [saved, setSaved] = useState<RoutingSettings | null>(null);
  const [draft, setDraft] = useState<DraftRule[]>([]);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [loadAttempt, setLoadAttempt] = useState(0);
  const [conflict, setConflict] = useState(false);
  const [notice, setNotice] = useState("");
  const [error, setError] = useState("");

  // eslint-disable-next-line no-restricted-syntax -- read routing rules from the daemon and ignore late replies.
  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError("");
    void client.load().then((settings) => {
      if (cancelled) return;
      setConflict(false);
      setSaved(settings);
      setDraft(toDraft(settings));
    }).catch((cause: unknown) => {
      if (!cancelled) setError(formatDaemonError(cause, "Could not load routing rules."));
    }).finally(() => {
      if (!cancelled) setLoading(false);
    });
    return () => { cancelled = true; };
  }, [client, loadAttempt]);

  const dirty = saved !== null && JSON.stringify(draft) !== JSON.stringify(toDraft(saved));
  const latestDraft = useRef(draft);
  latestDraft.current = draft;

  // Shown again: reconcile behind the form. A reply that arrives after an edit is dropped.
  useOnReshow(() => {
    if (loading || dirty || saving) return;
    if (!saved) {
      setLoadAttempt((attempt) => attempt + 1);
      return;
    }
    const before = draft;
    void client.load().then((settings) => {
      if (latestDraft.current !== before) return;
      setConflict(false);
      setSaved(settings);
      setDraft(toDraft(settings));
      setError("");
    }).catch((cause: unknown) => {
      if (latestDraft.current === before) setError(formatDaemonError(cause, "Could not load routing rules."));
    });
  });

  function edit(id: string, patch: Partial<DraftRule>) {
    setDraft((rules) => rules.map((rule) => rule.id === id ? { ...rule, ...patch } : rule));
    setNotice("");
  }

  function addRule() {
    setDraft((rules) => {
      const pro = saved?.toggles.auto_routing_rules.filter(isProRule) ?? [];
      const ids = new Set([...rules, ...pro].map(rule => rule.id));
      let index = 1;
      while (ids.has(`custom-${index}`)) index += 1;
      return [...rules, {
        id: `custom-${index}`, label: "Custom rule", tier: "standard", model: "auto",
        effort: "medium", keywords: "", enabled: true,
      }];
    });
    setNotice("");
  }

  async function save(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!saved || !dirty || saving) return;
    setSaving(true);
    setError("");
    setNotice("");
    try {
      const rules = draft.map(({ keywords, ...rule }) => ({
        ...rule, label: rule.label.trim(),
        match_keywords: keywords.split("\n").map((keyword) => keyword.trim()).filter(Boolean),
      }));
      // PATCH replaces the whole list, including Pro rules hidden from this editor.
      const current = (await client.load()).toggles.auto_routing_rules;
      if (JSON.stringify(current) !== JSON.stringify(saved.toggles.auto_routing_rules)) {
        setConflict(true);
        setError("Routing rules changed elsewhere. Copy any edits you want to keep before reloading.");
        return;
      }
      const settings = await client.save([...rules, ...current.filter(isProRule)]);
      setConflict(false);
      setSaved(settings);
      setDraft(toDraft(settings));
      setNotice("Routing rules saved.");
    } catch (cause) {
      setError(formatDaemonError(cause, "Could not save routing rules."));
    } finally {
      setSaving(false);
    }
  }

  if (loading) return <p className="fw-inline-msg" role="status">Loading routing rules…</p>;
  if (!saved) return (
    <div className="auto-task-routing stack">
      <p className="fw-inline-msg is-error" role="alert">{error}</p>
      <div className="fw-settings-actions">
        <button type="button" className="btn" onClick={() => setLoadAttempt((attempt) => attempt + 1)}>Retry</button>
      </div>
    </div>
  );

  return (
    <form className="auto-task-routing stack" onSubmit={save}>
      <p className="auto-task-routing-intro">Auto uses Standard for unmatched tasks. Complex rules take priority when a task matches more than one tier.</p>
      {draft.map((rule) => {
        const builtIn = taskTiers.some((tier) => rule.id === tier);
        return (
          <fieldset key={rule.id} className="auto-task-routing-rule" disabled={saving}>
            <legend>{builtIn ? tierLabel[rule.tier] : rule.label || "Custom rule"}</legend>
            <label>Label <input required value={rule.label} onChange={(event) => edit(rule.id, { label: event.target.value })} /></label>
            {!builtIn && (
              <label>Tier
                <select value={rule.tier} onChange={(event) => {
                  const tier = event.target.value as TaskTier;
                  const efforts = effortsByTier[tier];
                  edit(rule.id, { tier, model: "auto", effort: efforts[efforts.length - 1] });
                }}>
                  {taskTiers.map((tier) => <option key={tier} value={tier}>{tierLabel[tier]}</option>)}
                </select>
              </label>
            )}
            <label>Model
              <select value={rule.model} onChange={(event) => edit(rule.id, { model: event.target.value })}>
                {saved.auto_routing_models[rule.tier].map((model) => (
                  <option key={model} value={model}>{model === "auto" ? "Auto (eligible provider)" : model}</option>
                ))}
              </select>
            </label>
            <label>Effort
              <select value={rule.effort} onChange={(event) => edit(rule.id, { effort: event.target.value as Effort })}>
                {effortsByTier[rule.tier].map((effort) => <option key={effort} value={effort}>{effort}</option>)}
              </select>
            </label>
            <label className="auto-task-routing-keywords">Keywords (one per line)
              <textarea rows={3} required={rule.id !== "standard"} value={rule.keywords}
                onChange={(event) => edit(rule.id, { keywords: event.target.value })} />
            </label>
            <label className="auto-task-routing-enabled">
              <input className="fw-toggle" type="checkbox" checked={rule.enabled} onChange={(event) => edit(rule.id, { enabled: event.target.checked })} />
              Enabled
            </label>
            {!builtIn && (
              <button type="button" className="btn fw-btn-danger auto-task-routing-delete" aria-label={`Delete ${rule.label} rule`} onClick={() => {
                setDraft((rules) => rules.filter((item) => item.id !== rule.id));
                setNotice("");
              }}>Delete rule</button>
            )}
          </fieldset>
        );
      })}
      <div className="fw-settings-actions auto-task-routing-actions">
        <button type="button" className="btn fw-settings-actions-lead" disabled={saving} onClick={addRule}>+ Add Custom Rule</button>
        {conflict && (
          <button type="button" className="btn" disabled={saving} onClick={() => setLoadAttempt(n => n + 1)}>
            Discard draft and reload
          </button>
        )}
        <button type="submit" className="btn primary" disabled={!dirty || saving}>{saving ? "Saving…" : "Save routing rules"}</button>
      </div>
      {error && <p className="fw-inline-msg is-error" role="alert">{error}</p>}
      {notice && <p className="fw-inline-msg is-ok" role="status">{notice}</p>}
    </form>
  );
}
