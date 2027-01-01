import { modelEffort } from "../../carbon";
import { ProviderDefaults } from "./ProviderDefaults";
import { ProviderStatusPill } from "./ProviderStatusPill";
import { StreamInput, type useProviderLimits } from "../streamSettings";
import {
  CONNECT_AUTH_METHODS,
  CONNECT_AUTH_METHOD_LABELS,
  MAX_PARALLEL_STREAMS,
  MIN_PARALLEL_STREAMS,
  PACING_OVERRIDES,
  PACING_OVERRIDE_LABELS,
  REASONING_EFFORTS,
  REASONING_EFFORT_LABELS,
  type ConnectAuthMethod,
  type ConnectProviderId,
  type ConnectProviderObservations,
  type PacingOverride,
  type ProviderConnectPanelAction,
  type ProviderConnectPanelState,
  type ProviderFieldError,
  type QuickConnectProviderRow,
  type ReasoningEffort,
} from "./providerConnectPanelModel";

function fieldErrorsFor(
  errors: readonly ProviderFieldError[],
  field: ProviderFieldError["field"],
): ProviderFieldError[] {
  return errors.filter((e) => e.field === field);
}

export function renderAdvancedPanel({
  limits,
  advancedPanelId,
  advancedTabId,
  baseId,
  rows,
  state,
  focusedProviderId,
  applyAction,
  observations,
  nowMs,
  staleAfterMs,
  futureSkewToleranceMs,
}: {
  limits?: ReturnType<typeof useProviderLimits>;
  advancedPanelId: string;
  advancedTabId: string;
  baseId: string;
  rows: readonly QuickConnectProviderRow[];
  state: ProviderConnectPanelState;
  focusedProviderId: ConnectProviderId | null;
  applyAction: (action: ProviderConnectPanelAction) => void;
  observations?: ConnectProviderObservations;
  nowMs?: number;
  staleAfterMs?: number;
  futureSkewToleranceMs?: number;
}) {
  return (
    <div
      id={advancedPanelId}
      role="tabpanel"
      aria-labelledby={advancedTabId}
      className="pc-tabpanel"
      data-testid="provider-connect-advanced-panel"
    >
      <div className="pc-advanced-list">
        {rows.map((row) => {
          const envErrors = fieldErrorsFor(row.errors, "apiKeyEnv");
          const urlErrors = fieldErrorsFor(row.errors, "baseUrl");
          const modelErrors = fieldErrorsFor(row.errors, "defaultModel");
          const rejection = state.secretRejections[row.id];
          const rejectionField = state.secretRejectionFields[row.id];
          const envRejection = rejectionField === "apiKeyEnv" ? rejection : undefined;
          const urlRejection = rejectionField === "baseUrl" ? rejection : undefined;
          const modelRejection = rejectionField === "defaultModel" ? rejection : undefined;
          const envInvalid = envErrors.length > 0 || Boolean(envRejection);
          const urlInvalid = urlErrors.length > 0 || Boolean(urlRejection);
          const modelInvalid = modelErrors.length > 0 || Boolean(modelRejection);
          const fieldBase = `${baseId}-${row.id}`;
          const modelListId = `${fieldBase}-models`;
          const isFocused = focusedProviderId === row.id;

          return (
            <article
              key={row.id}
              className={`pc-adv-card${row.config.enabled ? "" : " is-disabled"}${isFocused ? " is-focused" : ""}`}
              data-provider={row.id}
              aria-label={`${row.name} advanced settings`}
            >
              <div className="pc-card-top">
                <div className="pc-card-identity">
                  <h3>{row.name}</h3>
                  {row.badge && <span className="pc-meta-badge">{row.badge}</span>}
                </div>
                <div className="pc-card-controls">
                  <ProviderStatusPill
                    observation={observations?.[row.id]}
                    nowMs={nowMs}
                    staleAfterMs={staleAfterMs}
                    futureSkewToleranceMs={futureSkewToleranceMs}
                  />
                  <label className="pc-switch-wrap">
                    <button
                      type="button"
                      role="switch"
                      aria-checked={row.config.enabled}
                      aria-label={`Enable ${row.name}`}
                      className={`fw-switch${row.config.enabled ? " is-on" : ""}`}
                      onClick={() => applyAction({ type: "toggle_enabled", id: row.id })}
                    />
                    <span className="pc-switch-text">{row.config.enabled ? "ON" : "OFF"}</span>
                  </label>
                </div>
              </div>

              {rejection && (
                <div className="banner error pc-secret-alert" role="alert" aria-live="assertive">
                  <span>{rejection}</span>
                  <button
                    type="button"
                    className="btn btn-sm"
                    onClick={() => applyAction({ type: "dismiss_secret_rejection", id: row.id })}
                  >
                    Dismiss
                  </button>
                </div>
              )}

              <div className="pc-adv-grid">
                <div className="field">
                  <label htmlFor={`${fieldBase}-auth`}>Auth Method</label>
                  <select
                    id={`${fieldBase}-auth`}
                    value={row.config.authMethod}
                    disabled={row.id === "codex_api"}
                    onChange={(e) =>
                      applyAction({
                        type: "set_auth_method",
                        id: row.id,
                        authMethod: e.target.value as ConnectAuthMethod,
                      })
                    }
                  >
                    {CONNECT_AUTH_METHODS.map((method) => (
                      <option key={method} value={method}>
                        {CONNECT_AUTH_METHOD_LABELS[method]}
                      </option>
                    ))}
                  </select>
                  <p className="muted small">Choose CLI OAuth or reference an API key by env var name.</p>
                </div>

                <div className={`field${envInvalid ? " field-error" : ""}`}>
                  <label htmlFor={`${fieldBase}-env`}>API Key Env Var Name</label>
                  <input
                    id={`${fieldBase}-env`}
                    type="text"
                    autoComplete="off"
                    spellCheck={false}
                    placeholder={row.envVarPlaceholder}
                    value={row.config.apiKeyEnv}
                    aria-invalid={envInvalid}
                    aria-describedby={envInvalid ? `${fieldBase}-env-err` : `${fieldBase}-env-hint`}
                    onChange={(e) =>
                      applyAction({
                        type: "set_text_field",
                        id: row.id,
                        field: "apiKeyEnv",
                        value: e.target.value,
                      })
                    }
                  />
                  {envInvalid ? (
                    <p id={`${fieldBase}-env-err`} className="field-msg small">
                      {envRejection ?? envErrors.map((err) => err.message).join(" ")}
                    </p>
                  ) : (
                    <p id={`${fieldBase}-env-hint`} className="muted small">
                      {row.config.authMethod === "cli_oauth"
                        ? "Optional when CLI OAuth is selected. Never paste raw keys."
                        : "Environment variable name only (e.g. OPENAI_API_KEY). Never raw keys."}
                    </p>
                  )}
                </div>

                <div className={`field${urlInvalid ? " field-error" : ""}`}>
                  <label htmlFor={`${fieldBase}-url`}>Loopback / Gateway URL</label>
                  <input
                    id={`${fieldBase}-url`}
                    type="text"
                    autoComplete="off"
                    spellCheck={false}
                    placeholder={row.baseUrlPlaceholder}
                    value={row.config.baseUrl}
                    aria-invalid={urlInvalid}
                    aria-describedby={urlInvalid ? `${fieldBase}-url-err` : `${fieldBase}-url-hint`}
                    onChange={(e) =>
                      applyAction({
                        type: "set_text_field",
                        id: row.id,
                        field: "baseUrl",
                        value: e.target.value,
                      })
                    }
                  />
                  {urlInvalid ? (
                    <p id={`${fieldBase}-url-err`} className="field-msg small">
                      {urlRejection ?? urlErrors.map((err) => err.message).join(" ")}
                    </p>
                  ) : (
                    <p id={`${fieldBase}-url-hint`} className="muted small">
                      Use http:// on loopback (127.0.0.1 / localhost) or https:// for remote gateways.
                    </p>
                  )}
                </div>

                {limits ? <ProviderDefaults key={row.id} row={row} saved={limits.providers[row.id]}
                  loaded={Boolean(limits.values)} /> : <>
                <div className={`field${modelInvalid ? " field-error" : ""}`}>
                  <label htmlFor={`${fieldBase}-model`}>Default Model</label>
                  <input
                    id={`${fieldBase}-model`}
                    type="text"
                    autoComplete="off"
                    spellCheck={false}
                    list={row.modelSuggestions.length > 0 ? modelListId : undefined}
                    placeholder={row.defaultModel || "provider/model-id"}
                    value={row.config.defaultModel}
                    aria-invalid={modelInvalid}
                    aria-describedby={modelInvalid ? `${fieldBase}-model-err` : `${fieldBase}-model-hint`}
                    onChange={(e) =>
                      applyAction({
                        type: "set_text_field",
                        id: row.id,
                        field: "defaultModel",
                        value: e.target.value,
                      })
                    }
                  />
                  {row.modelSuggestions.length > 0 && (
                    <datalist id={modelListId}>
                      {row.modelSuggestions.map((m) => (
                        <option key={m} value={m} />
                      ))}
                    </datalist>
                  )}
                  {modelInvalid ? (
                    <p id={`${fieldBase}-model-err`} className="field-msg small">
                      {modelRejection ?? modelErrors.map((err) => err.message).join(" ")}
                    </p>
                  ) : (
                    <p id={`${fieldBase}-model-hint`} className="muted small">
                      Default model slug used when routing to {row.name}.
                    </p>
                  )}
                </div>

                <div className="field">
                  <label htmlFor={`${fieldBase}-effort`}>Reasoning Effort</label>
                  <select
                    id={`${fieldBase}-effort`}
                    value={modelEffort(row.config.defaultModel, row.config.reasoningEffort)}
                    onChange={(e) =>
                      applyAction({
                        type: "set_reasoning_effort",
                        id: row.id,
                        reasoningEffort: e.target.value as ReasoningEffort,
                      })
                    }
                  >
                    {REASONING_EFFORTS.filter(level => modelEffort(row.config.defaultModel, level) === level).map((effort) => (
                      <option key={effort} value={effort}>
                        {REASONING_EFFORT_LABELS[effort]}
                      </option>
                    ))}
                  </select>
                  <p className="muted small">
                    Default reasoning depth:{" "}
                    {modelEffort(row.config.defaultModel, "xhigh") === "xhigh"
                      ? "low, medium, high, or xhigh."
                      : "low, medium, or high."}
                  </p>
                </div>

                </>}
                <div className="field">
                  {limits ? <StreamInput label="Max Parallel Streams Cap" allowUnlimited
                    value={limits.values?.[row.id] ?? "unlimited"} disabled={!limits.values}
                    onCommit={n => limits.save(row.id, n)} /> : <>
                  <label htmlFor={`${fieldBase}-streams`}>Max Parallel Streams Cap</label>
                  <input
                    id={`${fieldBase}-streams`}
                    type="number"
                    min={MIN_PARALLEL_STREAMS}
                    max={MAX_PARALLEL_STREAMS}
                    step={1}
                    value={row.config.maxParallelStreams}
                    onChange={(e) =>
                      applyAction({
                        type: "set_max_parallel_streams",
                        id: row.id,
                        maxParallelStreams: Number(e.target.value),
                      })
                    }
                  />
                  </>}
                  <p className="muted small">
                    Concurrent stream cap ({MIN_PARALLEL_STREAMS}–{MAX_PARALLEL_STREAMS}).
                  </p>
                </div>

                <div className="field pc-pacing-field">
                  <span id={`${fieldBase}-pacing-lbl`} className="pc-field-label">
                    Pacing / Burn Override
                  </span>
                  <div
                    className="seg pc-pacing-seg"
                    role="radiogroup"
                    aria-labelledby={`${fieldBase}-pacing-lbl`}
                  >
                    {PACING_OVERRIDES.map((override) => {
                      const checked = row.config.pacingOverride === override;
                      return (
                        <button
                          key={override}
                          type="button"
                          role="radio"
                          aria-checked={checked}
                          className={`seg-btn${checked ? " active" : ""}`}
                          onClick={() =>
                            applyAction({
                              type: "set_pacing_override",
                              id: row.id,
                              pacingOverride: override as PacingOverride,
                            })
                          }
                        >
                          {PACING_OVERRIDE_LABELS[override]}
                        </button>
                      );
                    })}
                  </div>
                  <p className="muted small">Auto follows quota pace; Burn overrides soft holds; Hold pauses dispatch.</p>
                </div>
              </div>
            </article>
          );
        })}
      </div>
    </div>
  );
}
