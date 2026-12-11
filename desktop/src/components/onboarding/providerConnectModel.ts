
export const providerIds = ["claude", "codex", "gemini", "local"] as const;
export type ProviderId = typeof providerIds[number];
export type ProviderStatus = "connected" | "needs_sign_in" | "cli_missing" | "offline" | "unknown";
export type ProviderPlatform = "windows" | "macos" | "linux";

export interface ProviderObservation {
  status?: unknown;
  checkedAt?: unknown;
}

export interface ProviderConnectOptions {
  nowMs?: number;
  staleAfterMs?: number;
  futureSkewToleranceMs?: number;
  platform?: ProviderPlatform;
  localBackend?: LocalBackend;
}

export type ProviderObservations = Partial<Record<ProviderId, ProviderObservation>>;

const guides = {
  claude: { name: "Claude", command: "claude", instructions: "Follow the Claude CLI sign-in prompts.", key: "Anthropic API key" },
  codex: { name: "Codex", command: "codex login", instructions: "Follow the Codex CLI sign-in prompts.", key: "OpenAI API key" },
  gemini: { name: "Antigravity / Gemini", command: 'agy -p "/usage"', instructions: "Follow the Antigravity OAuth prompts.", key: "Gemini API key" },
  local: { name: "Local OpenAI-compatible server", command: undefined, instructions: undefined, key: "Server API key, if required" },
} satisfies Record<ProviderId, { name: string; command: string | undefined; instructions: string | undefined; key: string }>;

export type LocalBackend = "bonsai" | "ollama";

export type CliProviderId = Exclude<ProviderId, "local">;

export type ProviderNextActionConfig =
  | { provider: CliProviderId }
  | { provider: "local"; localBackend?: LocalBackend };

export type ProviderNextAction =
  | { kind: "setup"; provider: CliProviderId }
  | { kind: "sign_in"; command: string; instructions: string }
  | { kind: "refresh" }
  | { kind: "local_health"; backend: LocalBackend }
  | { kind: "local_configure" }
  | { kind: "ready" };

// Only known CLI providers can emit a host-handled setup or sign-in action.
const cliProviders: Record<CliProviderId, true> = {
  claude: true,
  codex: true,
  gemini: true,
};

export function resolveProviderNextAction(
  status: ProviderStatus,
  freshness: boolean,
  config: ProviderNextActionConfig,
): ProviderNextAction {
  if (freshness !== true) return { kind: "refresh" };

  const { provider } = config;
  if (status === "connected") return { kind: "ready" };
  if (provider === "local") {
    if (status !== "offline") return { kind: "refresh" };
    const backend = config.localBackend;
    return backend === "bonsai" || backend === "ollama"
      ? { kind: "local_health", backend }
      : { kind: "local_configure" };
  }

  if (status === "cli_missing" && Object.prototype.hasOwnProperty.call(cliProviders, provider)) {
    return { kind: "setup", provider };
  }
  if (status === "needs_sign_in" && Object.prototype.hasOwnProperty.call(cliProviders, provider)) {
    const { command, instructions } = guides[provider];
    return { kind: "sign_in", command, instructions };
  }
  return { kind: "refresh" };
}

const terminals: Record<ProviderPlatform, string> = {
  windows: "PowerShell",
  macos: "Terminal",
  linux: "your terminal",
};

// Accept only short, printable tokens. Reject invisible characters instead of
// stripping them into a token that could be mistaken for a valid status.
export function cleanToken(value: unknown, limit: number): string | undefined {
  if (typeof value !== "string") return undefined;
  let length = 0;
  for (const point of value) {
    if (++length > limit || /[\p{Cc}\p{Cf}\p{Cs}]/u.test(point)) return undefined;
  }
  return value;
}

function parseCheckedAt(value: unknown): number {
  const timestamp = cleanToken(value, 35);
  const match = timestamp?.match(/^(\d{4})-(0[1-9]|1[0-2])-(0[1-9]|[12]\d|3[01])T(?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d(?:\.\d{1,3})?(?:Z|[+-](?:[01]\d|2[0-3]):[0-5]\d)$/u);
  if (!timestamp || !match || match[0] !== timestamp) return NaN;

  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const leap = year % 4 === 0 && (year % 100 !== 0 || year % 400 === 0);
  const days = [31, leap ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
  return day <= days[month - 1] ? Date.parse(timestamp) : NaN;
}

function duration(value: number | undefined, fallback: number): number {
  if (value === undefined) return fallback;
  return Number.isSafeInteger(value) && value >= 0 ? value : NaN;
}

export function normalizeTimedStatus<T extends string>(
  observation: ProviderObservation | undefined,
  allowed: readonly T[],
  fallback: T,
  options: ProviderConnectOptions = {},
): T {
  const status = cleanToken(observation?.status, 16);
  if (!status || !(allowed as readonly string[]).includes(status)) return fallback;

  const checkedAt = parseCheckedAt(observation?.checkedAt);
  const now = options.nowMs ?? NaN;
  if (typeof now !== "number" || !Number.isSafeInteger(now)) return fallback;
  const staleAfter = duration(options.staleAfterMs, 5 * 60_000);
  const futureSkew = duration(options.futureSkewToleranceMs, 30_000);
  const age = now - checkedAt;
  return age >= -futureSkew && age <= staleAfter ? (status as T) : fallback;
}

export function normalizeProviderStatus(
  observation?: ProviderObservation,
  options: ProviderConnectOptions = {},
): ProviderStatus {
  return normalizeTimedStatus(observation, ["connected", "needs_sign_in", "cli_missing", "offline"], "unknown", options);
}

export function buildProviderConnectModel(
  observations: ProviderObservations = {},
  options: ProviderConnectOptions = {},
) {
  const platform = options.platform;
  const terminal = platform && Object.prototype.hasOwnProperty.call(terminals, platform)
    ? terminals[platform]
    : "your terminal";
  return providerIds.map((id) => {
    const status = normalizeProviderStatus(observations[id], options);
    const config: ProviderNextActionConfig = id === "local"
      ? { provider: id, localBackend: options.localBackend }
      : { provider: id };
    return {
      id,
      ...guides[id],
      terminal,
      status,
      nextAction: resolveProviderNextAction(status, status !== "unknown", config),
    };
  });
}
