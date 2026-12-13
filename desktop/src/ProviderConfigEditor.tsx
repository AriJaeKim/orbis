// Provider config editor: draft BYOK / BYO-sub / local provider entries, validate them as providers.rs would, and
// copy a redacted config.json snippet. Keys are entered by environment variable name only; a pasted raw key is
// discarded before it is stored and an alert says so. Nothing is written to disk from here.

import { useId, useMemo, useReducer, useState, type ReactNode } from "react";
import {
  BURN_POLICY_LABEL, EDITOR_AUTH_LABEL, EDITOR_AUTH_MODES, EDITOR_BURN_POLICIES, EDITOR_PROTOCOLS, EDITOR_PROTOCOL_LABEL,
  FIELD_LABEL, editorReducer, rejectionKey, validateConfig,
  type DraftError, type DraftField, type EditorAction, type EditorState, type ProviderDraft,
} from "./providerConfig";

export interface ProviderConfigEditorProps {
  /// Starting drafts (tests and demos); the editor starts empty otherwise.
  initialDrafts?: ProviderDraft[];
}

type CopyState = "idle" | "copied" | "failed";

export function ProviderConfigEditor({ initialDrafts = [] }: ProviderConfigEditorProps) {
  const [state, dispatch] = useReducer(editorReducer, { drafts: initialDrafts, rejected: [] });
  const [copy, setCopy] = useState<CopyState>("idle");
  const validation = useMemo(() => validateConfig(state.drafts), [state.drafts]);
  const onCopy = async () => {
    if (validation.preview === null) return;
    try {
      await navigator.clipboard.writeText(validation.preview);
      setCopy("copied");
    } catch {
      setCopy("failed");
    }
  };
  return (
    <ProviderConfigEditorView
      state={state}
      dispatch={(a) => { setCopy("idle"); dispatch(a); }}
      validation={validation}
      copy={copy}
      onCopy={onCopy}
    />
  );
}

export interface ProviderConfigEditorViewProps {
  state: EditorState;
  dispatch: (action: EditorAction) => void;
  validation: ReturnType<typeof validateConfig>;
  copy?: CopyState;
  onCopy?: () => void;
}

/// Stateless view, so static markup is testable without a DOM.
export function ProviderConfigEditorView({ state, dispatch, validation, copy = "idle", onCopy }: ProviderConfigEditorViewProps) {
  const base = useId();
  const headingId = `${base}-heading`;
  const previewId = `${base}-preview`;
  const { drafts, rejected } = state;
  return (
    <section className="config-editor" aria-labelledby={headingId}>
      <div className="card-head">
        <div>
          <h2 id={headingId}>Provider config editor</h2>
          <p className="muted small">
            Draft provider entries and copy the config.json snippet. Keys are referenced by environment variable name
            only; set the key itself in your environment. Nothing is saved from this window.
          </p>
        </div>
        <button type="button" className="btn" onClick={() => dispatch({ type: "add" })}>Add provider</button>
      </div>
      {rejected.length > 0 && (
        <div className="banner error" role="alert" aria-live="assertive">
          <strong>Raw secret rejected.</strong> A pasted value looked like an API key or token, so it was discarded and
          not stored. Enter the environment variable name that holds the key (for example PROVIDER_API_KEY).
          <ul className="errors">
            {rejected.map((k) => {
              const [i, field] = k.split(":") as [string, DraftField];
              return <li key={k}>Provider {Number(i) + 1}: {FIELD_LABEL[field]}</li>;
            })}
          </ul>
          <button type="button" className="btn" onClick={() => dispatch({ type: "dismiss" })}>Dismiss</button>
        </div>
      )}
      {drafts.length === 0 && <p className="muted small">No draft providers. Use Add provider to start one.</p>}
      {drafts.map((d, i) => (
        <DraftRow
          key={i}
          base={`${base}-p${i}`}
          index={i}
          draft={d}
          errors={validation.results[i]?.errors ?? []}
          rejected={rejected}
          dispatch={dispatch}
        />
      ))}
      {drafts.length > 0 && (
        <div className="config-preview">
          <h3 id={`${previewId}-label`}>config.json preview (draft only, not applied)</h3>
          {validation.preview !== null ? (
            <>
              <pre id={previewId} aria-labelledby={`${previewId}-label`} tabIndex={0} className="preview-code">{validation.preview}</pre>
              <button type="button" className="btn" onClick={onCopy} disabled={!onCopy}>Copy snippet</button>
              <span role="status" aria-live="polite" className="muted small">
                {copy === "copied" ? " Copied." : copy === "failed" ? " Copy failed; select the text and copy it manually." : ""}
              </span>
            </>
          ) : (
            <p className="muted small" role="status" aria-live="polite">
              {validation.errorCount > 0
                ? `No preview while ${validation.errorCount} problem${validation.errorCount === 1 ? " remains" : "s remain"}. Fix the highlighted fields to see the snippet.`
                : "Preview withheld by the secret and path guard."}
            </p>
          )}
        </div>
      )}
    </section>
  );
}

function DraftRow(props: {
  base: string;
  index: number;
  draft: ProviderDraft;
  errors: DraftError[];
  rejected: string[];
  dispatch: (action: EditorAction) => void;
}) {
  const { base, index, draft, errors, rejected, dispatch } = props;
  const edit = (field: DraftField) => (e: { target: { value: string } }) => dispatch({ type: "edit", index, field, value: e.target.value });
  const fieldErrors = (field: DraftField) => errors.filter((e) => e.field === field);
  const a11y = (field: DraftField) => {
    const bad = fieldErrors(field).length > 0 || rejected.includes(rejectionKey(index, field));
    return {
      id: `${base}-${field}`,
      "aria-invalid": bad,
      "aria-describedby": bad ? `${base}-${field}-err` : `${base}-${field}-hint`,
    };
  };
  const text = (field: DraftField, hint: string, extra: { placeholder?: string; inputMode?: "decimal" } = {}) => (
    <Field base={base} field={field} hint={hint} errors={fieldErrors(field)} rejected={rejected.includes(rejectionKey(index, field))}>
      <input type="text" autoComplete="off" spellCheck={false} value={draft[field]} onChange={edit(field)} {...extra} {...a11y(field)} />
    </Field>
  );
  const choice = <T extends string>(field: DraftField, options: readonly T[], labels: Record<T, string>, hint: string) => (
    <Field base={base} field={field} hint={hint} errors={fieldErrors(field)} rejected={false}>
      <select value={draft[field]} onChange={edit(field)} {...a11y(field)}>
        {options.map((o) => <option key={o} value={o}>{labels[o]}</option>)}
      </select>
    </Field>
  );
  const name = draft.display_name.trim() || draft.id.trim() || `Provider ${index + 1}`;
  return (
    <fieldset className="card draft" data-draft={index} aria-invalid={errors.length > 0}>
      <legend>{name}</legend>
      <div className="draft-grid">
        {text("id", "Lowercase letters, digits, - or _.", { placeholder: "my-provider" })}
        {text("display_name", "Optional label shown on the card.")}
        {choice("auth_mode", EDITOR_AUTH_MODES, EDITOR_AUTH_LABEL, "Key from your environment, a subscription sign-in, or a local server.")}
        {choice("protocol", EDITOR_PROTOCOLS, EDITOR_PROTOCOL_LABEL, "The API shape the endpoint speaks.")}
        {text("api_key_env", "Environment variable name only, never the key itself.", { placeholder: "PROVIDER_API_KEY" })}
        {text("base_url", "Blank for the provider default; https:// for remote, loopback for local.", { placeholder: "http://127.0.0.1:1234/v1" })}
        {choice("burn_policy", EDITOR_BURN_POLICIES, BURN_POLICY_LABEL, "Which model to use when burning spare quota.")}
        {text("weekly_cap_pct", "Blank for no cap; above 0 and at most 100.", { inputMode: "decimal" })}
        {text("five_hour_cap_pct", "Blank for no cap; above 0 and at most 100.", { inputMode: "decimal" })}
      </div>
      <button type="button" className="btn" onClick={() => dispatch({ type: "remove", index })} aria-label={`Remove ${name}`}>
        Remove
      </button>
    </fieldset>
  );
}

function Field(props: { base: string; field: DraftField; hint: string; errors: DraftError[]; rejected: boolean; children: ReactNode }) {
  const { base, field, hint, errors, rejected, children } = props;
  const id = `${base}-${field}`;
  const bad = errors.length > 0 || rejected;
  return (
    <div className={`field${bad ? " field-error" : ""}`}>
      <label htmlFor={id}>{FIELD_LABEL[field]}</label>
      {children}
      {bad ? (
        <p id={`${id}-err`} className="field-msg small">
          {rejected && "Raw secret discarded. "}
          {errors.map((e) => e.message).join(" ")}
        </p>
      ) : (
        <p id={`${id}-hint`} className="muted small">{hint}</p>
      )}
    </div>
  );
}
