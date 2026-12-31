import { useEffect, useId, useRef, useState, type KeyboardEvent } from "react";
import { nextTabIndex } from "../../NavTabs";
import type { ProviderConnectOptions } from "../onboarding/providerConnectModel";
import {
  CONNECT_AUTH_METHOD_LABELS,
  PROVIDER_CONNECT_TABS,
  buildProviderConnectPanelModel,
  createInitialPanelState,
  loadProviderConnectConfigs,
  normalizeConnectStatus,
  providerConnectPanelReducer,
  saveProviderConnectConfigs,
  type ConnectProviderId,
  type ConnectProviderObservation,
  type ConnectProviderObservations,
  type ProviderConfigMap,
  type ProviderConnectTab,
  type ProviderGranularityConfig,
  type QuickConnectProviderRow,
  type StorageLike,
} from "./providerConnectPanelModel";
import { useProviderLimits } from "../streamSettings";
import { renderAdvancedPanel } from "./renderAdvancedPanel";
import "./provider-connect.css";

export interface ProviderConnectPanelProps extends ProviderConnectOptions {
  observations?: ConnectProviderObservations;
  syncStreams?: boolean;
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

export function ProviderConnectPanel({
  observations,
  nowMs,
  platform,
  staleAfterMs,
  futureSkewToleranceMs,
  syncStreams = false,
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
  const limits = useProviderLimits(syncStreams && currentTab === "advanced");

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
                  {!syncStreams && row.config.defaultModel && <span className="pc-chip mono">{row.config.defaultModel}</span>}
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

      {currentTab === "advanced" && limits.error && <p role="alert">{limits.error}</p>}
      {currentTab === "advanced" && renderAdvancedPanel({
        limits: syncStreams ? limits : undefined,
        advancedPanelId,
        advancedTabId,
        baseId,
        rows,
        state,
        focusedProviderId,
        applyAction,
      })}

      <p className="pc-live-status" role="status" aria-live="polite" aria-atomic="true">
        {statusMessage}
      </p>
    </section>
  );
}
