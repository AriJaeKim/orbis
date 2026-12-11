import { resolveStorage, validateWallpaperDataUrl, type StorageLike } from "./themeStudioState";

export const COMPANION_STORAGE_KEY = "fw_companion_v1";
export const MAX_COMPANION_NAME_LEN = 40;
export const MAX_PERSONA_PROMPT_LEN = 600;
export const MAX_CHAT_HISTORY = 50;

export type CompanionMood = "happy" | "focused" | "sleepy" | "alert" | "calm";

export type CompanionAvatarId =
  | "sakura-anime"
  | "neon-cyber"
  | "cozy-cat-dev"
  | "zen-orb"
  | "custom";

export type CompanionProviderId =
  | "bonsai-local"
  | "claude"
  | "codex"
  | "codex-api-key"
  | "gemini";

export const COMPANION_AVATARS: readonly {
  id: Exclude<CompanionAvatarId, "custom">;
  label: string;
  tagline: string;
}[] = [
  { id: "sakura-anime", label: "Sakura (Anime)", tagline: "Blossom studio co-pilot" },
  { id: "neon-cyber", label: "Neon Cyber", tagline: "Visor-equipped telemetry scout" },
  { id: "cozy-cat-dev", label: "Cozy Cat-Ear Dev", tagline: "Late-night pairing buddy" },
  { id: "zen-orb", label: "Zen Orb", tagline: "Minimal Orbit ring spirit" },
] as const;

export const COMPANION_PROVIDERS: readonly {
  id: CompanionProviderId;
  label: string;
  local: boolean;
}[] = [
  { id: "bonsai-local", label: "Bonsai (Local)", local: true },
  { id: "claude", label: "Claude", local: false },
  { id: "codex", label: "Codex", local: false },
  { id: "codex-api-key", label: "Codex API Key", local: false },
  { id: "gemini", label: "Gemini", local: false },
] as const;

export const MOOD_LABELS: Record<CompanionMood, string> = {
  happy: "Cheering",
  focused: "Focused",
  sleepy: "Resting",
  alert: "Alert",
  calm: "Calm",
};

export interface CompanionTelemetry {
  /** Monotonically increasing identity for each independently produced telemetry snapshot. */
  snapshotId?: number;
  gateStatus?: "pass" | "fail" | "running" | "idle" | "unknown";
  activeAgents?: number;
  pacingMode?: "catch_up" | "even" | "burn" | "hold" | string | null;
  health?: "running" | "degraded" | "stale" | "unknown";
  errorCount?: number;
}

export interface CompanionMoodState {
  mood: CompanionMood;
  label: string;
  statusLine: string;
}

export interface CompanionAlertHoldState {
  active: boolean;
  lastSnapshotId: number | null;
  healthySnapshots: number;
  statusLine: string;
}

export interface CompanionAlertHoldUpdate {
  state: CompanionAlertHoldState;
  transition: "entered" | "cleared" | null;
}

export const INITIAL_COMPANION_ALERT_HOLD_STATE: CompanionAlertHoldState = {
  active: false,
  lastSnapshotId: null,
  healthySnapshots: 0,
  statusLine: "",
};

export type CompanionChatSource = "provider" | "offline-preview";

export interface CompanionMessage {
  id: string;
  role: "user" | "assistant";
  text: string;
  provider: CompanionProviderId;
  mood: CompanionMood;
  timestampIso: string;
  source?: CompanionChatSource;
}

export type CompanionDeliveryStatusKind = "idle" | "sending" | "preview" | "replied" | "error";

export interface CompanionDeliveryStatus {
  kind: CompanionDeliveryStatusKind;
  message: string;
}

export type CompanionDispatchResult =
  | {
      ok: true;
      mode: CompanionChatSource;
      userMessage: CompanionMessage;
      assistantMessage: CompanionMessage;
      usedOfflineFallback: boolean;
    }
  | {
      ok: false;
      mode: "provider";
      reason: "empty-reply" | "error";
      error: string;
      usedOfflineFallback: false;
    };

export interface CompanionConfig {
  /** Strictly opt-in: always OFF by default until the user enables it. */
  enabled: boolean;
  name: string;
  avatarId: CompanionAvatarId;
  customAvatarDataUrl: string | null;
  personaPrompt: string;
  provider: CompanionProviderId;
}

export type CompanionSendMessageCallback = (
  text: string,
  personaPrompt: string,
  provider: CompanionProviderId,
) => Promise<string> | string;

export const DEFAULT_COMPANION_CONFIG: CompanionConfig = {
  enabled: false,
  name: "Sakura",
  avatarId: "sakura-anime",
  customAvatarDataUrl: null,
  personaPrompt:
    "Warm, concise Fleet Watch co-pilot who celebrates passing CORE gates, stays focused during active runs, and flags quota holds calmly.",
  provider: "bonsai-local",
};

const AVATAR_ID_SET = new Set<string>(["sakura-anime", "neon-cyber", "cozy-cat-dev", "zen-orb", "custom"]);
const PROVIDER_ID_SET = new Set<string>(COMPANION_PROVIDERS.map((p) => p.id));

export function getProviderLabel(provider: CompanionProviderId): string {
  return COMPANION_PROVIDERS.find((p) => p.id === provider)?.label ?? "Bonsai (Local)";
}

/**
 * Derive live companion expression & status line from real Fleet Watch telemetry.
 * Priority: alert (failure/stale) -> sleepy (quota HOLD) -> focused (agents running)
 * -> happy (CORE pass) -> calm (confirmed idle or unavailable telemetry).
 */
export function deriveCompanionMood(
  telemetry: CompanionTelemetry = {},
  alertHold?: CompanionAlertHoldState,
): CompanionMoodState {
  if (alertHold?.active && !isCompanionAlert(telemetry)) {
    return { mood: "alert", label: MOOD_LABELS.alert, statusLine: alertHold.statusLine };
  }

  const { gateStatus: gate, activeAgents, errorCount, health } = telemetry;
  const hasActiveAgents = activeAgents !== undefined && Number.isInteger(activeAgents) && activeAgents > 0;
  const hasErrors = errorCount !== undefined && Number.isInteger(errorCount) && errorCount > 0;
  const pacing = typeof telemetry.pacingMode === "string" ? telemetry.pacingMode.trim().toLowerCase() : "";

  if (gate === "fail" || hasErrors || health === "stale") {
    const detail =
      gate === "fail"
        ? "CORE gate failed — inspect logs before merging."
        : hasErrors
          ? `${errorCount} telemetry warning${errorCount === 1 ? "" : "s"} active.`
          : "Telemetry signal is stale — check daemon health.";
    return { mood: "alert", label: MOOD_LABELS.alert, statusLine: detail };
  }

  if (pacing === "hold") {
    return {
      mood: "sleepy",
      label: MOOD_LABELS.sleepy,
      statusLine: "Quota is on HOLD — resting until the next budget window.",
    };
  }

  if (gate === "running" || hasActiveAgents) {
    const detail =
      hasActiveAgents
        ? `Locked in — monitoring ${activeAgents} active agent${activeAgents === 1 ? "" : "s"}.`
        : "Focused — CORE verification gate is running.";
    return { mood: "focused", label: MOOD_LABELS.focused, statusLine: detail };
  }

  if (gate === "pass") {
    return {
      mood: "happy",
      label: MOOD_LABELS.happy,
      statusLine: "CORE passed! Cheering on a clean green check.",
    };
  }

  const confirmedIdle = gate === "idle" && activeAgents === 0 && errorCount === 0 && health !== "unknown";
  return {
    mood: "calm",
    label: MOOD_LABELS.calm,
    statusLine: confirmedIdle ? "All quiet on deck — ready whenever you are." : "Telemetry unavailable",
  };
}

function isCompanionAlert(telemetry: CompanionTelemetry): boolean {
  return telemetry.gateStatus === "fail" || (telemetry.errorCount ?? 0) > 0 || telemetry.health === "stale";
}

function isHealthyCompanionSnapshot(telemetry: CompanionTelemetry): boolean {
  return (
    (telemetry.gateStatus === "pass" || telemetry.gateStatus === "idle") &&
    telemetry.errorCount === 0 &&
    (telemetry.health === undefined || telemetry.health === "running")
  );
}

/**
 * Enter alert state immediately and require two distinct, newer healthy snapshots to clear it.
 * Snapshot IDs are monotonic so rerenders, duplicate delivery, and out-of-order replay are ignored.
 */
export function advanceCompanionAlertHold(
  current: CompanionAlertHoldState,
  telemetry: CompanionTelemetry = {},
): CompanionAlertHoldUpdate {
  const snapshotId = telemetry.snapshotId;
  const hasNewSnapshot = Number.isSafeInteger(snapshotId) && (current.lastSnapshotId === null || snapshotId! > current.lastSnapshotId);
  const lastSnapshotId = hasNewSnapshot ? snapshotId! : current.lastSnapshotId;

  if (isCompanionAlert(telemetry)) {
    const mood = deriveCompanionMood(telemetry);
    return {
      state: { active: true, lastSnapshotId, healthySnapshots: 0, statusLine: mood.statusLine },
      transition: current.active ? null : "entered",
    };
  }

  if (!current.active || !hasNewSnapshot) {
    return {
      state: { ...current, lastSnapshotId },
      transition: null,
    };
  }

  const healthySnapshots = isHealthyCompanionSnapshot(telemetry) ? current.healthySnapshots + 1 : 0;
  if (healthySnapshots >= 2) {
    return {
      state: { active: false, lastSnapshotId, healthySnapshots: 0, statusLine: "" },
      transition: "cleared",
    };
  }

  return {
    state: { ...current, lastSnapshotId, healthySnapshots },
    transition: null,
  };
}

export function normalizeCompanionConfig(raw: unknown): CompanionConfig {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
    return { ...DEFAULT_COMPANION_CONFIG };
  }
  const obj = raw as Record<string, unknown>;
  const enabled = obj.enabled === true;
  const name =
    typeof obj.name === "string" && obj.name.trim().length > 0
      ? obj.name.replace(/[\r\n\t]+/g, " ").trim().slice(0, MAX_COMPANION_NAME_LEN)
      : DEFAULT_COMPANION_CONFIG.name;

  let customAvatarDataUrl: string | null = null;
  if (typeof obj.customAvatarDataUrl === "string" && obj.customAvatarDataUrl.length > 0) {
    const check = validateWallpaperDataUrl(obj.customAvatarDataUrl);
    if (check.ok) customAvatarDataUrl = obj.customAvatarDataUrl.trim();
  }

  let avatarId: CompanionAvatarId =
    typeof obj.avatarId === "string" && AVATAR_ID_SET.has(obj.avatarId)
      ? (obj.avatarId as CompanionAvatarId)
      : DEFAULT_COMPANION_CONFIG.avatarId;
  if (avatarId === "custom" && !customAvatarDataUrl) {
    avatarId = DEFAULT_COMPANION_CONFIG.avatarId;
  }

  const personaPrompt =
    typeof obj.personaPrompt === "string" && obj.personaPrompt.trim().length > 0
      ? obj.personaPrompt.trim().slice(0, MAX_PERSONA_PROMPT_LEN)
      : DEFAULT_COMPANION_CONFIG.personaPrompt;

  const provider: CompanionProviderId =
    typeof obj.provider === "string" && PROVIDER_ID_SET.has(obj.provider)
      ? (obj.provider as CompanionProviderId)
      : DEFAULT_COMPANION_CONFIG.provider;

  return {
    enabled,
    name,
    avatarId,
    customAvatarDataUrl,
    personaPrompt,
    provider,
  };
}

export function loadCompanionConfig(storage?: StorageLike | null): CompanionConfig {
  const store = resolveStorage(storage);
  if (!store) return { ...DEFAULT_COMPANION_CONFIG };
  try {
    const raw = store.getItem(COMPANION_STORAGE_KEY);
    if (!raw) return { ...DEFAULT_COMPANION_CONFIG };
    return normalizeCompanionConfig(JSON.parse(raw));
  } catch {
    return { ...DEFAULT_COMPANION_CONFIG };
  }
}

export function saveCompanionConfig(config: CompanionConfig, storage?: StorageLike | null): boolean {
  const store = resolveStorage(storage);
  if (!store) return false;
  try {
    store.setItem(COMPANION_STORAGE_KEY, JSON.stringify(config));
    return true;
  } catch {
    return false;
  }
}

export type CompanionAction =
  | { type: "set_enabled"; enabled: boolean }
  | { type: "toggle_enabled" }
  | { type: "set_name"; name: string }
  | { type: "set_avatar"; avatarId: Exclude<CompanionAvatarId, "custom"> }
  | { type: "set_custom_avatar"; dataUrl: string }
  | { type: "clear_custom_avatar" }
  | { type: "set_persona_prompt"; personaPrompt: string }
  | { type: "set_provider"; provider: CompanionProviderId }
  | { type: "enable_sakura_pack" };

export function reduceCompanionConfig(state: CompanionConfig, action: CompanionAction): CompanionConfig {
  switch (action.type) {
    case "set_enabled":
      return { ...state, enabled: action.enabled };
    case "toggle_enabled":
      return { ...state, enabled: !state.enabled };
    case "set_name":
      return {
        ...state,
        name: action.name.replace(/[\r\n\t]+/g, " ").slice(0, MAX_COMPANION_NAME_LEN),
      };
    case "set_avatar":
      return { ...state, avatarId: action.avatarId };
    case "set_custom_avatar": {
      const check = validateWallpaperDataUrl(action.dataUrl);
      if (!check.ok) return state;
      return {
        ...state,
        avatarId: "custom",
        customAvatarDataUrl: action.dataUrl.trim(),
      };
    }
    case "clear_custom_avatar":
      return {
        ...state,
        avatarId: state.avatarId === "custom" ? "sakura-anime" : state.avatarId,
        customAvatarDataUrl: null,
      };
    case "set_persona_prompt":
      return {
        ...state,
        personaPrompt: action.personaPrompt.slice(0, MAX_PERSONA_PROMPT_LEN),
      };
    case "set_provider":
      return PROVIDER_ID_SET.has(action.provider) ? { ...state, provider: action.provider } : state;
    case "enable_sakura_pack":
      return {
        ...state,
        enabled: true,
        avatarId: "sakura-anime",
        name: state.name.trim() ? state.name : "Sakura",
      };
    default:
      return state;
  }
}

let chatMessageSeq = 0;

function formatProviderFailureReason(err: unknown): string {
  if (err instanceof Error) {
    const msg = err.message.trim();
    if (msg.length > 0) return msg;
  } else if (typeof err === "string" && err.trim().length > 0) {
    return err.trim();
  }
  return "request failed";
}

export function resolveCompanionDeliveryStatus(options: {
  hasProviderCallback: boolean;
  sending: boolean;
  provider: CompanionProviderId;
  deliveryStatus?: CompanionDeliveryStatus | null;
}): CompanionDeliveryStatus {
  const providerLabel = getProviderLabel(options.provider);
  if (options.sending) {
    return {
      kind: "sending",
      message: options.hasProviderCallback
        ? `Sending to ${providerLabel}…`
        : `Generating offline preview (${providerLabel})…`,
    };
  }
  if (options.deliveryStatus) {
    return options.deliveryStatus;
  }
  if (!options.hasProviderCallback) {
    return {
      kind: "idle",
      message: "Offline preview — no provider connected (0 provider calls).",
    };
  }
  return {
    kind: "idle",
    message: `Connected to ${providerLabel} — replies come from provider.`,
  };
}

export function buildOfflineCompanionReply(
  userText: string,
  config: CompanionConfig,
  moodState: CompanionMoodState,
): string {
  const providerLabel = getProviderLabel(config.provider);
  const trimmed = userText.trim();
  const displayName = config.name.trim() || "Companion";
  return `[${displayName} · ${providerLabel} offline preview] (${moodState.label}) ${moodState.statusLine} Received: "${trimmed}"`;
}

export async function dispatchCompanionChat(
  userText: string,
  config: CompanionConfig,
  moodState: CompanionMoodState,
  onSendMessage?: CompanionSendMessageCallback,
  nowIso: string = new Date().toISOString(),
): Promise<CompanionDispatchResult | null> {
  if (!config.enabled) return null;
  const trimmed = userText.trim();
  if (!trimmed) return null;

  chatMessageSeq += 1;
  const baseId = `${nowIso}-${chatMessageSeq}-${Math.abs(trimmed.length * 31)}`;
  const providerLabel = getProviderLabel(config.provider);

  if (onSendMessage) {
    let result: unknown;
    try {
      result = await onSendMessage(trimmed, config.personaPrompt, config.provider);
    } catch (err) {
      const detail = formatProviderFailureReason(err);
      return {
        ok: false,
        mode: "provider",
        reason: "error",
        error: `${providerLabel} could not deliver your message (${detail}). Your draft was kept — retry when ready.`,
        usedOfflineFallback: false,
      };
    }

    if (typeof result !== "string" || result.trim().length === 0) {
      return {
        ok: false,
        mode: "provider",
        reason: "empty-reply",
        error: `${providerLabel} returned an empty reply. Your draft was kept — retry when ready.`,
        usedOfflineFallback: false,
      };
    }

    const userMessage: CompanionMessage = {
      id: `u-${baseId}`,
      role: "user",
      text: trimmed,
      provider: config.provider,
      mood: moodState.mood,
      timestampIso: nowIso,
      source: "provider",
    };
    const assistantMessage: CompanionMessage = {
      id: `a-${baseId}`,
      role: "assistant",
      text: result.trim(),
      provider: config.provider,
      mood: moodState.mood,
      timestampIso: nowIso,
      source: "provider",
    };

    return {
      ok: true,
      mode: "provider",
      userMessage,
      assistantMessage,
      usedOfflineFallback: false,
    };
  }

  const userMessage: CompanionMessage = {
    id: `u-${baseId}`,
    role: "user",
    text: trimmed,
    provider: config.provider,
    mood: moodState.mood,
    timestampIso: nowIso,
    source: "offline-preview",
  };
  const assistantMessage: CompanionMessage = {
    id: `a-${baseId}`,
    role: "assistant",
    text: buildOfflineCompanionReply(trimmed, config, moodState),
    provider: config.provider,
    mood: moodState.mood,
    timestampIso: nowIso,
    source: "offline-preview",
  };

  return {
    ok: true,
    mode: "offline-preview",
    userMessage,
    assistantMessage,
    usedOfflineFallback: true,
  };
}
