import { useMemo, useReducer, useState, type Dispatch, type FormEvent } from "react";

import "./preToolSettings.css";
import {
  cloneRules,
  createInitialState,
  evaluateDryRun,
  PRETOOL_ACTIONS,
  parseToolList,
  preToolSettingsReducer,
  reconcileToolsText,
  stateIsDirty,
  TIMEOUT_MAX_MS,
  TIMEOUT_MIN_MS,
  type PreToolAction,
  type PreToolRule,
  type PreToolSettingsAction,
  type PreToolSettingsState,
} from "./preToolSettingsModel";

/** The host's answer to an Apply: only `ok: true` makes the rules the saved baseline. */
export interface ApplyResult { ok: boolean; message: string }

export interface PreToolSettingsPanelProps {
  initialRules?: PreToolRule[];
  /** Called with the applied rules when the user presses Apply Changes. A returned promise is a host save: the
   *  rules count as saved only when it resolves `ok`, and its message is shown either way. */
  onApply?: (rules: PreToolRule[]) => void | Promise<ApplyResult>;
}

export interface PreToolSettingsViewProps {
  state: PreToolSettingsState;
  dispatch: Dispatch<PreToolSettingsAction>;
  dryTool: string;
  dryInput: string;
  onDryTool: (v: string) => void;
  onDryInput: (v: string) => void;
  onApply: () => void;
  /** A host save in flight, and the last host save result. */
  saving?: boolean;
  applyStatus?: ApplyResult | null;
}

const ACTION_LABEL: Record<PreToolAction, string> = { block: "Block", warn: "Warn", advisory: "Advisory", off: "Off" };

/** Dispatch a form action; clear the form only if the reducer accepted it (never wipe input on a validation error). */
function submitForm(e: FormEvent<HTMLFormElement>, state: PreToolSettingsState, dispatch: Dispatch<PreToolSettingsAction>, build: (get: (name: string) => string) => PreToolSettingsAction): void {
  e.preventDefault();
  const form = e.currentTarget;
  const get = (name: string) => (form.elements.namedItem(name) as HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement | null)?.value ?? "";
  const action = build(get);
  const accepted = preToolSettingsReducer(state, action).error === null;
  dispatch(action);
  if (accepted) form.reset();
}

/** Match-tools text input, controlled: local text is resynced whenever the rule changes underneath it (Discard/Reset). */
function MatchToolsField({ rule, dispatch }: { rule: PreToolRule; dispatch: Dispatch<PreToolSettingsAction> }) {
  const [text, setText] = useState(rule.matchTools.join(", "));
  const shown = reconcileToolsText(text, rule.matchTools);
  if (shown !== text) setText(shown);
  return (
    <label className="pt-field">
      <span>Match tools (comma separated, * = all)</span>
      <input type="text" value={shown}
        onChange={(e) => { setText(e.target.value); dispatch({ type: "setMatchTools", id: rule.id, tools: parseToolList(e.target.value) }); }}
        onBlur={() => setText(rule.matchTools.join(", "))} />
    </label>
  );
}

function Chips({ items, label, onRemove }: { items: string[]; label: string; onRemove: (i: number) => void }) {
  if (!items.length) return <p className="pt-empty">No {label} yet.</p>;
  return (
    <ul className="pt-chips" aria-label={label}>
      {items.map((p, i) => (
        <li className="pt-chip" key={`${p}-${i}`}>
          <code>{p}</code>
          <button type="button" className="pt-chip-x" aria-label={`Remove ${p}`} onClick={() => onRemove(i)}>×</button>
        </li>
      ))}
    </ul>
  );
}

function RuleDrawer({ rule, state, dispatch }: { rule: PreToolRule; state: PreToolSettingsState; dispatch: Dispatch<PreToolSettingsAction> }) {
  return (
    <div className="pt-drawer" id={`pt-drawer-${rule.id}`}>
      <div className="pt-row">
        <label className="pt-field">
          <span>Action</span>
          <select value={rule.action} onChange={(e) => dispatch({ type: "patch", id: rule.id, patch: { action: e.target.value as PreToolAction } })}>
            {PRETOOL_ACTIONS.map((a) => <option key={a} value={a}>{ACTION_LABEL[a]}</option>)}
          </select>
        </label>
        <label className="pt-field">
          <span>Timeout (ms)</span>
          <input type="number" min={TIMEOUT_MIN_MS} max={TIMEOUT_MAX_MS} value={rule.timeoutMs}
            onChange={(e) => dispatch({ type: "patch", id: rule.id, patch: { timeoutMs: Number(e.target.value) } })} />
        </label>
        <label className="pt-check">
          <input type="checkbox" checked={rule.failClosed} onChange={(e) => dispatch({ type: "patch", id: rule.id, patch: { failClosed: e.target.checked } })} />
          <span>Fail closed (block on error/timeout)</span>
        </label>
      </div>
      <MatchToolsField rule={rule} dispatch={dispatch} />
      <div className="pt-section">
        <h4>Patterns</h4>
        <p className="pt-hint">Substring by default; prefix <code>re:</code> for regex or <code>glob:</code> for glob.</p>
        <Chips items={rule.patterns} label="patterns" onRemove={(index) => dispatch({ type: "removePattern", id: rule.id, index })} />
        <form className="pt-inline" onSubmit={(e) => submitForm(e, state, dispatch, (get) => ({ type: "addPattern", id: rule.id, pattern: get("pattern") }))}>
          <input name="pattern" type="text" placeholder="Add pattern" aria-label={`Add pattern to ${rule.label}`} />
          <button type="submit" className="pt-btn">Add</button>
        </form>
      </div>
      <div className="pt-section">
        <h4>Protected paths</h4>
        <Chips items={rule.protectedPaths} label="paths" onRemove={(index) => dispatch({ type: "removePath", id: rule.id, index })} />
        <form className="pt-inline" onSubmit={(e) => submitForm(e, state, dispatch, (get) => ({ type: "addPath", id: rule.id, path: get("path") }))}>
          <input name="path" type="text" placeholder="Add path or glob" aria-label={`Add path to ${rule.label}`} />
          <button type="submit" className="pt-btn">Add</button>
        </form>
      </div>
      {!rule.builtin && (
        <button type="button" className="pt-btn pt-danger" onClick={() => dispatch({ type: "removeCustom", id: rule.id })}>Delete rule</button>
      )}
    </div>
  );
}

export function PreToolSettingsView({ state, dispatch, dryTool, dryInput, onDryTool, onDryInput, onApply, saving = false, applyStatus = null }: PreToolSettingsViewProps) {
  const dirty = stateIsDirty(state);
  const barMessage = saving ? "Saving…" : applyStatus && (!applyStatus.ok || !dirty) ? applyStatus.message : dirty ? "Unsaved changes" : "No changes";
  const dry = useMemo(() => (dryInput.trim() ? evaluateDryRun(state.draft, dryTool, dryInput) : null), [state.draft, dryTool, dryInput]);
  return (
    <section className="pt-root" aria-label="Pre-Tool Hooks & Guardrails">
      <header className="pt-header">
        <h2 className="pt-title">Pre-Tool Hooks &amp; Guardrails</h2>
        <p className="pt-subtitle">Edit what runs before every tool call. Changes take effect only after Apply.</p>
        <button type="button" className="pt-btn" onClick={() => dispatch({ type: "resetDefaults" })}>Reset Defaults</button>
      </header>

      {state.error && <p className="pt-error" role="alert">{state.error}</p>}

      <ul className="pt-rules">
        {state.draft.map((r) => {
          const open = state.expandedId === r.id;
          return (
            <li key={r.id} className={`pt-rule${r.enabled ? "" : " pt-rule-off"}`} data-rule={r.id}>
              <div className="pt-rule-head">
                <label className="pt-check">
                  <input type="checkbox" checked={r.enabled} aria-label={`Enable ${r.label}`} onChange={(e) => dispatch({ type: "patch", id: r.id, patch: { enabled: e.target.checked } })} />
                </label>
                <div className="pt-rule-text">
                  <strong>{r.label}</strong>{!r.builtin && <span className="pt-tag">custom</span>}
                  <span className="pt-desc">{r.description}</span>
                </div>
                <span className={`pt-pill pt-pill-${r.action}`}>{ACTION_LABEL[r.action]}</span>
                <button type="button" className="pt-btn" aria-expanded={open} aria-controls={`pt-drawer-${r.id}`} onClick={() => dispatch({ type: "toggleExpand", id: r.id })}>
                  {open ? "Close" : "Edit"}
                </button>
              </div>
              {open && <RuleDrawer rule={r} state={state} dispatch={dispatch} />}
            </li>
          );
        })}
      </ul>

      <form className="pt-card" onSubmit={(e) => submitForm(e, state, dispatch, (get) => ({
        type: "addCustom",
        draft: { label: get("label"), action: get("action") as PreToolAction, matchTools: get("tools"), patterns: get("patterns") },
      }))}>
        <h3>+ Add Custom Pre-Tool Rule</h3>
        <div className="pt-row">
          <label className="pt-field"><span>Name</span><input name="label" type="text" /></label>
          <label className="pt-field"><span>Action</span>
            <select name="action" defaultValue="warn">{PRETOOL_ACTIONS.filter((a) => a !== "off").map((a) => <option key={a} value={a}>{ACTION_LABEL[a]}</option>)}</select>
          </label>
          <label className="pt-field"><span>Tools</span><input name="tools" type="text" placeholder="Bash, Write (blank = all)" /></label>
        </div>
        <label className="pt-field"><span>Patterns (one per line)</span><textarea name="patterns" rows={3} /></label>
        <button type="submit" className="pt-btn pt-primary">Add rule</button>
      </form>

      <div className="pt-card" aria-label="Dry-run test">
        <h3>Dry-Run Test</h3>
        <div className="pt-row">
          <label className="pt-field"><span>Tool</span><input type="text" value={dryTool} onChange={(e) => onDryTool(e.target.value)} /></label>
        </div>
        <label className="pt-field"><span>Sample command or path</span><textarea rows={2} value={dryInput} onChange={(e) => onDryInput(e.target.value)} /></label>
        <div className="pt-result" role="status">
          {!dry && <span className="pt-hint">Enter a sample to test against your edited rules.</span>}
          {dry && <span className={`pt-pill pt-pill-${dry.verdict === "allow" ? "off" : dry.verdict}`}>Verdict: {dry.verdict}</span>}
          {dry?.hits.map((h, i) => (
            <p key={i} className="pt-hit">{h.label} ({h.action}, {h.kind}): <code>{h.pattern}</code></p>
          ))}
        </div>
      </div>

      <div className="pt-bar" role="group" aria-label="Apply changes">
        <span className={`pt-bar-msg${!saving && applyStatus?.ok === false ? " pt-bar-bad" : ""}`} role="status">{barMessage}</span>
        <button type="button" className="pt-btn" disabled={!dirty || saving} onClick={() => dispatch({ type: "discard" })}>Discard</button>
        <button type="button" className="pt-btn pt-primary" disabled={!dirty || saving} onClick={onApply}>Apply Changes</button>
      </div>
    </section>
  );
}

export function PreToolSettingsPanel({ initialRules, onApply }: PreToolSettingsPanelProps) {
  const [state, dispatch] = useReducer(preToolSettingsReducer, initialRules, createInitialState);
  const [dryTool, setDryTool] = useState("Bash");
  const [dryInput, setDryInput] = useState("");
  const [save, setSave] = useState<{ saving: boolean; status: ApplyResult | null }>({ saving: false, status: null });
  const apply = () => {
    const rules = cloneRules(state.draft);
    const pending = onApply?.(rules);
    if (!pending) return dispatch({ type: "apply" });
    setSave({ saving: true, status: null });
    void pending.catch((): ApplyResult => ({ ok: false, message: "The save failed. Changes are not saved." })).then((status) => {
      if (status.ok) dispatch({ type: "applied", rules });
      setSave({ saving: false, status });
    });
  };
  return (
    <PreToolSettingsView
      state={state} dispatch={dispatch} dryTool={dryTool} dryInput={dryInput}
      onDryTool={setDryTool} onDryInput={setDryInput} onApply={apply} saving={save.saving} applyStatus={save.status}
    />
  );
}
