// Shared types and defaults for Commercial Fleet Watch Desktop Slice 6:
// Layer-3 Turn Meter & Routing Receipts, Health Probe & Support Bundle, BYOK & BYO-Sub.
// Unknown numeric telemetry is always null (never 0).

export type TurnMeterDisplayMode = "compact_line" | "minimal_hud";

export interface TurnMeterSnapshot {
  turnId: string;
  harness: string;
  model: string;
  inputTokens: number | null;
  outputTokens: number | null;
  totalTokens: number | null;
  cacheHitPct: number | null;
  ramPct: number | null;
  latencyMs: number | null;
  costUsd: number | null;
  timestamp: string;
}

export type AdapterStatus = "active" | "standby" | "unavailable";

export interface HarnessAdapterCapability {
  id: string;
  name: string;
  status: AdapterStatus;
  turnMeter: boolean;
  routingReceipts: boolean;
  cacheTelemetry: boolean;
  byokSupported: boolean;
  protocol: string;
}

export type RoutingOutcome = "SelectorAccepted" | "Fallback" | "NoEligibleRoute";

export interface RoutingReceipt {
  id: string;
  timestamp: string;
  candidateOffered: string;
  outcome: RoutingOutcome;
  redactedReason: string;
  hostRevalidated: boolean;
}

export type ProbeReadiness = "READY" | "DEGRADED" | "STALE" | "UNKNOWN";
export type SubsystemStatus = "ok" | "warn" | "fail" | "blocked" | "unknown";
export type DaemonIpcFailureKind = "timeout" | "auth_refused" | "unreachable";

export interface DaemonIpcFailure {
  kind: DaemonIpcFailureKind;
  summary: string;
  remediation: string;
}

export const DAEMON_IPC_FAILURE_COPY: Record<
  DaemonIpcFailureKind,
  { title: string; summary: string; remediation: string }
> = {
  timeout: {
    title: "Daemon IPC timed out",
    summary: "Fleet Watch daemon did not respond before the probe deadline.",
    remediation: "Check whether the Fleet Watch daemon is busy or stalled, then restart the daemon and re-run the health probe.",
  },
  auth_refused: {
    title: "Daemon IPC authentication refused",
    summary: "Fleet Watch daemon rejected the local IPC session credentials.",
    remediation: "Re-authenticate or restart the Fleet Watch daemon to refresh local IPC credentials, then re-run the health probe.",
  },
  unreachable: {
    title: "Daemon IPC unreachable",
    summary: "Fleet Watch daemon is not reachable on the local IPC transport.",
    remediation: "Start the Fleet Watch daemon service and re-run the health probe.",
  },
};

export interface SubsystemCheck {
  id: string;
  name: string;
  status: SubsystemStatus;
  detail: string;
  latencyMs: number | null;
  dependsOnDaemon?: boolean;
}

export interface HealthProbeState {
  snapshotAgeS: number | null;
  maxSnapshotAgeS: number;
  subsystems: SubsystemCheck[];
  lastProbedAt: string | null;
  probing: boolean;
  ipcFailure?: DaemonIpcFailure | null;
}

export interface SupportBundleArtifact {
  id: string;
  filename: string;
  description: string;
  included: boolean;
  estimatedKb: number;
  redacted: boolean;
}

export interface SupportBundleDisposition {
  id: string;
  filename: string;
  disposition: "included" | "unavailable" | "withheld_redaction" | "deselected";
}

export interface SupportBundleManifest {
  status: "complete" | "partial";
  artifacts: SupportBundleDisposition[];
}

export type SupportBundleExportFailure = { error: string; manifest?: SupportBundleDisposition[] };

export type SupportBundleExportResult = {
  bundleName: string;
  exportedAt: string;
  includedFiles: string[];
  totalEstimatedKb: number;
  redacted: boolean;
  /** SHA-256 of the archive bytes, supplied by the native exporter. */
  sha256: string;
  sha256Verified: boolean;
} & (
  | { status: SupportBundleManifest["status"]; manifest: SupportBundleDisposition[] }
  | { status?: never; manifest?: never }
);

export type ByokProviderId =
  | "anthropic"
  | "openai"
  | "google_gemini"
  | "openrouter"
  | "local_custom";

export type ConnectionTestStatus = "unknown" | "idle" | "testing" | "ok" | "error";

export interface ByokProviderConfig {
  id: ByokProviderId;
  label: string;
  keyConfigured: boolean;
  /** Masked display hint only (e.g. "sk-...9a4f"). Never a raw API key. */
  maskedKeyHint: string | null;
  storageBackend: "os_keychain";
  baseUrl: string;
  dailySpendCapUsd: number | null;
  monthlySpendCapUsd: number | null;
  connectionStatus: ConnectionTestStatus;
  connectionMessage: string | null;
}

export type ByoSubAccountId = "claude_sub" | "codex_sub" | "gemini_sub";
export type BurnPolicy = "task_aligned" | "higher_effort" | "highest";

export interface ByoSubAccountConfig {
  id: ByoSubAccountId;
  label: string;
  pacingEnabled: boolean;
  burnPolicy: BurnPolicy;
  /** Configured 5h cap % (1..100). */
  fiveHourCapPct: number;
  /** Configured 7d cap % (1..100). */
  sevenDayCapPct: number;
  /** Live observed 5h usage %. Null means unverified/Unknown — never 0%. */
  observedFiveHourPct: number | null;
  /** Live observed 7d usage %. Null means unverified/Unknown — never 0%. */
  observedSevenDayPct: number | null;
}

export interface PersistedByokByoSubConfig {
  schemaVersion: 1;
  byok: Array<{
    id: ByokProviderId;
    keyConfigured: boolean;
    maskedKeyHint: string | null;
    baseUrl: string;
    dailySpendCapUsd: number | null;
    monthlySpendCapUsd: number | null;
  }>;
  byoSub: Array<{
    id: ByoSubAccountId;
    pacingEnabled: boolean;
    burnPolicy: BurnPolicy;
    fiveHourCapPct: number;
    sevenDayCapPct: number;
  }>;
}

export const DEFAULT_TURN_METER: TurnMeterSnapshot = {
  turnId: "turn-0482",
  harness: "Claude Code",
  model: "claude-sonnet-4-6",
  inputTokens: 18420,
  outputTokens: 1640,
  totalTokens: 20060,
  cacheHitPct: 78.4,
  ramPct: 61.2,
  latencyMs: 1420,
  costUsd: 0.042,
  timestamp: "2026-12-06T22:58:14Z",
};

export const DEFAULT_HARNESS_ADAPTERS: HarnessAdapterCapability[] = [
  {
    id: "claude-code",
    name: "Claude Code",
    status: "active",
    turnMeter: true,
    routingReceipts: true,
    cacheTelemetry: true,
    byokSupported: true,
    protocol: "hooks + jsonl",
  },
  {
    id: "codex",
    name: "Codex",
    status: "active",
    turnMeter: true,
    routingReceipts: true,
    cacheTelemetry: true,
    byokSupported: true,
    protocol: "exec + receipt",
  },
  {
    id: "antigravity",
    name: "Antigravity",
    status: "active",
    turnMeter: true,
    routingReceipts: true,
    cacheTelemetry: true,
    byokSupported: true,
    protocol: "acp-mcp",
  },
  {
    id: "freehand",
    name: "Freehand",
    status: "standby",
    turnMeter: true,
    routingReceipts: true,
    cacheTelemetry: false,
    byokSupported: true,
    protocol: "stdio-bridge",
  },
  {
    id: "opencode",
    name: "OpenCode",
    status: "standby",
    turnMeter: true,
    routingReceipts: true,
    cacheTelemetry: true,
    byokSupported: true,
    protocol: "openai-compat",
  },
  {
    id: "local-bonsai",
    name: "Local Bonsai",
    status: "active",
    turnMeter: true,
    routingReceipts: true,
    cacheTelemetry: true,
    byokSupported: false,
    protocol: "llama-server",
  },
];

export const DEFAULT_ROUTING_RECEIPTS: RoutingReceipt[] = [
  {
    id: "rcpt-901",
    timestamp: "2026-12-06T22:58:12Z",
    candidateOffered: "claude-sonnet-4-6 (sub)",
    outcome: "SelectorAccepted",
    redactedReason: "within_5h_pace_budget; host_policy_ok",
    hostRevalidated: true,
  },
  {
    id: "rcpt-900",
    timestamp: "2026-12-06T22:54:03Z",
    candidateOffered: "gpt-5.4-codex (sub)",
    outcome: "Fallback",
    redactedReason: "primary_window_near_cap -> fallback_local_bonsai",
    hostRevalidated: true,
  },
  {
    id: "rcpt-899",
    timestamp: "2026-12-06T22:47:41Z",
    candidateOffered: "openrouter/custom-tier",
    outcome: "NoEligibleRoute",
    redactedReason: "daily_spend_cap_reached; key_redacted",
    hostRevalidated: true,
  },
];

export const DEFAULT_SUBSYSTEM_CHECKS: SubsystemCheck[] = [
  { id: "daemon-ipc", name: "Daemon IPC", status: "ok", detail: "Named pipe responsive", latencyMs: 4, dependsOnDaemon: false },
  { id: "usage-ledger", name: "Usage Ledger", status: "ok", detail: "SQLite WAL synced", latencyMs: 9, dependsOnDaemon: true },
  { id: "gate-runner", name: "Gate Runner", status: "ok", detail: "Queue idle, 0 stuck", latencyMs: 12, dependsOnDaemon: true },
  { id: "tailscale", name: "Tailscale", status: "ok", detail: "Mesh peer reachable", latencyMs: 28, dependsOnDaemon: true },
  { id: "disk-headroom", name: "Disk Headroom", status: "ok", detail: "84.2 GB free (22%)", latencyMs: 3, dependsOnDaemon: false },
];

export const DEFAULT_HEALTH_PROBE_STATE: HealthProbeState = {
  snapshotAgeS: 14,
  maxSnapshotAgeS: 60,
  subsystems: DEFAULT_SUBSYSTEM_CHECKS,
  lastProbedAt: "2026-12-06T22:58:00Z",
  probing: false,
  ipcFailure: null,
};

export const DEFAULT_SUPPORT_ARTIFACTS: SupportBundleArtifact[] = [
  {
    id: "health-snapshot",
    filename: "health-probe.json",
    description: "Readiness state, snapshot age, and subsystem checks",
    included: true,
    estimatedKb: 12,
    redacted: true,
  },
  {
    id: "turn-meter",
    filename: "layer3-turn-meter.tail.jsonl",
    description: "Recent turn token, cache, latency, and RAM telemetry",
    included: true,
    estimatedKb: 38,
    redacted: true,
  },
  {
    id: "routing-receipts",
    filename: "routing-receipts.redacted.jsonl",
    description: "Host-revalidated routing outcomes with redacted reasons",
    included: true,
    estimatedKb: 24,
    redacted: true,
  },
  {
    id: "provider-config",
    filename: "provider-config.redacted.json",
    description: "Non-secret provider caps, burn policies, and base URLs",
    included: true,
    estimatedKb: 6,
    redacted: true,
  },
  {
    id: "daemon-logs",
    filename: "daemon-events.tail.log",
    description: "Last 200 sanitized daemon lifecycle lines",
    included: true,
    estimatedKb: 64,
    redacted: true,
  },
];

export const DEFAULT_BYOK_PROVIDERS: ByokProviderConfig[] = [
  {
    id: "anthropic",
    label: "Anthropic",
    keyConfigured: false,
    maskedKeyHint: null,
    storageBackend: "os_keychain",
    baseUrl: "",
    dailySpendCapUsd: 25,
    monthlySpendCapUsd: 250,
    connectionStatus: "idle",
    connectionMessage: null,
  },
  {
    id: "openai",
    label: "OpenAI",
    keyConfigured: false,
    maskedKeyHint: null,
    storageBackend: "os_keychain",
    baseUrl: "",
    dailySpendCapUsd: 25,
    monthlySpendCapUsd: 250,
    connectionStatus: "idle",
    connectionMessage: null,
  },
  {
    id: "google_gemini",
    label: "Google Gemini",
    keyConfigured: false,
    maskedKeyHint: null,
    storageBackend: "os_keychain",
    baseUrl: "",
    dailySpendCapUsd: 20,
    monthlySpendCapUsd: 200,
    connectionStatus: "idle",
    connectionMessage: null,
  },
  {
    id: "openrouter",
    label: "OpenRouter / OpenAI-Compatible",
    keyConfigured: false,
    maskedKeyHint: null,
    storageBackend: "os_keychain",
    baseUrl: "",
    dailySpendCapUsd: 15,
    monthlySpendCapUsd: 150,
    connectionStatus: "idle",
    connectionMessage: null,
  },
  {
    id: "local_custom",
    label: "Local / Custom Base URL",
    keyConfigured: false,
    maskedKeyHint: null,
    storageBackend: "os_keychain",
    baseUrl: "http://127.0.0.1:8080/v1",
    dailySpendCapUsd: null,
    monthlySpendCapUsd: null,
    connectionStatus: "idle",
    connectionMessage: null,
  },
];

export const DEFAULT_BYO_SUB_ACCOUNTS: ByoSubAccountConfig[] = [
  {
    id: "claude_sub",
    label: "Claude Pro/Max",
    pacingEnabled: true,
    burnPolicy: "task_aligned",
    fiveHourCapPct: 85,
    sevenDayCapPct: 90,
    observedFiveHourPct: null,
    observedSevenDayPct: null,
  },
  {
    id: "codex_sub",
    label: "Codex / ChatGPT",
    pacingEnabled: true,
    burnPolicy: "higher_effort",
    fiveHourCapPct: 80,
    sevenDayCapPct: 85,
    observedFiveHourPct: null,
    observedSevenDayPct: null,
  },
  {
    id: "gemini_sub",
    label: "Gemini / Antigravity",
    pacingEnabled: true,
    burnPolicy: "task_aligned",
    fiveHourCapPct: 85,
    sevenDayCapPct: 90,
    observedFiveHourPct: null,
    observedSevenDayPct: null,
  },
];
