import { useEffect, useId, useState, type ChangeEvent, type FormEvent } from "react";

import {
  COMPANION_AVATARS,
  COMPANION_PROVIDERS,
  MAX_CHAT_HISTORY,
  MAX_COMPANION_NAME_LEN,
  MAX_PERSONA_PROMPT_LEN,
  INITIAL_COMPANION_ALERT_HOLD_STATE,
  advanceCompanionAlertHold,
  deriveCompanionMood,
  dispatchCompanionChat,
  getProviderLabel,
  loadCompanionConfig,
  reduceCompanionConfig,
  resolveCompanionDeliveryStatus,
  saveCompanionConfig,
  type CompanionAction,
  type CompanionAlertHoldState,
  type CompanionAvatarId,
  type CompanionConfig,
  type CompanionDeliveryStatus,
  type CompanionMessage,
  type CompanionMood,
  type CompanionProviderId,
  type CompanionSendMessageCallback,
  type CompanionTelemetry,
} from "./companionState";
import { readValidatedLocalImageFile, validateWallpaperDataUrl, type StorageLike } from "./themeStudioState";
import "./theme-studio.css";

export interface CompanionAvatarProps {
  avatarId: CompanionAvatarId;
  customAvatarDataUrl: string | null;
  mood: CompanionMood;
  name: string;
}

function MoodEyesAndMouth({ mood, accentColor }: { mood: CompanionMood; accentColor: string }) {
  switch (mood) {
    case "happy":
      return (
        <>
          <path d="M23 36 Q26 32 29 36" fill="none" stroke="#181226" strokeWidth="2.4" strokeLinecap="round" />
          <path d="M35 36 Q38 32 41 36" fill="none" stroke="#181226" strokeWidth="2.4" strokeLinecap="round" />
          <path d="M28 43 Q32 47 36 43" fill="none" stroke="#181226" strokeWidth="2.2" strokeLinecap="round" />
          <circle cx="22" cy="40" r="2.2" fill={accentColor} opacity="0.55" />
          <circle cx="42" cy="40" r="2.2" fill={accentColor} opacity="0.55" />
        </>
      );
    case "sleepy":
      return (
        <>
          <line x1="23" y1="36" x2="29" y2="36" stroke="#181226" strokeWidth="2.2" strokeLinecap="round" />
          <line x1="35" y1="36" x2="41" y2="36" stroke="#181226" strokeWidth="2.2" strokeLinecap="round" />
          <ellipse cx="32" cy="44" rx="2.5" ry="1.8" fill="#181226" opacity="0.7" />
          <text x="47" y="18" fontSize="9" fontWeight="700" fill={accentColor}>z</text>
          <text x="53" y="13" fontSize="7" fontWeight="700" fill={accentColor} opacity="0.8">z</text>
        </>
      );
    case "alert":
      return (
        <>
          <circle cx="26" cy="36" r="2.6" fill="#181226" />
          <circle cx="38" cy="36" r="2.6" fill="#181226" />
          <circle cx="26.8" cy="35" r="0.9" fill="#ffffff" />
          <circle cx="38.8" cy="35" r="0.9" fill="#ffffff" />
          <path d="M28 45 Q32 42 36 45" fill="none" stroke="#181226" strokeWidth="2.1" strokeLinecap="round" />
          <circle cx="52" cy="14" r="6" fill="#f2686b" />
          <text x="52" y="17.5" textAnchor="middle" fontSize="9" fontWeight="700" fill="#ffffff">!</text>
        </>
      );
    case "focused":
      return (
        <>
          <rect x="23" y="34" width="6" height="3.2" rx="1.5" fill="#181226" />
          <rect x="35" y="34" width="6" height="3.2" rx="1.5" fill="#181226" />
          <line x1="29" y1="43.5" x2="35" y2="43.5" stroke="#181226" strokeWidth="2" strokeLinecap="round" />
          <circle cx="52" cy="14" r="4" fill={accentColor} />
        </>
      );
    case "calm":
    default:
      return (
        <>
          <circle cx="26" cy="36" r="2.3" fill="#181226" />
          <circle cx="38" cy="36" r="2.3" fill="#181226" />
          <circle cx="26.7" cy="35.1" r="0.8" fill="#ffffff" />
          <circle cx="38.7" cy="35.1" r="0.8" fill="#ffffff" />
          <path d="M29 43 Q32 45.2 35 43" fill="none" stroke="#181226" strokeWidth="2" strokeLinecap="round" />
        </>
      );
  }
}

export function CompanionAvatar({ avatarId, customAvatarDataUrl, mood, name }: CompanionAvatarProps) {
  const safeCustomAvatarUrl =
    avatarId === "custom" && customAvatarDataUrl && validateWallpaperDataUrl(customAvatarDataUrl).ok
      ? customAvatarDataUrl.trim()
      : null;

  if (safeCustomAvatarUrl) {
    return (
      <img
        src={safeCustomAvatarUrl}
        alt={`${name} companion avatar`}
        className="cw-avatar-img"
        data-avatar="custom"
        data-mood={mood}
      />
    );
  }

  if (avatarId === "neon-cyber") {
    return (
      <svg
        viewBox="0 0 64 64"
        className="cw-avatar-svg"
        role="img"
        aria-label={`${name} Neon Cyber avatar (${mood})`}
        data-avatar="neon-cyber"
        data-mood={mood}
      >
        <rect width="64" height="64" rx="16" fill="#0d1128" />
        <circle cx="32" cy="34" r="21" fill="#1b2248" stroke="#22e6f5" strokeWidth="1.6" />
        <path d="M14 29 Q32 14 50 29 L48 22 Q32 9 16 22 Z" fill="#ff4fd8" opacity="0.85" />
        <rect x="17" y="29" width="30" height="11" rx="5.5" fill="#081326" stroke="#22e6f5" strokeWidth="1.6" />
        {mood === "sleepy" ? (
          <>
            <line x1="22" y1="34.5" x2="29" y2="34.5" stroke="#22e6f5" strokeWidth="2" strokeLinecap="round" />
            <line x1="35" y1="34.5" x2="42" y2="34.5" stroke="#22e6f5" strokeWidth="2" strokeLinecap="round" />
          </>
        ) : mood === "happy" ? (
          <>
            <path d="M22 35 Q25.5 31 29 35" fill="none" stroke="#22e6f5" strokeWidth="2.2" strokeLinecap="round" />
            <path d="M35 35 Q38.5 31 42 35" fill="none" stroke="#22e6f5" strokeWidth="2.2" strokeLinecap="round" />
          </>
        ) : (
          <>
            <circle cx="25.5" cy="34.5" r="2.4" fill={mood === "alert" ? "#f2686b" : "#22e6f5"} />
            <circle cx="38.5" cy="34.5" r="2.4" fill={mood === "alert" ? "#f2686b" : "#22e6f5"} />
          </>
        )}
        <path
          d={mood === "alert" ? "M27 47 Q32 44 37 47" : "M27 45 Q32 48 37 45"}
          fill="none"
          stroke="#9d6cff"
          strokeWidth="2"
          strokeLinecap="round"
        />
      </svg>
    );
  }

  if (avatarId === "cozy-cat-dev") {
    return (
      <svg
        viewBox="0 0 64 64"
        className="cw-avatar-svg"
        role="img"
        aria-label={`${name} Cozy Cat-Ear Dev avatar (${mood})`}
        data-avatar="cozy-cat-dev"
        data-mood={mood}
      >
        <rect width="64" height="64" rx="16" fill="#211815" />
        <polygon points="15,27 21,12 28,23" fill="#e3964a" />
        <polygon points="49,27 43,12 36,23" fill="#e3964a" />
        <polygon points="18,24 21.5,16 25.5,22.5" fill="#ffd9b3" />
        <polygon points="46,24 42.5,16 38.5,22.5" fill="#ffd9b3" />
        <circle cx="32" cy="36" r="18" fill="#f7e6d4" />
        <path d="M13 36 A19 19 0 0 1 51 36" fill="none" stroke="#5c4328" strokeWidth="3.2" />
        <rect x="10" y="31" width="5" height="11" rx="2.5" fill="#e3964a" />
        <rect x="49" y="31" width="5" height="11" rx="2.5" fill="#e3964a" />
        <MoodEyesAndMouth mood={mood} accentColor="#e3964a" />
      </svg>
    );
  }

  if (avatarId === "zen-orb") {
    const coreColor =
      mood === "alert"
        ? "#f2686b"
        : mood === "sleepy"
          ? "#94a3b8"
          : mood === "happy"
            ? "#ffd166"
            : mood === "focused"
              ? "#38d9c0"
              : "#7dd3fc";
    return (
      <svg
        viewBox="0 0 64 64"
        className="cw-avatar-svg"
        role="img"
        aria-label={`${name} Zen Orb avatar (${mood})`}
        data-avatar="zen-orb"
        data-mood={mood}
      >
        <rect width="64" height="64" rx="16" fill="#0d1522" />
        <circle cx="32" cy="32" r="24" fill="none" stroke="#33415c" strokeWidth="1.5" strokeDasharray="3 4" />
        <circle cx="32" cy="32" r="17" fill="none" stroke="#56b4e9" strokeWidth="1.8" opacity="0.75" />
        <circle cx="32" cy="32" r="10.5" fill={coreColor} />
        <circle cx="29" cy="29" r="3" fill="#ffffff" opacity="0.45" />
      </svg>
    );
  }

  // Default: "sakura-anime"
  return (
    <svg
      viewBox="0 0 64 64"
      className="cw-avatar-svg"
      role="img"
      aria-label={`${name} Sakura Anime avatar (${mood})`}
      data-avatar="sakura-anime"
      data-mood={mood}
    >
      <rect width="64" height="64" rx="16" fill="#231632" />
      <circle cx="32" cy="34" r="22" fill="#3a2352" />
      <path d="M13 33 Q15 14 32 14 Q49 14 51 33 L49 46 Q32 50 15 46 Z" fill="#f7b2d9" />
      <circle cx="32" cy="37" r="15.5" fill="#fff1f5" />
      <path d="M17 31 Q24 22 32 25 Q40 22 47 31 Q42 20 32 19 Q22 20 17 31 Z" fill="#ff8ac6" />
      {/* Sakura blossom hairpin */}
      <circle cx="44" cy="22" r="3.4" fill="#ffd166" />
      <circle cx="44" cy="18.2" r="2.2" fill="#ff8ac6" />
      <circle cx="47.4" cy="21" r="2.2" fill="#ff8ac6" />
      <circle cx="46.2" cy="25" r="2.2" fill="#ff8ac6" />
      <circle cx="41.6" cy="25" r="2.2" fill="#ff8ac6" />
      <circle cx="40.6" cy="21" r="2.2" fill="#ff8ac6" />
      <MoodEyesAndMouth mood={mood} accentColor="#ff8ac6" />
    </svg>
  );
}

export interface CompanionWidgetViewProps {
  config: CompanionConfig;
  telemetry?: CompanionTelemetry;
  alertHold?: CompanionAlertHoldState;
  messages: readonly CompanionMessage[];
  draftText: string;
  sending?: boolean;
  hasProviderCallback?: boolean;
  deliveryStatus?: CompanionDeliveryStatus | null;
  uploadError?: string | null;
  customizeOpen?: boolean;
  showDisabledPlaceholder?: boolean;
  onDraftChange: (value: string) => void;
  onSend: () => void;
  onDispatch: (action: CompanionAction) => void;
  onToggleCustomize?: () => void;
  onUploadAvatarFile?: (file: File) => void;
}

export function CompanionWidgetView({
  config,
  telemetry,
  alertHold,
  messages,
  draftText,
  sending = false,
  hasProviderCallback = false,
  deliveryStatus = null,
  uploadError = null,
  customizeOpen = false,
  showDisabledPlaceholder = false,
  onDraftChange,
  onSend,
  onDispatch,
  onToggleCustomize,
  onUploadAvatarFile,
}: CompanionWidgetViewProps) {
  const baseId = useId();
  const moodState = deriveCompanionMood(telemetry, alertHold);

  if (!config.enabled) {
    if (!showDisabledPlaceholder) return null;
    return (
      <aside className="cw-card cw-card-off" data-testid="companion-widget-disabled">
        <div className="cw-off-copy">
          <strong className="cw-title">Companion Widget is Off</strong>
          <p className="cw-sub">
            100% opt-in. Enable it above or apply the Sakura Studio pack to add an expressive telemetry co-pilot.
          </p>
        </div>
        <button
          type="button"
          className="ts-btn ts-btn-primary"
          onClick={() => onDispatch({ type: "set_enabled", enabled: true })}
        >
          Enable Companion
        </button>
      </aside>
    );
  }

  const displayName = config.name.trim() || "Companion";
  const providerLabel = getProviderLabel(config.provider);
  const personaSummary = config.personaPrompt.trim() || "None";
  const resolvedDeliveryStatus = resolveCompanionDeliveryStatus({
    hasProviderCallback,
    sending,
    provider: config.provider,
    deliveryStatus,
  });
  const handleSubmit = (e: FormEvent) => {
    e.preventDefault();
    onSend();
  };

  const handleFileChange = (e: ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    if (file && onUploadAvatarFile) onUploadAvatarFile(file);
  };

  return (
    <aside
      className={`cw-card cw-mood-${moodState.mood}`}
      aria-label={`${displayName} companion widget`}
      data-testid="companion-widget"
      data-mood={moodState.mood}
    >
      <header className="cw-header">
        <div className="cw-identity">
          <CompanionAvatar
            avatarId={config.avatarId}
            customAvatarDataUrl={config.customAvatarDataUrl}
            mood={moodState.mood}
            name={displayName}
          />
          <div className="cw-identity-meta">
            <div className="cw-name-row">
              <strong className="cw-title">{displayName}</strong>
              <span className={`cw-mood-pill cw-mood-pill-${moodState.mood}`} data-testid="companion-mood-pill">
                {moodState.label}
              </span>
            </div>
            <p className="cw-status-line" role="status" aria-live="polite" data-testid="companion-status-line">
              {moodState.statusLine}
            </p>
            <div className="cw-provider-row">
              <span className="cw-provider-pill" data-testid="companion-provider-pill">
                {providerLabel}
              </span>
              <span
                className={`cw-mode-pill ${hasProviderCallback ? "cw-mode-pill-live" : "cw-mode-pill-preview"}`}
                data-testid="companion-mode-pill"
              >
                {hasProviderCallback ? "Provider reply" : "Offline preview"}
              </span>
            </div>
          </div>
        </div>
        <div className="cw-header-actions">
          {onToggleCustomize && (
            <button
              type="button"
              className="ts-btn ts-btn-sm"
              aria-expanded={customizeOpen}
              onClick={onToggleCustomize}
            >
              {customizeOpen ? "Done" : "Customize"}
            </button>
          )}
          <button
            type="button"
            className="ts-btn ts-btn-sm"
            aria-label="Hide companion widget"
            onClick={() => onDispatch({ type: "set_enabled", enabled: false })}
          >
            Hide
          </button>
        </div>
      </header>

      {customizeOpen && (
        <div className="cw-customize" data-testid="companion-customize">
          <div className="ts-field-row">
            <label htmlFor={`${baseId}-name`} className="ts-label">
              Name
            </label>
            <input
              id={`${baseId}-name`}
              type="text"
              maxLength={MAX_COMPANION_NAME_LEN}
              className="ts-input"
              value={config.name}
              onChange={(e) => onDispatch({ type: "set_name", name: e.target.value })}
            />
          </div>

          <div className="ts-field-row">
            <label htmlFor={`${baseId}-provider`} className="ts-label">
              Provider
            </label>
            <select
              id={`${baseId}-provider`}
              className="ts-select"
              value={config.provider}
              onChange={(e) => onDispatch({ type: "set_provider", provider: e.target.value as CompanionProviderId })}
            >
              {COMPANION_PROVIDERS.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.label}
                </option>
              ))}
            </select>
          </div>

          <div className="ts-field-row">
            <span className="ts-label">Stylized Avatar</span>
            <div className="cw-avatar-grid" role="group" aria-label="Companion avatars">
              {COMPANION_AVATARS.map((av) => {
                const active = config.avatarId === av.id;
                return (
                  <button
                    key={av.id}
                    type="button"
                    aria-pressed={active}
                    className={`ts-chip-btn${active ? " is-active" : ""}`}
                    onClick={() => onDispatch({ type: "set_avatar", avatarId: av.id })}
                  >
                    {av.label}
                  </button>
                );
              })}
            </div>
          </div>

          <div className="ts-field-row">
            <label htmlFor={`${baseId}-avatar-file`} className="ts-label">
              Local Custom Avatar (never uploaded)
            </label>
            <div className="ts-inline-actions">
              <input
                id={`${baseId}-avatar-file`}
                type="file"
                accept="image/png,image/jpeg,image/webp,image/gif,image/avif"
                className="ts-file-input"
                onChange={handleFileChange}
              />
              {config.customAvatarDataUrl && (
                <button
                  type="button"
                  className="ts-btn ts-btn-sm"
                  onClick={() => onDispatch({ type: "clear_custom_avatar" })}
                >
                  Clear image
                </button>
              )}
            </div>
            {uploadError && (
              <p className="ts-error" role="alert">
                {uploadError}
              </p>
            )}
          </div>

          <div className="ts-field-row">
            <label htmlFor={`${baseId}-persona`} className="ts-label">
              Persona Prompt
            </label>
            <textarea
              id={`${baseId}-persona`}
              rows={2}
              maxLength={MAX_PERSONA_PROMPT_LEN}
              className="ts-textarea"
              value={config.personaPrompt}
              onChange={(e) => onDispatch({ type: "set_persona_prompt", personaPrompt: e.target.value })}
            />
          </div>
        </div>
      )}

      <div className="cw-chat-log" role="log" aria-label="Companion messages" data-testid="companion-chat-log">
        {messages.length === 0 ? (
          <p className="cw-empty">Ask {displayName} about pacing, active runs, or gate status.</p>
        ) : (
          messages.map((msg) => (
            <div key={msg.id} className={`cw-msg cw-msg-${msg.role}`} data-source={msg.source}>
              <div className="cw-msg-header">
                <span className="cw-msg-author">{msg.role === "user" ? "You" : displayName}</span>
                {msg.role === "assistant" && msg.source && (
                  <span
                    className={`cw-msg-source ${
                      msg.source === "offline-preview" ? "cw-msg-source-preview" : "cw-msg-source-provider"
                    }`}
                    data-testid="companion-msg-source"
                  >
                    {msg.source === "offline-preview" ? "Offline preview" : "Provider reply"}
                  </span>
                )}
              </div>
              <p className="cw-msg-text">{msg.text}</p>
            </div>
          ))
        )}
      </div>

      <div className="cw-composer-meta" data-testid="companion-composer-meta">
        <span className="cw-composer-provider" data-testid="companion-composer-provider">
          Provider: {providerLabel}
        </span>
        <span className="cw-composer-persona" data-testid="companion-composer-persona">
          Persona ({displayName}): {personaSummary}
        </span>
      </div>

      <form className="cw-chat-form" onSubmit={handleSubmit}>
        <label htmlFor={`${baseId}-chat`} className="sr-only">
          Message {displayName}
        </label>
        <input
          id={`${baseId}-chat`}
          type="text"
          className="ts-input cw-chat-input"
          placeholder={`Message ${displayName} (${providerLabel})…`}
          value={draftText}
          disabled={sending}
          onChange={(e) => onDraftChange(e.target.value)}
        />
        <button type="submit" className="ts-btn ts-btn-primary" disabled={sending || draftText.trim().length === 0}>
          {sending ? "Sending…" : "Send"}
        </button>
      </form>

      <p
        className={`cw-delivery-status cw-delivery-status-${resolvedDeliveryStatus.kind}`}
        role="status"
        aria-live="polite"
        aria-label="Companion delivery status"
        data-testid="companion-delivery-status"
      >
        {resolvedDeliveryStatus.message}
      </p>
    </aside>
  );
}

export interface CompanionWidgetProps {
  telemetry?: CompanionTelemetry;
  config?: CompanionConfig;
  onConfigChange?: (next: CompanionConfig) => void;
  onSendMessage?: CompanionSendMessageCallback;
  storage?: StorageLike | null;
  showDisabledPlaceholder?: boolean;
}

export function CompanionWidget({
  telemetry,
  config: controlledConfig,
  onConfigChange,
  onSendMessage,
  storage,
  showDisabledPlaceholder = false,
}: CompanionWidgetProps) {
  const [alertHold, setAlertHold] = useState<CompanionAlertHoldState>(() =>
    advanceCompanionAlertHold(INITIAL_COMPANION_ALERT_HOLD_STATE, telemetry).state,
  );
  const [internalConfig, setInternalConfig] = useState<CompanionConfig>(() => loadCompanionConfig(storage));
  const [messages, setMessages] = useState<CompanionMessage[]>([]);
  const [draftText, setDraftText] = useState("");
  const [sending, setSending] = useState(false);
  const [deliveryStatus, setDeliveryStatus] = useState<CompanionDeliveryStatus | null>(null);
  const [customizeOpen, setCustomizeOpen] = useState(false);
  const [uploadError, setUploadError] = useState<string | null>(null);

  const config = controlledConfig ?? internalConfig;
  const hasProviderCallback = Boolean(onSendMessage);

  // Delivery status describes the provider connection it was sent through.
  const [statusProviderCallback, setStatusProviderCallback] = useState(hasProviderCallback);
  if (statusProviderCallback !== hasProviderCallback) {
    setStatusProviderCallback(hasProviderCallback);
    setDeliveryStatus(null);
  }

  const [heldTelemetry, setHeldTelemetry] = useState(telemetry);
  if (heldTelemetry !== telemetry) {
    setHeldTelemetry(telemetry);
    setAlertHold(advanceCompanionAlertHold(alertHold, telemetry).state);
  }

  // eslint-disable-next-line no-restricted-syntax -- write committed settings to browser storage, including on mount.
  useEffect(() => {
    if (!controlledConfig) {
      saveCompanionConfig(internalConfig, storage);
    }
  }, [controlledConfig, internalConfig, storage]);

  const handleDispatch = (action: CompanionAction) => {
    const next = reduceCompanionConfig(config, action);
    if (controlledConfig) {
      onConfigChange?.(next);
    } else {
      setInternalConfig(next);
      onConfigChange?.(next);
    }
  };

  const handleSend = () => {
    const trimmed = draftText.trim();
    if (!trimmed || sending) return;
    setSending(true);
    setDeliveryStatus(null);
    const moodState = deriveCompanionMood(telemetry, alertHold);
    const providerLabel = getProviderLabel(config.provider);
    void dispatchCompanionChat(trimmed, config, moodState, onSendMessage)
      .then((result) => {
        if (!result) {
          return;
        }
        if (!result.ok) {
          setDeliveryStatus({ kind: "error", message: result.error });
          return;
        }
        setMessages((prev) => [...prev, result.userMessage, result.assistantMessage].slice(-MAX_CHAT_HISTORY));
        setDraftText("");
        setDeliveryStatus(
          result.mode === "offline-preview"
            ? {
                kind: "preview",
                message: `Offline preview reply generated (${providerLabel}). No provider was called.`,
              }
            : {
                kind: "replied",
                message: `Provider reply delivered by ${providerLabel}.`,
              },
        );
      })
      .finally(() => {
        setSending(false);
      });
  };

  const handleUploadAvatarFile = (file: File) => {
    setUploadError(null);
    readValidatedLocalImageFile(
      file,
      (dataUrl) => handleDispatch({ type: "set_custom_avatar", dataUrl }),
      (err) => setUploadError(err),
    );
  };

  return (
    <CompanionWidgetView
      config={config}
      telemetry={telemetry}
      alertHold={alertHold}
      messages={messages}
      draftText={draftText}
      sending={sending}
      hasProviderCallback={hasProviderCallback}
      deliveryStatus={deliveryStatus}
      uploadError={uploadError}
      customizeOpen={customizeOpen}
      showDisabledPlaceholder={showDisabledPlaceholder}
      onDraftChange={setDraftText}
      onSend={handleSend}
      onDispatch={handleDispatch}
      onToggleCustomize={() => setCustomizeOpen((prev) => !prev)}
      onUploadAvatarFile={handleUploadAvatarFile}
    />
  );
}
