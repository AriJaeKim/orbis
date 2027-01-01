import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import {
  clampPct,
  hasBaseUrlCredentialsOrQuery,
  isValidBaseUrl,
  loadByokByoSubConfig,
  maskApiKey,
  sanitizeSpendCap,
  saveByokByoSubConfig,
  type StorageLike,
} from "./storage";
import {
  DEFAULT_BYO_SUB_ACCOUNTS,
  DEFAULT_BYOK_PROVIDERS,
  type BurnPolicy,
  type ByoSubAccountConfig,
  type ByoSubAccountId,
  type ByokProviderConfig,
  type ByokProviderId,
} from "./types";

type PacingDraft = Pick<ByoSubAccountConfig, "pacingEnabled" | "burnPolicy" | "fiveHourCapPct" | "sevenDayCapPct">;

export interface ByokByoSubPanelProps {
  initialByok?: ByokProviderConfig[];
  initialByoSub?: ByoSubAccountConfig[];
  /** True only when initialByok comes from a verified host daemon snapshot. */
  hostVerifiedSnapshot?: boolean;
  savedProfileOnly?: boolean;
  storage?: StorageLike | null;
  onStoreKeyInKeychain?: (providerId: ByokProviderId, rawKey: string) => Promise<void> | void;
  onClearKeyFromKeychain?: (providerId: ByokProviderId) => Promise<void> | void;
  onTestConnection?: (
    provider: ByokProviderConfig,
  ) => Promise<{ ok: boolean; message: string }> | { ok: boolean; message: string };
  onApplyByoSub?: (accountId: ByoSubAccountId, draft: PacingDraft) => Promise<{ ok: boolean }> | { ok: boolean };
}

const BURN_POLICY_OPTIONS: Array<{ value: BurnPolicy; label: string }> = [
  { value: "task_aligned", label: "task_aligned" },
  { value: "higher_effort", label: "higher_effort" },
  { value: "highest", label: "highest" },
];

export function applySaveByokKey(
  providers: ByokProviderConfig[],
  providerId: ByokProviderId,
  rawKey: string,
): ByokProviderConfig[] {
  const masked = maskApiKey(rawKey);
  if (!masked) return providers;
  return providers.map((p) =>
    p.id === providerId
      ? {
          ...p,
          keyConfigured: true,
          maskedKeyHint: masked,
          storageBackend: "os_keychain",
          connectionStatus: "idle",
          connectionMessage: "Key saved to OS Keychain.",
        }
      : p,
  );
}

export function applyClearByokKey(
  providers: ByokProviderConfig[],
  providerId: ByokProviderId,
): ByokProviderConfig[] {
  return providers.map((p) =>
    p.id === providerId
      ? {
          ...p,
          keyConfigured: false,
          maskedKeyHint: null,
          connectionStatus: "idle",
          connectionMessage: "Key removed from OS Keychain.",
        }
      : p,
  );
}

export function applyUpdateByoSub(
  accounts: ByoSubAccountConfig[],
  accountId: ByoSubAccountId,
  patch: Partial<Pick<ByoSubAccountConfig, "pacingEnabled" | "burnPolicy" | "fiveHourCapPct" | "sevenDayCapPct">>,
): ByoSubAccountConfig[] {
  return accounts.map((acc) => {
    if (acc.id !== accountId) return acc;
    return {
      ...acc,
      pacingEnabled: patch.pacingEnabled ?? acc.pacingEnabled,
      burnPolicy: patch.burnPolicy ?? acc.burnPolicy,
      fiveHourCapPct:
        patch.fiveHourCapPct !== undefined
          ? clampPct(patch.fiveHourCapPct, acc.fiveHourCapPct)
          : acc.fiveHourCapPct,
      sevenDayCapPct:
        patch.sevenDayCapPct !== undefined
          ? clampPct(patch.sevenDayCapPct, acc.sevenDayCapPct)
          : acc.sevenDayCapPct,
    };
  });
}

export function formatObservedQuotaPct(value: number | null): string {
  if (value === null || !Number.isFinite(value)) return "Unknown";
  return `${Math.round(value)}%`;
}

function connectionStatusClass(status: ByokProviderConfig["connectionStatus"]): string {
  switch (status) {
    case "ok":
      return "co-status-ok";
    case "error":
      return "co-status-bad";
    case "testing":
      return "co-status-warn";
    case "idle":
    case "unknown":
      return "co-status-muted";
  }
}

type CredentialMutation = { operation: "save"; key: string } | { operation: "clear" };
type ProviderLockOperation = "save" | "clear" | "test";
type ProviderUpdate = (providers: ByokProviderConfig[]) => ByokProviderConfig[];
const HOST_UNAVAILABLE = "Host backend unavailable.";
const BASE_URL_ERROR = "Use HTTPS or localhost without credentials, query strings, or fragments.";

// Module-scoped per-provider lock so remounts or secondary panels cannot start conflicting mutations.
const inFlightProviderMutations = new Map<ByokProviderId, ProviderLockOperation>();
const providerLockListeners = new Set<() => void>();
let providerLockVersion = 0;

function notifyProviderLockListeners(): void {
  providerLockVersion += 1;
  for (const listener of [...providerLockListeners]) listener();
}

export function subscribeProviderLocks(listener: () => void): () => void {
  providerLockListeners.add(listener);
  return () => {
    providerLockListeners.delete(listener);
  };
}

export function getProviderLockVersion(): number {
  return providerLockVersion;
}

function acquireProviderLock(providerId: ByokProviderId, operation: ProviderLockOperation): boolean {
  if (inFlightProviderMutations.has(providerId)) return false;
  inFlightProviderMutations.set(providerId, operation);
  notifyProviderLockListeners();
  return true;
}

function releaseProviderLock(providerId: ByokProviderId): void {
  if (inFlightProviderMutations.delete(providerId)) {
    notifyProviderLockListeners();
  }
}

export function isProviderMutationInFlight(providerId: ByokProviderId): boolean {
  return inFlightProviderMutations.has(providerId);
}

export function applyUpdateByokField(
  providers: ByokProviderConfig[],
  providerId: ByokProviderId,
  patch: Partial<Pick<ByokProviderConfig, "baseUrl" | "dailySpendCapUsd" | "monthlySpendCapUsd">>,
): { providers: ByokProviderConfig[]; baseUrlError: string | null } {
  if (patch.baseUrl !== undefined && hasBaseUrlCredentialsOrQuery(patch.baseUrl)) {
    return { providers, baseUrlError: BASE_URL_ERROR };
  }
  const nextProviders = providers.map((p) =>
    p.id === providerId
      ? {
          ...p,
          baseUrl: patch.baseUrl ?? p.baseUrl,
          connectionStatus: patch.baseUrl !== undefined ? "idle" : p.connectionStatus,
          connectionMessage: patch.baseUrl !== undefined ? null : p.connectionMessage,
          dailySpendCapUsd:
            patch.dailySpendCapUsd !== undefined
              ? sanitizeSpendCap(patch.dailySpendCapUsd)
              : p.dailySpendCapUsd,
          monthlySpendCapUsd:
            patch.monthlySpendCapUsd !== undefined
              ? sanitizeSpendCap(patch.monthlySpendCapUsd)
              : p.monthlySpendCapUsd,
        }
      : p,
  );
  return { providers: nextProviders, baseUrlError: null };
}

export async function runCredentialMutation(
  providerId: ByokProviderId,
  mutation: CredentialMutation,
  host: Pick<ByokByoSubPanelProps, "onStoreKeyInKeychain" | "onClearKeyFromKeychain">,
  update: (transform: ProviderUpdate) => void,
  onError: (message: string | null) => void,
): Promise<boolean> {
  if (!acquireProviderLock(providerId, mutation.operation)) return false;
  try {
    onError(null);
    try {
      if (mutation.operation === "save" && host.onStoreKeyInKeychain) {
        await host.onStoreKeyInKeychain(providerId, mutation.key);
        update((latest) => applySaveByokKey(latest, providerId, mutation.key));
      } else if (mutation.operation === "clear" && host.onClearKeyFromKeychain) {
        await host.onClearKeyFromKeychain(providerId);
        update((latest) => applyClearByokKey(latest, providerId));
      } else {
        onError(HOST_UNAVAILABLE);
      }
    } catch {
      onError(mutation.operation === "save" ? "The host could not save the API key." : "The host could not clear the API key.");
    }
    return true;
  } finally {
    releaseProviderLock(providerId);
  }
}

export async function requestConnection(
  provider: ByokProviderConfig,
  test: ByokByoSubPanelProps["onTestConnection"],
): Promise<{ status: "ok" | "error"; message: string }> {
  if (!test) return { status: "error", message: HOST_UNAVAILABLE };
  if (!isValidBaseUrl(provider.baseUrl)) {
    return { status: "error", message: BASE_URL_ERROR };
  }
  const sanitizedProvider =
    provider.baseUrl === provider.baseUrl.trim()
      ? provider
      : { ...provider, baseUrl: provider.baseUrl.trim() };
  try {
    const result = await test(sanitizedProvider);
    return result?.ok === true
      ? { status: "ok", message: "Host verified the connection." }
      : { status: "error", message: "The host could not verify the connection." };
  } catch {
    return { status: "error", message: "Connection test failed." };
  }
}

export async function runConnectionTest(
  provider: ByokProviderConfig,
  test: ByokByoSubPanelProps["onTestConnection"],
  onStart: () => void,
  onComplete: (result: { status: "ok" | "error"; message: string }) => void,
): Promise<boolean> {
  if (!acquireProviderLock(provider.id, "test")) return false;
  try {
    onStart();
    const result = await requestConnection(provider, test);
    onComplete(result);
    return true;
  } finally {
    releaseProviderLock(provider.id);
  }
}

export async function requestPacingApply(
  account: ByoSubAccountConfig,
  apply: ByokByoSubPanelProps["onApplyByoSub"],
): Promise<string | null> {
  if (!apply) return HOST_UNAVAILABLE;
  const { id, pacingEnabled, burnPolicy, fiveHourCapPct, sevenDayCapPct } = account;
  try {
    const result = await apply(id, { pacingEnabled, burnPolicy, fiveHourCapPct, sevenDayCapPct });
    if (result?.ok === true) return null;
  } catch {
    // The draft remains available for retry.
  }
  return "The host did not apply the pacing settings.";
}

export function ByokByoSubPanel({
  initialByok,
  initialByoSub,
  hostVerifiedSnapshot = false,
  savedProfileOnly = false,
  storage,
  onStoreKeyInKeychain,
  onClearKeyFromKeychain,
  onTestConnection,
  onApplyByoSub,
}: ByokByoSubPanelProps) {
  const trustInitialKeyStatus = Boolean(
    hostVerifiedSnapshot || onStoreKeyInKeychain || onClearKeyFromKeychain,
  );
  const trustInitialConnectionStatus = !savedProfileOnly && Boolean(hostVerifiedSnapshot || onTestConnection);

  const [initial] = useState(() => {
    const loaded = loadByokByoSubConfig(
      storage,
      initialByok ?? DEFAULT_BYOK_PROVIDERS,
      initialByoSub ?? DEFAULT_BYO_SUB_ACCOUNTS,
    );
    return {
      byoSub: loaded.byoSub,
      byok: loaded.byok.map((provider) => ({
        ...provider,
        keyConfigured: trustInitialKeyStatus ? provider.keyConfigured : false,
        maskedKeyHint: trustInitialKeyStatus && provider.keyConfigured ? provider.maskedKeyHint : null,
        connectionStatus: trustInitialConnectionStatus ? provider.connectionStatus : ("unknown" as const),
        connectionMessage: trustInitialConnectionStatus
          ? provider.connectionMessage
          : savedProfileOnly ? null : "Connection status unknown.",
      })),
    };
  });
  const [byok, setByok] = useState(initial.byok);
  const [byoSub, setByoSub] = useState(initial.byoSub);
  const [draftKeys, setDraftKeys] = useState<Partial<Record<ByokProviderId, string>>>({});
  useSyncExternalStore(
    subscribeProviderLocks,
    getProviderLockVersion,
    getProviderLockVersion,
  );
  const [keyStatusKnown, setKeyStatusKnown] = useState<Partial<Record<ByokProviderId, boolean>>>(
    () => (trustInitialKeyStatus && initialByok
      ? Object.fromEntries(initialByok.map(({ id }) => [id, true]))
      : {}),
  );
  const [keyErrors, setKeyErrors] = useState<Partial<Record<ByokProviderId, string | null>>>({});
  const [baseUrlErrors, setBaseUrlErrors] = useState<Partial<Record<ByokProviderId, string | null>>>({});
  const [pacingResults, setPacingResults] = useState<Partial<Record<ByoSubAccountId, {
    snapshot: ByoSubAccountConfig;
    error: string | null;
  }>>>({});
  const pacingOperations = useRef(new Set<ByoSubAccountId>());
  const [busyAccounts, setBusyAccounts] = useState<Partial<Record<ByoSubAccountId, boolean>>>({});

  // eslint-disable-next-line no-restricted-syntax -- write committed settings to browser storage, including on mount.
  useEffect(() => {
    saveByokByoSubConfig(byok, byoSub, storage);
  }, [byok, byoSub, storage]);

  async function handleKeyChange(providerId: ByokProviderId, operation: "save" | "clear") {
    const key = (draftKeys[providerId] ?? "").trim();
    if (inFlightProviderMutations.has(providerId) || (operation === "save" && !key)) return;
    try {
      await runCredentialMutation(
        providerId,
        operation === "save" ? { operation, key } : { operation },
        { onStoreKeyInKeychain, onClearKeyFromKeychain },
        (transform) => {
          setByok(transform);
          setKeyStatusKnown((previous) => ({ ...previous, [providerId]: true }));
        },
        (message) => setKeyErrors((previous) => ({ ...previous, [providerId]: message })),
      );
    } finally {
      setDraftKeys((previous) => ({ ...previous, [providerId]: "" }));
    }
  }

  function handleUpdateProviderField(
    providerId: ByokProviderId,
    patch: Partial<Pick<ByokProviderConfig, "baseUrl" | "dailySpendCapUsd" | "monthlySpendCapUsd">>,
  ) {
    if (patch.baseUrl !== undefined && hasBaseUrlCredentialsOrQuery(patch.baseUrl)) {
      setBaseUrlErrors((previous) => ({ ...previous, [providerId]: BASE_URL_ERROR }));
      return;
    }
    if (patch.baseUrl !== undefined) {
      setBaseUrlErrors((previous) => ({ ...previous, [providerId]: null }));
    }
    setByok((previous) => applyUpdateByokField(previous, providerId, patch).providers);
  }

  async function handleTestConnection(provider: ByokProviderConfig) {
    const { id, baseUrl } = provider;
    await runConnectionTest(
      provider,
      onTestConnection,
      () => {
        setByok((previous) => previous.map((p) => (p.id === id
          ? { ...p, connectionStatus: "testing", connectionMessage: savedProfileOnly ? "Checking saved profile…" : "Testing connection…" }
          : p)));
      },
      (result) => {
        const message = savedProfileOnly
          ? result.status === "ok"
            ? "Saved Codex profile ready. CLI and key detected. Endpoint unverified."
            : "Saved Codex profile readiness could not be confirmed."
          : result.message;
        setByok((previous) => previous.map((p) => (
          p.id === id && p.baseUrl === baseUrl && p.connectionStatus === "testing"
            ? { ...p, connectionStatus: savedProfileOnly ? "unknown" : result.status, connectionMessage: message }
            : p
        )));
      },
    );
  }

  async function handleApplyPacing(account: ByoSubAccountConfig) {
    const { id } = account;
    if (pacingOperations.current.has(id)) return;
    pacingOperations.current.add(id);
    setBusyAccounts((previous) => ({ ...previous, [id]: true }));
    try {
      const error = await requestPacingApply(account, onApplyByoSub);
      setPacingResults((previous) => ({ ...previous, [id]: { snapshot: account, error } }));
    } finally {
      pacingOperations.current.delete(id);
      setBusyAccounts((previous) => ({ ...previous, [id]: false }));
    }
  }

  function handleUpdateByoSub(
    accountId: ByoSubAccountId,
    patch: Partial<Pick<ByoSubAccountConfig, "pacingEnabled" | "burnPolicy" | "fiveHourCapPct" | "sevenDayCapPct">>,
  ) {
    setByoSub((previous) => applyUpdateByoSub(previous, accountId, patch));
  }

  return (
    <section
      className="co-card"
      aria-labelledby="co-byok-byosub-heading"
      data-testid="byok-byosub-panel"
    >
      <div className="co-card-head">
        <div className="co-card-title-group">
          <h2 id="co-byok-byosub-heading">BYOK &amp; BYO-Sub Configuration</h2>
          <p className="co-muted co-small">
            The host manages API keys in the OS Keychain. The desktop stores non-secret configuration locally.
          </p>
        </div>
        {(!onStoreKeyInKeychain || !onClearKeyFromKeychain || !onTestConnection) && (
          <span className="co-badge co-status-muted">{HOST_UNAVAILABLE}</span>
        )}
      </div>

      {/* BYOK Section */}
      <div className="co-subsection" aria-label="BYOK API Key Providers">
        <div className="co-subhead">
          <h3>BYOK (Bring Your Own Key)</h3>
          <span className="co-chip">
            {byok.filter((p) => p.keyConfigured).length} of {byok.length} keys confirmed
          </span>
        </div>

        <div className="co-provider-stack">
          {byok.map((provider) => {
            const canCheckProfile = provider.id === "openai" && !provider.baseUrl.trim();
            const urlValid = isValidBaseUrl(provider.baseUrl);
            const baseUrlError = baseUrlErrors[provider.id] ?? (!urlValid ? BASE_URL_ERROR : null);
            const busy = inFlightProviderMutations.has(provider.id);
            const keyError = keyErrors[provider.id];
            const keyInputId = `co-byok-key-${provider.id}`;
            const urlInputId = `co-byok-url-${provider.id}`;
            const dailyInputId = `co-byok-daily-${provider.id}`;
            const monthlyInputId = `co-byok-monthly-${provider.id}`;

            return (
              <div
                key={provider.id}
                className="co-provider-card"
                data-provider-id={provider.id}
              >
                <div className="co-provider-head">
                  <div className="co-provider-title">
                    <span className="co-strong">{provider.label}</span>
                    {provider.keyConfigured && provider.maskedKeyHint ? (
                      <span className="co-chip co-mono" data-testid={`masked-key-${provider.id}`}>
                        {provider.maskedKeyHint}
                      </span>
                    ) : (
                      <span className="co-chip">
                        {provider.keyConfigured ? "Key confirmed" : keyStatusKnown[provider.id] ? "No key saved" : "Key status unknown"}
                      </span>
                    )}
                  </div>
                  <div className="co-chips">
                    {provider.keyConfigured && <span className="co-badge co-keychain-badge">OS Keychain</span>}
                    <span className={`co-badge ${connectionStatusClass(provider.connectionStatus)}`}>
                      {provider.connectionStatus}
                    </span>
                  </div>
                </div>

                <div className="co-field-grid">
                  <div className="co-field">
                    <label htmlFor={keyInputId}>API Key (masked on save)</label>
                    <div className="co-key-entry">
                      <input
                        id={keyInputId}
                        type="password"
                        autoComplete="off"
                        spellCheck={false}
                        placeholder={
                          provider.keyConfigured ? "Enter new key to rotate…" : "sk-..."
                        }
                        value={draftKeys[provider.id] ?? ""}
                        disabled={busy}
                        onChange={(e) =>
                          setDraftKeys((prev) => ({ ...prev, [provider.id]: e.target.value }))
                        }
                        className="co-input co-mono"
                      />
                      <button
                        type="button"
                        className="co-btn"
                        disabled={busy || !(draftKeys[provider.id] ?? "").trim()}
                        onClick={() => void handleKeyChange(provider.id, "save")}
                      >
                        Save Key
                      </button>
                      {(provider.keyConfigured || (onClearKeyFromKeychain && !keyStatusKnown[provider.id])) && (
                        <button
                          type="button"
                          className="co-btn"
                          disabled={busy}
                          onClick={() => void handleKeyChange(provider.id, "clear")}
                        >
                          Clear
                        </button>
                      )}
                    </div>
                  </div>

                  <div className="co-field">
                    <label htmlFor={urlInputId}>Custom Base URL</label>
                    <input
                      id={urlInputId}
                      type="url"
                      value={provider.baseUrl}
                      aria-invalid={Boolean(baseUrlError)}
                      onChange={(e) =>
                        handleUpdateProviderField(provider.id, { baseUrl: e.target.value })
                      }
                      className="co-input co-mono"
                    />
                  </div>

                  <div className="co-field">
                    <label htmlFor={dailyInputId}>Daily Spend Cap (USD)</label>
                    <input
                      id={dailyInputId}
                      type="number"
                      min={0}
                      step="1"
                      placeholder="Unlimited"
                      value={provider.dailySpendCapUsd ?? ""}
                      onChange={(e) =>
                        handleUpdateProviderField(provider.id, {
                          dailySpendCapUsd:
                            e.target.value === "" ? null : Number(e.target.value),
                        })
                      }
                      className="co-input co-mono"
                    />
                  </div>

                  <div className="co-field">
                    <label htmlFor={monthlyInputId}>Monthly Spend Cap (USD)</label>
                    <input
                      id={monthlyInputId}
                      type="number"
                      min={0}
                      step="5"
                      placeholder="Unlimited"
                      value={provider.monthlySpendCapUsd ?? ""}
                      onChange={(e) =>
                        handleUpdateProviderField(provider.id, {
                          monthlySpendCapUsd:
                            e.target.value === "" ? null : Number(e.target.value),
                        })
                      }
                      className="co-input co-mono"
                    />
                  </div>
                </div>

                {keyError && <p className="co-small" role="alert">{keyError}</p>}
                {baseUrlError && <p className="co-small" role="alert">{baseUrlError}</p>}
                <div className="co-provider-foot">
                  <span className="co-small co-muted">
                    {provider.connectionMessage ?? (savedProfileOnly
                      ? canCheckProfile ? "Checks the saved Codex CLI and key only." : "Endpoint unverified. No readiness check available."
                      : "Ready to verify endpoint connectivity.")}
                  </span>
                  <button
                    type="button"
                    className="co-btn"
                    disabled={busy || (savedProfileOnly && !canCheckProfile)}
                    onClick={() => void handleTestConnection(provider)}
                  >
                    {savedProfileOnly ? "Check saved profile" : provider.connectionStatus === "testing" ? "Testing…" : "Test Connection"}
                  </button>
                </div>
              </div>
            );
          })}
        </div>
      </div>

      {/* BYO-Sub Section */}
      <div className="co-subsection" aria-label="BYO-Sub Subscription Accounts">
        <div className="co-subhead">
          <h3>BYO-Sub (Bring Your Own Subscription)</h3>
          <span className="co-chip">Unverified quotas report Unknown (never 0%)</span>
        </div>

        <div className="co-provider-stack">
          {byoSub.map((account) => {
            const result = pacingResults[account.id];
            const currentResult = result?.snapshot === account ? result : undefined;
            const applied = currentResult?.error === null;
            const policyId = `co-sub-policy-${account.id}`;
            const cap5hId = `co-sub-5h-${account.id}`;
            const cap7dId = `co-sub-7d-${account.id}`;

            return (
              <div
                key={account.id}
                className="co-provider-card"
                data-account-id={account.id}
              >
                <div className="co-provider-head">
                  <div className="co-provider-title">
                    <span className="co-strong">{account.label}</span>
                    <span className="co-chip co-mono">burn: {account.burnPolicy}</span>
                  </div>
                  <label className="co-toggle-label">
                    <input
                      type="checkbox"
                      checked={account.pacingEnabled}
                      onChange={(e) =>
                        handleUpdateByoSub(account.id, { pacingEnabled: e.target.checked })
                      }
                    />
                    <span className="co-small">
                      {applied ? "Pacing" : "Draft pacing"} {account.pacingEnabled ? "On" : "Off"}
                    </span>
                  </label>
                </div>

                <div className="co-field-grid">
                  <div className="co-field">
                    <label htmlFor={policyId}>Burn Policy</label>
                    <select
                      id={policyId}
                      value={account.burnPolicy}
                      onChange={(e) =>
                        handleUpdateByoSub(account.id, {
                          burnPolicy: e.target.value as BurnPolicy,
                        })
                      }
                      className="co-input"
                    >
                      {BURN_POLICY_OPTIONS.map((opt) => (
                        <option key={opt.value} value={opt.value}>
                          {opt.label}
                        </option>
                      ))}
                    </select>
                  </div>

                  <div className="co-field">
                    <label htmlFor={cap5hId}>5h Quota Cap (%)</label>
                    <input
                      id={cap5hId}
                      type="number"
                      min={1}
                      max={100}
                      value={account.fiveHourCapPct}
                      onChange={(e) =>
                        handleUpdateByoSub(account.id, {
                          fiveHourCapPct: Number(e.target.value),
                        })
                      }
                      className="co-input co-mono"
                    />
                  </div>

                  <div className="co-field">
                    <label htmlFor={cap7dId}>7d Quota Cap (%)</label>
                    <input
                      id={cap7dId}
                      type="number"
                      min={1}
                      max={100}
                      value={account.sevenDayCapPct}
                      onChange={(e) =>
                        handleUpdateByoSub(account.id, {
                          sevenDayCapPct: Number(e.target.value),
                        })
                      }
                      className="co-input co-mono"
                    />
                  </div>

                  <div className="co-field">
                    <span className="co-field-label">Observed Usage (5h / 7d)</span>
                    <div className="co-observed-readout co-mono">
                      <span>5h: {formatObservedQuotaPct(account.observedFiveHourPct)}</span>
                      <span>·</span>
                      <span>7d: {formatObservedQuotaPct(account.observedSevenDayPct)}</span>
                    </div>
                  </div>
                </div>
                <div className="co-provider-foot">
                  <span className="co-chip" role="status">
                    {applied ? "Host applied" : "Draft / Pending Apply"}
                  </span>
                  {currentResult?.error && <span role="alert">{currentResult.error}</span>}
                  {!onApplyByoSub && <span className="co-small co-muted">{HOST_UNAVAILABLE}</span>}
                  <button
                    type="button"
                    className="co-btn"
                    disabled={!onApplyByoSub || busyAccounts[account.id] || applied}
                    onClick={() => void handleApplyPacing(account)}
                  >
                    Apply pacing settings
                  </button>                </div>
              </div>
            );
          })}
        </div>
      </div>
    </section>
  );
}
