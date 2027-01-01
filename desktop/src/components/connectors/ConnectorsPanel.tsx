import { useMemo, useReducer, useState, type Dispatch, type FormEvent } from "react";

import "./connectors.css";
import {
  buildPreviewEnvelope,
  cloneConnectors,
  CONNECTOR_PROVIDERS,
  connectorsReducer,
  countEnabledConnectors,
  createInitialState,
  filterConnectorsByKind,
  loadConnectorsConfig,
  PROVIDER_BY_ID,
  saveConnectorsConfig,
  stateIsDirty,
  type ConnectorConfig,
  type ConnectorFilter,
  type ConnectorKind,
  type ConnectorProviderId,
  type ConnectorsAction,
  type ConnectorsState,
  type StorageLike,
} from "./connectorsModel";

export interface ConnectorsPanelProps {
  initialConnectors?: ConnectorConfig[];
  storage?: StorageLike | null;
  /** Called with sanitized, secret-free connector configs when the user presses Apply Changes. A returned promise
   *  is a host save: the changes count as saved only when it resolves `ok`, and its message is shown either way. */
  onApply?: (connectors: ConnectorConfig[]) => void | Promise<{ ok: boolean; message: string }>;
  /** Optional host-delegated dry-run test callback (UI never opens outbound sockets). */
  onTestConnector?: (
    connector: ConnectorConfig,
  ) => Promise<{ ok: boolean; message: string }> | { ok: boolean; message: string };
}

export interface ConnectorsViewProps {
  state: ConnectorsState;
  dispatch: Dispatch<ConnectorsAction>;
  samplePayload: string;
  onSamplePayload: (value: string) => void;
  onApply: () => void;
  testStatusById?: Readonly<Record<string, { ok: boolean; message: string }>>;
  onTestConnector?: (connector: ConnectorConfig) => void;
  /** A host save in flight, and the last host save result. */
  saving?: boolean;
  applyStatus?: { ok: boolean; message: string } | null;
}

const KIND_LABEL: Record<ConnectorKind, string> = {
  notification_sink: "Notification Sink",
  work_tracker: "Work Tracker",
};

const FILTER_OPTIONS: ReadonlyArray<{ id: ConnectorFilter; label: string }> = [
  { id: "all", label: "All" },
  { id: "notification_sink", label: "Notification Sinks" },
  { id: "work_tracker", label: "Work Trackers" },
];

function submitAddForm(
  e: FormEvent<HTMLFormElement>,
  state: ConnectorsState,
  dispatch: Dispatch<ConnectorsAction>,
): void {
  e.preventDefault();
  const form = e.currentTarget;
  const get = (name: string) =>
    (form.elements.namedItem(name) as HTMLInputElement | HTMLSelectElement | null)?.value ?? "";
  const action: ConnectorsAction = {
    type: "addCustom",
    draft: {
      providerId: get("providerId") as ConnectorProviderId,
      label: get("label"),
      credentialEnv: get("credentialEnv"),
      target: get("target"),
      endpointUrl: get("endpointUrl"),
    },
  };
  const accepted = connectorsReducer(state, action).error === null;
  dispatch(action);
  if (accepted) form.reset();
}

function ConnectorDrawer({
  connector,
  dispatch,
  samplePayload,
  testStatus,
  onTestConnector,
}: {
  connector: ConnectorConfig;
  dispatch: Dispatch<ConnectorsAction>;
  samplePayload: string;
  testStatus?: { ok: boolean; message: string };
  onTestConnector?: (connector: ConnectorConfig) => void;
}) {
  const spec = PROVIDER_BY_ID[connector.providerId];
  const [envDraft, setEnvDraft] = useState(connector.credentialEnv);
  const [urlDraft, setUrlDraft] = useState(connector.endpointUrl);
  const [labelDraft, setLabelDraft] = useState(connector.label);
  const [targetDraft, setTargetDraft] = useState(connector.target);

  // A saved change to any field replaces all four drafts.
  const [synced, setSynced] = useState(connector);
  if (
    synced.label !== connector.label ||
    synced.credentialEnv !== connector.credentialEnv ||
    synced.target !== connector.target ||
    synced.endpointUrl !== connector.endpointUrl
  ) {
    setSynced(connector);
    setLabelDraft(connector.label);
    setEnvDraft(connector.credentialEnv);
    setTargetDraft(connector.target);
    setUrlDraft(connector.endpointUrl);
  }

  const preview = useMemo(
    () => (samplePayload.trim() ? buildPreviewEnvelope(connector, samplePayload) : null),
    [connector, samplePayload],
  );

  return (
    <div className="cn-drawer" id={`cn-drawer-${connector.id}`}>
      <div className="cn-row">
        <label className="cn-field">
          <span>Display Label</span>
          <input
            type="text"
            value={labelDraft}
            onChange={(e) => setLabelDraft(e.target.value)}
            onBlur={() =>
              dispatch({ type: "patch", id: connector.id, patch: { label: labelDraft } })
            }
            aria-label={`Label for ${connector.label}`}
          />
        </label>
        <label className="cn-field">
          <span>Credential Env Var Name (never a raw secret)</span>
          <input
            type="text"
            value={envDraft}
            placeholder={spec.suggestedEnvVar}
            autoComplete="off"
            spellCheck={false}
            onChange={(e) => setEnvDraft(e.target.value)}
            onBlur={() =>
              dispatch({ type: "patch", id: connector.id, patch: { credentialEnv: envDraft } })
            }
            aria-label={`Credential env var for ${connector.label}`}
          />
        </label>
      </div>

      <div className="cn-row">
        <label className="cn-field">
          <span>{spec.targetLabel}</span>
          <input
            type="text"
            value={targetDraft}
            placeholder={spec.targetPlaceholder}
            onChange={(e) => setTargetDraft(e.target.value)}
            onBlur={() =>
              dispatch({ type: "patch", id: connector.id, patch: { target: targetDraft } })
            }
            aria-label={`${spec.targetLabel} for ${connector.label}`}
          />
        </label>
        {spec.supportsEndpointUrl && (
          <label className="cn-field">
            <span>Endpoint URL (HTTPS or localhost, no ? or #)</span>
            <input
              type="text"
              value={urlDraft}
              placeholder={spec.endpointPlaceholder}
              autoComplete="off"
              spellCheck={false}
              onChange={(e) => setUrlDraft(e.target.value)}
              onBlur={() =>
                dispatch({ type: "patch", id: connector.id, patch: { endpointUrl: urlDraft } })
              }
              aria-label={`Endpoint URL for ${connector.label}`}
            />
          </label>
        )}
      </div>

      <div className="cn-guards">
        <label className="cn-check">
          <input
            type="checkbox"
            checked={connector.requireHumanApproval}
            onChange={(e) =>
              dispatch({
                type: "patch",
                id: connector.id,
                patch: { requireHumanApproval: e.target.checked },
              })
            }
          />
          <span>Require human approval before dispatch or sync</span>
        </label>
        <label className="cn-check cn-check-locked">
          <input
            type="checkbox"
            checked={true}
            disabled
            aria-label={`Redact payloads locked on for ${connector.label}`}
          />
          <span>Redact payloads before egress (locked ON)</span>
        </label>
      </div>

      <div className="cn-drawer-actions">
        <button
          type="button"
          className="cn-btn"
          onClick={() =>
            dispatch({
              type: "patch",
              id: connector.id,
              patch: {
                label: labelDraft,
                credentialEnv: envDraft,
                target: targetDraft,
                endpointUrl: urlDraft,
              },
            })
          }
        >
          Validate Fields
        </button>
        {onTestConnector && (
          <button
            type="button"
            className="cn-btn"
            disabled={!connector.enabled}
            onClick={() => onTestConnector(connector)}
          >
            Test via Host
          </button>
        )}
        {!connector.builtin && (
          <button
            type="button"
            className="cn-btn cn-danger"
            onClick={() => dispatch({ type: "removeCustom", id: connector.id })}
          >
            Delete Connector
          </button>
        )}
      </div>

      {testStatus && (
        <p className={`cn-test-status ${testStatus.ok ? "cn-ok" : "cn-bad"}`} role="status">
          {testStatus.message}
        </p>
      )}

      {preview && (
        <div className="cn-preview" aria-label="Redacted envelope preview">
          <span className="cn-hint">
            Redacted preview ({preview.redactedCount} secret{preview.redactedCount === 1 ? "" : "s"} scrubbed):
          </span>
          <code className="cn-preview-code">{preview.previewSummary}</code>
        </div>
      )}
    </div>
  );
}

export function ConnectorsView({
  state,
  dispatch,
  samplePayload,
  onSamplePayload,
  onApply,
  testStatusById,
  onTestConnector,
  saving = false,
  applyStatus = null,
}: ConnectorsViewProps) {
  const dirty = stateIsDirty(state);
  const failed = !saving && applyStatus?.ok === false;
  const barMessage = saving ? "Saving…" : applyStatus && (failed || !dirty) ? applyStatus.message : dirty ? "Unsaved changes" : "No changes";
  const enabledCount = countEnabledConnectors(state.draft);
  const visible = useMemo(
    () => filterConnectorsByKind(state.draft, state.filter),
    [state.draft, state.filter],
  );

  return (
    <section className="cn-root" aria-label="External Connectors">
      <header className="cn-header">
        <h2 className="cn-title">External Connectors</h2>
        <button
          type="button"
          className="cn-btn"
          onClick={() => dispatch({ type: "resetDefaults" })}
        >
          Reset Defaults
        </button>
        <p className="cn-subtitle">
          Provider-agnostic notification sinks and work tracker sources. Disabled by default,
          env-var names only, human approval gated, and payload redaction locked ON.
        </p>
      </header>

      <div className="cn-invariants" role="region" aria-label="Connector safety invariants">
        <span className="cn-badge cn-badge-info">
          {enabledCount} / {state.draft.length} enabled
        </span>
        <span className="cn-badge cn-badge-ok">Redact payloads: Locked ON</span>
        <span className="cn-badge cn-badge-muted">Credentials: Env var names only</span>
      </div>

      <div className="cn-filters" role="tablist" aria-label="Filter connectors by category">
        {FILTER_OPTIONS.map((opt) => {
          const active = state.filter === opt.id;
          const count = filterConnectorsByKind(state.draft, opt.id).length;
          return (
            <button
              key={opt.id}
              type="button"
              role="tab"
              aria-selected={active}
              className={`cn-tab${active ? " cn-tab-active" : ""}`}
              onClick={() => dispatch({ type: "setFilter", filter: opt.id })}
            >
              {opt.label} ({count})
            </button>
          );
        })}
      </div>

      {state.error && (
        <p className="cn-error" role="alert">
          {state.error}
        </p>
      )}

      <ul className="cn-list">
        {visible.map((c) => {
          const spec = PROVIDER_BY_ID[c.providerId];
          const open = state.expandedId === c.id;
          return (
            <li
              key={c.id}
              className={`cn-item${c.enabled ? "" : " cn-item-off"}`}
              data-connector={c.id}
              data-provider={c.providerId}
            >
              <div className="cn-item-head">
                <label className="cn-check">
                  <input
                    type="checkbox"
                    checked={c.enabled}
                    aria-label={`Enable ${c.label}`}
                    onChange={(e) =>
                      dispatch({
                        type: "patch",
                        id: c.id,
                        patch: { enabled: e.target.checked },
                      })
                    }
                  />
                </label>
                <div className="cn-item-text">
                  <div className="cn-item-title-row">
                    <strong>{c.label}</strong>
                    <span className="cn-tag">{spec.name}</span>
                    {!c.builtin && <span className="cn-tag cn-tag-custom">custom</span>}
                  </div>
                  <span className="cn-desc">{spec.description}</span>
                  <span className="cn-meta">
                    Env: <code>{c.credentialEnv || "not configured"}</code>
                    {c.target ? ` · ${spec.targetLabel}: ${c.target}` : ""}
                  </span>
                </div>
                <span className={`cn-pill cn-pill-${c.kind}`}>{KIND_LABEL[c.kind]}</span>
                {c.requireHumanApproval && (
                  <span className="cn-pill cn-pill-approval">Human Approval</span>
                )}
                <button
                  type="button"
                  className="cn-btn"
                  aria-expanded={open}
                  aria-controls={`cn-drawer-${c.id}`}
                  onClick={() => dispatch({ type: "toggleExpand", id: c.id })}
                >
                  {open ? "Close" : "Configure"}
                </button>
              </div>
              {open && (
                <ConnectorDrawer
                  connector={c}
                  dispatch={dispatch}
                  samplePayload={samplePayload}
                  testStatus={testStatusById?.[c.id]}
                  onTestConnector={onTestConnector}
                />
              )}
            </li>
          );
        })}
      </ul>

      <form
        className="cn-card cn-add-form"
        onSubmit={(e) => submitAddForm(e, state, dispatch)}
        aria-label="Add Custom Connector"
      >
        <h3>+ Add Connector Instance</h3>
        <p className="cn-hint">
          New connectors always start disabled with human approval enabled and payload redaction locked ON.
        </p>
        <div className="cn-row">
          <label className="cn-field">
            <span>Provider</span>
            <select name="providerId" defaultValue="slack">
              {CONNECTOR_PROVIDERS.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name} ({KIND_LABEL[p.kind]})
                </option>
              ))}
            </select>
          </label>
          <label className="cn-field">
            <span>Display Label</span>
            <input name="label" type="text" placeholder="e.g. Release Alerts" />
          </label>
          <label className="cn-field">
            <span>Credential Env Var Name</span>
            <input
              name="credentialEnv"
              type="text"
              placeholder="FW_RELEASE_SLACK_ENV"
              autoComplete="off"
              spellCheck={false}
            />
          </label>
        </div>
        <div className="cn-row">
          <label className="cn-field">
            <span>Target (Channel / Project / Repo)</span>
            <input name="target" type="text" placeholder="#releases or org/repo" />
          </label>
          <label className="cn-field">
            <span>Endpoint URL (optional, HTTPS or localhost)</span>
            <input
              name="endpointUrl"
              type="text"
              placeholder="http://127.0.0.1:8787/hook"
              autoComplete="off"
              spellCheck={false}
            />
          </label>
        </div>
        <button type="submit" className="cn-btn">
          Add Connector
        </button>
      </form>

      <div className="cn-card" aria-label="Redaction Dry-Run Preview">
        <h3>Redaction Preview</h3>
        <p className="cn-hint">
          Paste a sample message to verify secret scrubbing before any connector dispatches.
        </p>
        <label className="cn-field">
          <span>Sample payload</span>
          <textarea
            rows={2}
            value={samplePayload}
            onChange={(e) => onSamplePayload(e.target.value)}
            placeholder="Deploy status update..."
          />
        </label>
      </div>

      <footer className="cn-bar">
        <span className={`cn-bar-msg${failed ? " cn-bad" : ""}`} role="status">{barMessage}</span>
        <button
          type="button"
          className="cn-btn"
          disabled={!dirty || saving}
          onClick={() => dispatch({ type: "discard" })}
        >
          Discard
        </button>
        <button
          type="button"
          className="cn-btn cn-primary"
          disabled={!dirty || saving}
          onClick={onApply}
        >
          Apply Changes
        </button>
      </footer>
    </section>
  );
}

export function ConnectorsPanel({
  initialConnectors,
  storage,
  onApply,
  onTestConnector,
}: ConnectorsPanelProps) {
  const [state, dispatch] = useReducer(
    connectorsReducer,
    initialConnectors,
    (seed) => createInitialState(seed ?? loadConnectorsConfig(storage)),
  );
  const [samplePayload, setSamplePayload] = useState("");
  const [testStatusById, setTestStatusById] = useState<
    Record<string, { ok: boolean; message: string }>
  >({});

  const [save, setSave] = useState<{ saving: boolean; status: { ok: boolean; message: string } | null }>({
    saving: false,
    status: null,
  });

  // Without a host save, Apply commits locally as before. With one, nothing is stored until the host confirms.
  const handleApply = () => {
    const next = cloneConnectors(state.draft);
    const pending = onApply?.(next);
    if (!pending) {
      saveConnectorsConfig(next, storage);
      return dispatch({ type: "apply" });
    }
    setSave({ saving: true, status: null });
    void pending
      .catch(() => ({ ok: false, message: "The save failed. Changes are not saved." }))
      .then((status) => {
        if (status.ok) {
          saveConnectorsConfig(next, storage);
          dispatch({ type: "applied", connectors: next });
        }
        setSave({ saving: false, status });
      });
  };

  const handleTest = onTestConnector
    ? (connector: ConnectorConfig) => {
        Promise.resolve(onTestConnector(connector))
          .then((result) => {
            setTestStatusById((prev) => ({ ...prev, [connector.id]: result }));
          })
          .catch(() => {
            setTestStatusById((prev) => ({
              ...prev,
              [connector.id]: { ok: false, message: "Connector test failed." },
            }));
          });
      }
    : undefined;

  return (
    <ConnectorsView
      state={state}
      dispatch={dispatch}
      samplePayload={samplePayload}
      onSamplePayload={setSamplePayload}
      onApply={handleApply}
      testStatusById={testStatusById}
      onTestConnector={handleTest}
      saving={save.saving}
      applyStatus={save.status}
    />
  );
}
