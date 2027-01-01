
import { useEffect, useRef, useState } from "react";
import {
  buildProviderConnectModel,
  type CliProviderId,
  type LocalBackend,
  type ProviderConnectOptions,
  type ProviderId,
  type ProviderObservations,
  type ProviderPlatform,
  type ProviderStatus,
} from "./providerConnectModel";
import "./providerConnectCard.css";
import { startVisibleInterval } from "../../useIdlePreload";

type Action<T> = (value: T) => void | Promise<void>;

export interface ProviderConnectCardProps extends ProviderConnectOptions {
  observations?: ProviderObservations;
  // Refresh host-owned observations without launching a CLI or sending a model request.
  onRefreshStatus?: Action<ProviderId>;
  // Open host-owned CLI setup guidance without embedding external URLs in the local-only shell.
  onOpenSetup?: Action<CliProviderId>;
  onCheckLocalHealth?: Action<LocalBackend>;
  onConfigureLocal?: () => void | Promise<void>;
  onLaunchSignIn?: Action<ProviderId>;
  onCopyCommand?: Action<string>;
  onOpenKeyVault?: Action<ProviderId>;
}

const statusLabels: Record<ProviderStatus, string> = {
  connected: "Connected",
  needs_sign_in: "Sign-in required",
  cli_missing: "CLI missing",
  offline: "Offline",
  unknown: "Unknown",
};

const backendNames: Record<LocalBackend, string> = { bonsai: "Bonsai", ollama: "Ollama" };

function browserPlatform(): ProviderPlatform | undefined {
  const platform = typeof navigator === "undefined" ? "" : navigator.platform.toLowerCase();
  if (platform.startsWith("win")) return "windows";
  if (platform.startsWith("mac")) return "macos";
  if (platform.startsWith("linux")) return "linux";
  return undefined;
}

export function ProviderConnectCard({
  observations,
  nowMs,
  platform,
  staleAfterMs,
  futureSkewToleranceMs,
  localBackend,
  onRefreshStatus,
  onOpenSetup,
  onCheckLocalHealth,
  onConfigureLocal,
  onLaunchSignIn,
  onCopyCommand,
  onOpenKeyVault,
}: ProviderConnectCardProps) {
  const [clockMs, setClockMs] = useState(Date.now);
  const [statusMessage, setStatusMessage] = useState("");
  const [busy, setBusy] = useState(false);
  const inFlight = useRef(false);

  // eslint-disable-next-line no-restricted-syntax -- clock timer, stopped on cleanup or when the time is fixed.
  useEffect(() => {
    if (nowMs !== undefined) return;
    setClockMs(Date.now());
    return startVisibleInterval(() => setClockMs(Date.now()), 1_000);
  }, [nowMs]);

  async function run(action: () => void | Promise<void>, success: string) {
    if (inFlight.current) return;
    inFlight.current = true;
    setBusy(true);
    setStatusMessage("");
    try {
      await action();
      setStatusMessage(success);
    } catch {
      setStatusMessage("Could not complete the action. Try again.");
    } finally {
      inFlight.current = false;
      setBusy(false);
    }
  }

  const providers = buildProviderConnectModel(observations, {
    nowMs: nowMs === undefined ? clockMs : nowMs,
    platform: platform ?? browserPlatform(),
    localBackend,
    staleAfterMs,
    futureSkewToleranceMs,
  });

  return (
    <section className="provider-connect" aria-label="Provider connections">
      <h2>Provider connections</h2>
      <ul className="provider-connect__list">
        {providers.map(({ id, name, key, terminal, status, nextAction }) => (
          <li className="provider-connect__provider" key={id} aria-label={name}>
            <div className="provider-connect__heading">
              <h3>{name}</h3>
              <span>{statusLabels[status]}</span>
            </div>
            {nextAction.kind === "setup" && (
              <button type="button" disabled={busy || !onOpenSetup}
                onClick={() => onOpenSetup && void run(() => onOpenSetup(nextAction.provider), "Setup guide opened.")}>
                Set up {name} CLI
              </button>
            )}
            {nextAction.kind === "refresh" && (
              <button type="button" disabled={busy || !onRefreshStatus}
                onClick={() => onRefreshStatus && void run(() => onRefreshStatus(id), "Status refreshed.")}>
                Check connection
              </button>
            )}
            {nextAction.kind === "local_health" && (
              <button type="button" disabled={busy || !onCheckLocalHealth}
                onClick={() => onCheckLocalHealth && void run(
                  () => onCheckLocalHealth(nextAction.backend), "Local backend health checked.",
                )}>
                Check {backendNames[nextAction.backend]} health
              </button>
            )}
            {nextAction.kind === "local_configure" && (
              <button type="button" disabled={busy || !onConfigureLocal}
                onClick={() => onConfigureLocal && void run(onConfigureLocal, "Local settings opened.")}>
                Configure local inference
              </button>
            )}
            {nextAction.kind === "sign_in" && (
              <>
                <p>Run <code>{nextAction.command}</code> in {terminal}. {nextAction.instructions}</p>
                <p>{key}</p>
                <div className="provider-connect__actions">
                  <button type="button" disabled={busy || !onLaunchSignIn}
                    onClick={() => onLaunchSignIn && void run(() => onLaunchSignIn(id), "Sign-in flow opened.")}>
                    Sign in
                  </button>
                  <button type="button" disabled={busy}
                    onClick={() => void run(
                      () => onCopyCommand ? onCopyCommand(nextAction.command) : navigator.clipboard.writeText(nextAction.command),
                      "Command copied.",
                    )}>
                    Copy command
                  </button>
                  <button type="button" disabled={busy || !onOpenKeyVault}
                    onClick={() => onOpenKeyVault && void run(() => onOpenKeyVault(id), "Key vault opened.")}>
                    Use API Key (BYOK)
                  </button>
                </div>
              </>
            )}
          </li>
        ))}
      </ul>
      <p className="provider-connect__status" role="status" aria-live="polite" aria-atomic="true">
        {statusMessage}
      </p>
    </section>
  );
}
