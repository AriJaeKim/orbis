import { useReducer, useState, type Dispatch } from "react";

import "./settingsShell.css";
import {
  DEFAULT_VIEW,
  SAMPLE_MODES,
  SAMPLE_SETTINGS,
  SAMPLE_VALUES,
  createInitialState,
  getValue,
  groupSettings,
  maxColumnsFor,
  pendingChanges,
  pendingLabel,
  settingsShellReducer,
  visibleModes,
  type ModeValues,
  type SettingValue,
  type SettingsShellAction,
  type SettingsShellState,
  type SettingsView,
  type ShellMode,
  type ShellSetting,
} from "./settingsShellModel";

export interface WideSettingsShellProps {
  modes?: readonly ShellMode[];
  settings?: readonly ShellSetting[];
  initialValues?: ModeValues;
  initialView?: SettingsView;
  /** Called with the applied values when the user presses Apply. */
  onApply?: (values: ModeValues) => void;
}

export interface WideSettingsShellViewProps {
  state: SettingsShellState;
  dispatch: Dispatch<SettingsShellAction>;
  modes: readonly ShellMode[];
  settings: readonly ShellSetting[];
  onApply: () => void;
}

const VIEW_LABEL: Record<SettingsView, string> = { comparison: "Mode Comparison", focus: "Single mode" };

function Cell({ setting, mode, value, changed, dispatch }: { setting: ShellSetting; mode: ShellMode; value: SettingValue | undefined; changed: boolean; dispatch: Dispatch<SettingsShellAction> }) {
  const label = `${setting.label} — ${mode.label}`;
  const set = (next: SettingValue) => dispatch({ type: "set", mode: mode.id, setting: setting.id, value: next });
  return (
    <td className={changed ? "ws-cell ws-cell-changed" : "ws-cell"}>
      {setting.kind === "toggle" ? (
        <input type="checkbox" aria-label={label} checked={value === true} onChange={(e) => set(e.target.checked)} />
      ) : (
        <select aria-label={label} value={typeof value === "string" ? value : ""} onChange={(e) => set(e.target.value)}>
          {(setting.options ?? []).map((o) => <option key={o} value={o}>{o}</option>)}
        </select>
      )}
    </td>
  );
}

/** Pending Changes / Apply / Discard: renders nothing at all while the draft matches the baseline. */
export function PendingChangesBar({ dirty, count, onApply, onDiscard }: { dirty: boolean; count: number; onApply: () => void; onDiscard: () => void }) {
  if (!dirty) return null;
  return (
    <div className="ws-bar" role="region" aria-label="Pending changes">
      <span className="ws-bar-text" role="status">{pendingLabel(count)}</span>
      <button type="button" className="ws-btn" onClick={onDiscard}>Discard</button>
      <button type="button" className="ws-btn ws-primary" onClick={onApply}>Apply</button>
    </div>
  );
}

/** Pure view: all state arrives via props so it can be rendered and tested without a DOM. */
export function WideSettingsShellView({ state, dispatch, modes, settings, onApply }: WideSettingsShellViewProps) {
  const groups = groupSettings(settings);
  const shown = visibleModes(state, modes);
  const changes = pendingChanges(state);
  const changedKeys = new Set(changes.map((c) => `${c.mode}\u0000${c.setting}`));
  return (
    <section className="ws-root" aria-label="Settings">
      <header className="ws-header">
        <h2 className="ws-title">Settings</h2>
        <div className="ws-views" role="group" aria-label="Settings view">
          {(Object.keys(VIEW_LABEL) as SettingsView[]).map((v) => (
            <button key={v} type="button" className="ws-btn" aria-pressed={state.view === v} onClick={() => dispatch({ type: "setView", view: v })}>{VIEW_LABEL[v]}</button>
          ))}
        </div>
        {state.view === "focus" && (
          <label className="ws-focus">
            <span>Mode</span>
            <select value={state.focusMode} onChange={(e) => dispatch({ type: "setFocusMode", mode: e.target.value })}>
              {modes.map((m) => <option key={m.id} value={m.id}>{m.label}</option>)}
            </select>
          </label>
        )}
      </header>
      <div className="ws-grid" data-max-columns={maxColumnsFor(groups.length)}>
        {groups.map(({ group, settings: rows }) => (
          <article className="ws-card" key={group}>
            <h3 className="ws-card-title">{group}</h3>
            <table className="ws-table">
              <thead>
                <tr>
                  <th scope="col" className="ws-setting-head">Setting</th>
                  {shown.map((m) => <th scope="col" key={m.id} title={m.summary}>{m.label}</th>)}
                </tr>
              </thead>
              <tbody>
                {rows.map((s) => (
                  <tr key={s.id}>
                    <th scope="row" className="ws-setting">{s.label}{s.hint ? <span className="ws-hint">{s.hint}</span> : null}</th>
                    {shown.map((m) => (
                      <Cell key={m.id} setting={s} mode={m} value={getValue(state.draft, m.id, s.id)} changed={changedKeys.has(`${m.id}\u0000${s.id}`)} dispatch={dispatch} />
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          </article>
        ))}
      </div>
      <PendingChangesBar dirty={changes.length > 0} count={changes.length} onApply={onApply} onDiscard={() => dispatch({ type: "discard" })} />
    </section>
  );
}

export function WideSettingsShell({ modes = SAMPLE_MODES, settings = SAMPLE_SETTINGS, initialValues = SAMPLE_VALUES, initialView = DEFAULT_VIEW, onApply }: WideSettingsShellProps) {
  const [state, dispatch] = useReducer(settingsShellReducer, undefined, () => createInitialState(initialValues, modes, initialView));
  const [applied, setApplied] = useState<ModeValues | null>(null);
  const apply = () => {
    onApply?.(state.draft);
    setApplied(state.draft);
    dispatch({ type: "apply" });
  };
  return (
    <>
      <WideSettingsShellView state={state} dispatch={dispatch} modes={modes} settings={settings} onApply={apply} />
      {applied && <span className="ws-sr" role="status">Settings applied</span>}
    </>
  );
}
