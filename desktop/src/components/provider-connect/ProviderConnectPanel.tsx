import { useEffect, useId, useRef, useState, type KeyboardEvent } from "react";
import { nextTabIndex } from "../../NavTabs";
import type { ProviderConnectOptions } from "../onboarding/providerConnectModel";
import {
  CONNECT_AUTH_METHODS,
  CONNECT_AUTH_METHOD_LABELS,
  MAX_PARALLEL_STREAMS,
  MIN_PARALLEL_STREAMS,
  PACING_OVERRIDES,
  PACING_OVERRIDE_LABELS,
  PROVIDER_CONNECT_TABS,
  REASONING_EFFORTS,
  REASONING_EFFORT_LABELS,
  buildProviderConnectPanelModel,
  createInitialPanelState,
  loadProviderConnectConfigs,
  normalizeConnectStatus,
  providerConnectPanelReducer,
  saveProviderConnectConfigs,
  type ConnectAuthMethod,
  type ConnectProviderId,
  type ConnectProviderObservation,
  type ConnectProviderObservations,
  type PacingOverride,
  type ProviderConfigMap,
  type ProviderConnectTab,
  type ProviderFieldError,
  type ProviderGranularityConfig,
  type QuickConnectProviderRow,
  type ReasoningEffort,
  type StorageLike,
} from "./providerConnectPanelModel";
import "./provider-connect.css";

export interface ProviderConnectPanelProps extends ProviderConnectOptions {
  observations?: ConnectProviderObservations;
  initialTab?: ProviderConnectTab;
  activeTab?: ProviderConnectTab;
  onTabChange?: (tab: ProviderConnectTab) => void;
  initialConfigs?: Partial<Record<ConnectProviderId, Partial<ProviderGranularityConfig>>>;
  onConfigsChange?: (configs: ProviderConfigMap) => void;
  onCopyCommand?: (command: string, providerId: ConnectProviderId) => void | Promise<void>;
  onTestConnection?: (
    providerId: ConnectProviderId,
    config: ProviderGranularityConfig,
  ) => ConnectProviderObservation | Promise<ConnectProviderObservation>;
  onLaunchSignIn?: (providerId: ConnectProviderId) => void | Promise<void>;
  storage?: StorageLike | null;
}

const TAB_LABELS: Readonly<Record<ProviderConnectTab, string>> = {
  quick: "Quick Connect",
  advanced: "Advanced Granularity",
};

function browserPlatform() {
  const platform = typeof navigator === "undefined" ? "" : navigator.platform.toLowerCase();
  if (platform.startsWith("win")) return "windows" as const;
  if (platform.startsWith("mac")) return "macos" as const;
  if (platform.startsWith("linux")) return "linux" as const;
  return undefined;
}

function fieldErrorsFor(
  errors: readonly ProviderFieldError[],
  field: ProviderFieldError["field"],
): ProviderFieldError[] {
  return errors.filter((e) => e.field === field);
}

export function ProviderConnectPanel({
  observations,
  nowMs,
  platform,
  staleAfterMs,
  futureSkewToleranceMs,
  initialTab = "quick",
  activeTab: controlledTab,
  onTabChange,
  initialConfigs,
  onConfigsChange,
  onCopyCommand,
  onTestConnection,
  onLaunchSignIn,
  storage,
}: ProviderConnectPanelProps) {
  const baseId = useId();
  const [uncontrolledTab, setUncontrolledTab] = useState<ProviderConnectTab>(initialTab);
  const currentTab = controlledTab ?? uncontrolledTab;

  const [state, setState] = useState(() =>
    createInitialPanelState(loadProviderConnectConfigs(storage, initialConfigs)),
  );
  const [testedObservations, setTestedObservations] = useState<ConnectProviderObservations>({});
  const [focusedProviderId, setFocusedProviderId] = useState<ConnectProviderId | null>(null);
  const [clockMs, setClockMs] = useState(Date.now);
  const [statusMessage, setStatusMessage] = useState("");
  const [busy, setBusy] = useState(false);

  const inFlight = useRef(false);
  const tabRefs = useRef<(HTMLButtonElement | null)[]>([]);

  useEffect(() => {
    if (nowMs !== undefined) return;
    setClockMs(Date.now());
    const timer = setInterval(() => setClockMs(Date.now()), 1_000);
    return () => clearInterval(timer);
  }, [nowMs]);

  function selectTab(next: ProviderConnectTab) {
    if (controlledTab === undefined) {
      setUncontrolledTab(next);
    }
    onTabChange?.(next);
  }

  function handleTabKeyDown(e: KeyboardEvent<HTMLDivElement>) {
    const currentIndex = PROVIDER_CONNECT_TABS.indexOf(currentTab);
    const nextIndex = nextTabIndex(e.key, currentIndex, PROVIDER_CONNECT_TABS.length);
    if (nextIndex === null) return;
    e.preventDefault();
    const next = PROVIDER_CONNECT_TABS[nextIndex];
    selectTab(next);
    tabRefs.current[nextIndex]?.focus();
  }

  function applyAction(action: Parameters<typeof providerConnectPanelReducer>[1]) {
    setState((prev) => providerConnectPanelReducer(prev, action));
  }

  const lastPersistedConfigs = useRef(state.configs);
  useEffect(() => {
    if (lastPersistedConfigs.current === state.configs) return;
    lastPersistedConfigs.current = state.configs;
    saveProviderConnectConfigs(state.configs, storage);
    onConfigsChange?.(state.configs);
  }, [state.configs, storage, onConfigsChange]);

  async function runHostAction(action: () => void | Promise<void>, successMessage?: string) {
    if (inFlight.current) return;
    inFlight.current = true;
    setBusy(true);
    setStatusMessage("");
    try {
      await action();
      if (successMessage) {
        setStatusMessage(successMessage);
      }
    } catch {
      setStatusMessage("Could not complete the action. Try again.");
    } finally {
      inFlight.current = false;
      setBusy(false);
    }
  }

  const effectiveNowMs = nowMs === undefined ? clockMs : nowMs;
  const mergedObservations: ConnectProviderObservations = { ...observations };
  for (const [id, tested] of Object.entries(testedObservations) as [ConnectProviderId, ConnectProviderObservation][]) {
    const fresh = observations?.[id];
    const freshMs = fresh ? Date.parse(String(fresh.checkedAt)) : Number.NaN;
    const testedMs = Date.parse(String(tested.checkedAt));
    // A strictly newer host observation overrides an older local test result.
    if (Number.isFinite(freshMs) && !(freshMs <= testedMs)) continue;
    mergedObservations[id] = tested;
  }

  const rows = buildProviderConnectPanelModel(state.configs, mergedObservations, {
    nowMs: effectiveNowMs,
    platform: platform ?? browserPlatform(),
    staleAfterMs,
    futureSkewToleranceMs,
  });

  function handleCopyCommand(row: QuickConnectProviderRow) {
    if (!row.signInCommand) return;
    const command = row.signInCommand;
    void runHostAction(
      () => (onCopyCommand ? onCopyCommand(command, row.id) : navigator.clipboard.writeText(command)),
      `Copied command for ${row.name}.`,
    );
  }

  function handleTestConnection(row: QuickConnectProviderRow) {
    if (!onTestConnection) {
      // Fail closed: never fabricate a green Connected state without host verification.
      setTestedObservations((prev) => ({
        ...prev,
        [row.id]: { status: "unknown", checkedAt: new Date(effectiveNowMs).toISOString() },
      }));
      setStatusMessage(`${row.name}: host verifier unavailable; status remains Unknown.`);
      return;
    }

    void runHostAction(async () => {
      try {
        const result = await onTestConnection(row.id, row.config);
        const postAwaitMs = nowMs ?? Date.now();
        const normalized = normalizeConnectStatus(result, {
          nowMs: postAwaitMs,
          staleAfterMs,
          futureSkewToleranceMs,
        });
        setTestedObservations((prev) => ({ ...prev, [row.id]: result }));
        if (normalized === "connected") {
          setStatusMessage(`${row.name}: Connected.`);
        } else if (normalized === "needs_sign_in") {
          setStatusMessage(`${row.name}: Sign-in required.`);
        } else if (normalized === "offline") {
          setStatusMessage(`${row.name}: Offline.`);
        } else {
          setStatusMessage(`${row.name}: verification returned Unknown.`);
        }
      } catch {
        setTestedObservations((prev) => ({
          ...prev,
          [row.id]: { status: "unknown", checkedAt: new Date(nowMs ?? Date.now()).toISOString() },
        }));
        setStatusMessage(`${row.name}: connection test failed; status remains Unknown.`);
      }
    });
  }

  function handleJumpToAdvanced(providerId: ConnectProviderId) {
    setFocusedProviderId(providerId);
    selectTab("advanced");
  }

  const quickTabId = `${baseId}-tab-quick`;
  const advancedTabId = `${baseId}-tab-advanced`;
  const quickPanelId = `${baseId}-panel-quick`;
  const advancedPanelId = `${baseId}-panel-advanced`;

  return (
    <section className="pc-panel" aria-labelledby={`${baseId}-heading`}>
      <header className="pc-header">
        <div className="pc-title-group">
          <h2 id={`${baseId}-heading`}>Provider Connect &amp; Setup</h2>
          <p className="muted small">
            Connect CLI subscriptions, local endpoints, or BYOK providers by env var name only. Raw secrets never enter state.
          </p>
        </div>
        <div
          className="pc-tablist"
          role="tablist"
          aria-label="Provider setup mode"
          aria-orientation="horizontal"
          onKeyDown={handleTabKeyDown}
        >
          {PROVIDER_CONNECT_TABS.map((tab, idx) => {
            const selected = currentTab === tab;
            const id = tab === "quick" ? quickTabId : advancedTabId;
            const controls = tab === "quick" ? quickPanelId : advancedPanelId;
            return (
              <button
                key={tab}
                ref={(el) => {
                  tabRefs.current[idx] = el;
                }}
                type="button"
                role="tab"
                id={id}
                aria-selected={selected}
                aria-controls={controls}
                tabIndex={selected ? 0 : -1}
                className={`pc-tab${selected ? " is-active" : ""}`}
                onClick={() => selectTab(tab)}
              >
                {TAB_LABELS[tab]}
              </button>
            );
          })}
        </div>
      </header>

      {currentTab === "quick" && (
        <div
          id={quickPanelId}
          role="tabpanel"
          aria-labelledby={quickTabId}
          className="pc-tabpanel"
          data-testid="provider-connect-quick-panel"
        >
          <ul className="pc-quick-grid">
            {rows.map((row) => (
              <li
                key={row.id}
                className={`pc-card${row.config.enabled ? "" : " is-disabled"}`}
                data-provider={row.id}
                aria-label={row.name}
              >
                <div className="pc-card-top">
                  <div className="pc-card-identity">
                    <h3>{row.name}</h3>
                    {row.badge && <span className="pc-meta-badge">{row.badge}</span>}
                  </div>
                  <div className="pc-card-controls">
                    <span className={`pc-status-pill is-${row.status}`} data-status={row.status}>
                      {row.statusLabel}
                    </span>
                    <div className="pc-switch-wrap">
                      <button
                        type="button"
                        role="switch"
                        aria-checked={row.config.enabled}
                        aria-label={`Enable ${row.name}`}
                        className={`fw-switch${row.config.enabled ? " is-on" : ""}`}
                        onClick={() => applyAction({ type: "toggle_enabled", id: row.id })}
                      />
                      <span className="pc-switch-text">{row.config.enabled ? "ON" : "OFF"}</span>
                    </div>
                  </div>
                </div>

                <p className="pc-card-sub">{row.subtitle}</p>

                <div className="pc-card-meta">
                  <span className="pc-chip">{CONNECT_AUTH_METHOD_LABELS[row.config.authMethod]}</span>
                  {row.config.defaultModel && <span className="pc-chip mono">{row.config.defaultModel}</span>}
                  {row.config.baseUrl && <span className="pc-chip mono wrap">{row.config.baseUrl}</span>}
                  {row.config.authMethod === "api_key_env" && row.config.apiKeyEnv && (
                    <span className="pc-chip mono">env: {row.config.apiKeyEnv}</span>
                  )}
                </div>

                {row.signInCommand && (
                  <p className="pc-command-line">
                    Run <code>{row.signInCommand}</code> in {row.terminal}.
                  </p>
                )}

                <div className="pc-card-actions">
                  {row.signInCommand && row.copyActionLabel && (
                    <button
                      type="button"
                      className="btn"
                      disabled={busy}
                      onClick={() => handleCopyCommand(row)}
                    >
                      {row.copyActionLabel}
                    </button>
                  )}
                  <button
                    type="button"
                    className="btn"
                    disabled={busy}
                    aria-label={`Test Connection for ${row.name}`}
                    onClick={() => handleTestConnection(row)}
                  >
                    Test Connection
                  </button>
                  {onLaunchSignIn && row.config.authMethod === "cli_oauth" && row.kind === "cli" && (
                    <button
                      type="button"
                      className="btn"
                      disabled={busy}
                      onClick={() =>
                        void runHostAction(() => onLaunchSignIn(row.id), `Sign-in flow opened for ${row.name}.`)
                      }
                    >
                      Sign in
                    </button>
                  )}
                  {(row.id === "custom_byok" || row.id === "codex_api") && (
                    <button
                      type="button"
                      className="btn"
                      onClick={() => handleJumpToAdvanced(row.id)}
                    >
                      Configure Env Var
                    </button>
                  )}
                </div>
              </li>
            ))}
          </ul>
        </div>
      )}

      {currentTab === "advanced" && (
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
                      <span className={`pc-status-pill is-${row.status}`} data-status={row.status}>
                        {row.statusLabel}
                      </span>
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
                        value={row.config.reasoningEffort}
                        onChange={(e) =>
                          applyAction({
                            type: "set_reasoning_effort",
                            id: row.id,
                            reasoningEffort: e.target.value as ReasoningEffort,
                          })
                        }
                      >
                        {REASONING_EFFORTS.map((effort) => (
                          <option key={effort} value={effort}>
                            {REASONING_EFFORT_LABELS[effort]}
                          </option>
                        ))}
                      </select>
                      <p className="muted small">Default reasoning depth: low, medium, high, or xhigh.</p>
                    </div>

                    <div className="field">
                      <label htmlFor={`${fieldBase}-streams`}>Max Parallel Streams Cap</label>
                      <input
                        id={`${fieldBase}-streams`}
                        type="number"
                        min={MIN_PARALLEL_STREAMS}
                        max={MAX_PARALLEL_STREAMS}
                        value={row.config.maxParallelStreams}
                        onChange={(e) =>
                          applyAction({
                            type: "set_max_parallel_streams",
                            id: row.id,
                            maxParallelStreams: Number(e.target.value),
                          })
                        }
                      />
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
      )}

      <p className="pc-live-status" role="status" aria-live="polite" aria-atomic="true">
        {statusMessage}
      </p>
    </section>
  );
}
