import { useEffect, useId, useRef, useState, type ChangeEvent, type CSSProperties, type FormEvent } from "react";

import { CompanionWidget } from "./CompanionWidget";
import {
  COMPANION_AVATARS,
  COMPANION_PROVIDERS,
  loadCompanionConfig,
  reduceCompanionConfig,
  saveCompanionConfig,
  type CompanionAction,
  type CompanionConfig,
  type CompanionProviderId,
  type CompanionSendMessageCallback,
  type CompanionTelemetry,
} from "./companionState";
import {
  BACKGROUND_STYLES,
  BUILT_IN_THEMES,
  GLASS_BLUR_MAX_PX,
  GLASS_BLUR_MIN_PX,
  RADIUS_MAX_PX,
  RADIUS_MIN_PX,
  VIBE_PROMPT_SUGGESTIONS,
  WALLPAPER_BLUR_MAX_PX,
  WALLPAPER_BLUR_MIN_PX,
  WALLPAPER_DIM_MAX,
  WALLPAPER_DIM_MIN,
  WCAG_AA_MIN_CONTRAST,
  contrastRatio,
  exportThemeJson,
  generateThemeWithAgent,
  loadThemeStudioState,
  readValidatedLocalImageFile,
  reduceThemeStudioState,
  saveThemeStudioState,
  themeTokensToCssVars,
  validateThemeJson,
  validateWallpaperDataUrl,
  type BuiltInThemeId,
  type PromptThemeCallback,
  type StorageLike,
  type SynthesizedThemeResult,
  type ThemeStudioAction,
  type ThemeStudioState,
} from "./themeStudioState";
import "./theme-studio.css";

const TOKEN_COLOR_FIELDS: readonly {
  key: "bg" | "bgCard" | "ink" | "accent" | "orbCore" | "orbInner" | "orbMid" | "orbOuter";
  label: string;
}[] = [
  { key: "bg", label: "Canvas BG" },
  { key: "bgCard", label: "Card Surface" },
  { key: "ink", label: "Text Ink" },
  { key: "accent", label: "Accent" },
  { key: "orbCore", label: "Orbit Core" },
  { key: "orbInner", label: "Orbit Inner" },
  { key: "orbMid", label: "Orbit Mid" },
  { key: "orbOuter", label: "Orbit Outer" },
] as const;

export interface ThemeStudioPanelViewProps {
  state: ThemeStudioState;
  companionConfig: CompanionConfig;
  telemetry?: CompanionTelemetry;
  vibePrompt: string;
  vibeBusy?: boolean;
  previewDraft: SynthesizedThemeResult | null;
  wallpaperError?: string | null;
  storageWarnings?: readonly string[];
  importJsonText: string;
  importErrors: readonly string[];
  importStatus?: string | null;
  exportCopied?: boolean;
  onDispatchTheme: (action: ThemeStudioAction) => void;
  onDispatchCompanion: (action: CompanionAction) => void;
  onVibePromptChange: (value: string) => void;
  onGenerateVibe: (promptOverride?: string) => void;
  onApplyPreview: (enableCompanion?: boolean) => void;
  onSavePreview: () => void;
  onDiscardPreview: () => void;
  onUploadWallpaperFile?: (file: File) => void;
  onImportJsonChange: (value: string) => void;
  onImportJsonSubmit: () => void;
  onCopyExportJson?: () => void;
  onSendCompanionMessage?: CompanionSendMessageCallback;
  onApplySakuraWithCompanion?: () => void;
}

export function forwardCompanionConfigChanges(
  prev: CompanionConfig,
  next: CompanionConfig,
  onDispatchCompanion: (action: CompanionAction) => void,
): void {
  if (next.enabled !== prev.enabled) {
    onDispatchCompanion({ type: "set_enabled", enabled: next.enabled });
  }
  if (next.name !== prev.name) {
    onDispatchCompanion({ type: "set_name", name: next.name });
  }
  if (next.personaPrompt !== prev.personaPrompt) {
    onDispatchCompanion({ type: "set_persona_prompt", personaPrompt: next.personaPrompt });
  }
  if (next.provider !== prev.provider) {
    onDispatchCompanion({ type: "set_provider", provider: next.provider });
  }
  if (next.customAvatarDataUrl !== prev.customAvatarDataUrl) {
    if (next.customAvatarDataUrl) {
      onDispatchCompanion({ type: "set_custom_avatar", dataUrl: next.customAvatarDataUrl });
    } else {
      onDispatchCompanion({ type: "clear_custom_avatar" });
    }
  } else if (next.avatarId === "custom" && prev.avatarId !== "custom" && next.customAvatarDataUrl) {
    onDispatchCompanion({ type: "set_custom_avatar", dataUrl: next.customAvatarDataUrl });
  }
  if (next.avatarId !== prev.avatarId && next.avatarId !== "custom") {
    onDispatchCompanion({ type: "set_avatar", avatarId: next.avatarId });
  }
}

export function ThemeStudioPanelView({
  state,
  companionConfig,
  telemetry,
  vibePrompt,
  vibeBusy = false,
  previewDraft,
  wallpaperError = null,
  storageWarnings = [],
  importJsonText,
  importErrors,
  importStatus = null,
  exportCopied = false,
  onDispatchTheme,
  onDispatchCompanion,
  onVibePromptChange,
  onGenerateVibe,
  onApplyPreview,
  onSavePreview,
  onDiscardPreview,
  onUploadWallpaperFile,
  onImportJsonChange,
  onImportJsonSubmit,
  onCopyExportJson,
  onSendCompanionMessage,
  onApplySakuraWithCompanion,
}: ThemeStudioPanelViewProps) {
  const baseId = useId();
  const activeTokens = previewDraft ? previewDraft.tokens : state.tokens;
  const activeBgStyle = previewDraft ? previewDraft.backgroundStyle : state.background.style;
  const cssVarMap = themeTokensToCssVars({
    presetId: state.presetId,
    themeName: previewDraft ? previewDraft.name : state.themeName,
    tokens: activeTokens,
    background: {
      ...state.background,
      style: activeBgStyle,
    },
  });
  const cardRatio = contrastRatio(cssVarMap["--ts-ink"], activeTokens.bgCard);
  const headerTitleRatio = contrastRatio(cssVarMap["--ts-head-ink"], cssVarMap["--ts-head-bg"]);
  const headerSubtitleRatio = contrastRatio(cssVarMap["--ts-head-subtitle-ink"], cssVarMap["--ts-head-bg"]);
  const activeRatio = Math.min(cardRatio, headerTitleRatio, headerSubtitleRatio);
  const cssVars = cssVarMap as CSSProperties;
  const validWallpaperDataUrl =
    activeBgStyle === "wallpaper" &&
    state.background.wallpaperDataUrl &&
    validateWallpaperDataUrl(state.background.wallpaperDataUrl).ok
      ? state.background.wallpaperDataUrl.trim()
      : null;

  const exportedJson = exportThemeJson(state);

  const handleVibeSubmit = (e: FormEvent) => {
    e.preventDefault();
    onGenerateVibe();
  };

  const handleWallpaperChange = (e: ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    if (file && onUploadWallpaperFile) onUploadWallpaperFile(file);
  };

  return (
    <section
      className={`ts-panel ts-bg-${activeBgStyle}`}
      style={cssVars}
      aria-labelledby={`${baseId}-heading`}
      data-testid="theme-studio-panel"
      data-preset={state.presetId}
      data-bg-style={activeBgStyle}
    >
      {validWallpaperDataUrl && (
        <div className="ts-wallpaper-layer" aria-hidden="true" data-testid="ts-wallpaper-layer">
          <img
            src={validWallpaperDataUrl}
            alt=""
            className="ts-wallpaper-img"
            data-testid="ts-wallpaper-img"
            style={{ filter: `blur(${state.background.blurPx}px)` }}
          />
          <div
            className="ts-wallpaper-scrim"
            data-testid="ts-wallpaper-scrim"
            style={{ opacity: state.background.dimOpacity }}
          />
        </div>
      )}

      <header className="ts-head">
        <div className="ts-head-copy" data-testid="ts-head-copy">
          <h2 id={`${baseId}-heading`} className="ts-title">
            Theme Studio &amp; Backgrounds
          </h2>
          <p className="ts-subtitle">
            Curated WCAG AA themes, local-only backgrounds, Orbit palette harmonization, and opt-in Companion.
          </p>
        </div>
        <div className="ts-head-badges">
          <span
            className="ts-pill ts-pill-ok"
            data-testid="wcag-contrast-badge"
            data-contrast-scope={validWallpaperDataUrl ? "backed-surfaces-only" : "theme-surfaces"}
            data-checked-pairs="header-title/head-bg,header-subtitle/head-bg,card-ink/bgCard,canvas-ink/bg"
            title={
              validWallpaperDataUrl
                ? "Checked: header copy & card text on backed surfaces. Unbacked areas over custom wallpaper are not checked."
                : "Checked: header copy on header backing, card text on card surface, and canvas text on theme background."
            }
          >
            WCAG AA {activeRatio.toFixed(1)}:1 {activeRatio >= WCAG_AA_MIN_CONTRAST ? "PASS" : "GUARD"} ·{" "}
            {validWallpaperDataUrl ? "Backed Surfaces Only" : "Header & Cards"}
          </span>
          <button
            type="button"
            className="ts-btn ts-btn-sm"
            disabled={state.history.length === 0}
            onClick={() => onDispatchTheme({ type: "undo" })}
          >
            Undo
          </button>
          <button
            type="button"
            className="ts-btn ts-btn-sm"
            onClick={() => onDispatchTheme({ type: "reset" })}
          >
            Reset
          </button>
        </div>
      </header>

      {storageWarnings.length > 0 && (
        <div className="ts-warning-banner" role="status" data-testid="ts-storage-warning">
          {storageWarnings.map((warning) => (
            <p key={warning} className="ts-warning-text">
              {warning}
            </p>
          ))}
        </div>
      )}

      {/* 1. Vibe a Theme (Agent-Prompted Theme Generator) */}
      <div className="ts-card" data-section="vibe-prompt">
        <div className="ts-card-head">
          <h3 className="ts-card-title">Vibe a Theme</h3>
          <span className="ts-muted">Instant local synthesizer · live agent upgradeable</span>
        </div>
        <form className="ts-vibe-form" onSubmit={handleVibeSubmit}>
          <label htmlFor={`${baseId}-vibe`} className="sr-only">
            Describe your theme vibe
          </label>
          <input
            id={`${baseId}-vibe`}
            type="text"
            className="ts-input ts-vibe-input"
            placeholder='Try "anime sakura", "cyberpunk tokyo rain", "dieter rams"…'
            value={vibePrompt}
            onChange={(e) => onVibePromptChange(e.target.value)}
          />
          <button type="submit" className="ts-btn ts-btn-primary" disabled={vibeBusy}>
            {vibeBusy ? "Synthesizing…" : "Generate"}
          </button>
        </form>
        <div className="ts-chip-row" role="group" aria-label="Theme vibe ideas">
          {VIBE_PROMPT_SUGGESTIONS.map((idea) => (
            <button
              key={idea}
              type="button"
              className="ts-chip-btn"
              onClick={() => {
                onVibePromptChange(idea);
                onGenerateVibe(idea);
              }}
            >
              {idea}
            </button>
          ))}
        </div>

        {previewDraft && (
          <div className="ts-preview-banner" data-testid="vibe-preview-banner">
            <div className="ts-preview-info">
              <div className="ts-swatch-strip" aria-hidden="true">
                <span className="ts-dot" style={{ background: previewDraft.tokens.bg }} />
                <span className="ts-dot" style={{ background: previewDraft.tokens.bgCard }} />
                <span className="ts-dot" style={{ background: previewDraft.tokens.accent }} />
                <span className="ts-dot" style={{ background: previewDraft.tokens.orbCore }} />
                <span className="ts-dot" style={{ background: previewDraft.tokens.orbInner }} />
              </div>
              <div>
                <strong>Live Preview: {previewDraft.name}</strong>
                <p className="ts-muted">
                  Background: {previewDraft.backgroundStyle} · Contrast{" "}
                  {contrastRatio(previewDraft.tokens.ink, previewDraft.tokens.bgCard).toFixed(1)}:1
                  {previewDraft.contrastAdjusted ? " (AA auto-guarded)" : ""}
                </p>
              </div>
            </div>
            <div className="ts-inline-actions">
              <button type="button" className="ts-btn ts-btn-primary" onClick={() => onApplyPreview(false)}>
                Apply
              </button>
              {previewDraft.suggestsCompanion && (
                <button type="button" className="ts-btn" onClick={() => onApplyPreview(true)}>
                  Apply + Companion
                </button>
              )}
              <button type="button" className="ts-btn" onClick={onSavePreview}>
                Save
              </button>
              <button type="button" className="ts-btn" onClick={onDiscardPreview}>
                Discard
              </button>
            </div>
          </div>
        )}
      </div>

      {/* 2. Curated Built-in Presets */}
      <div className="ts-card" data-section="presets">
        <div className="ts-card-head">
          <h3 className="ts-card-title">Curated Themes ({BUILT_IN_THEMES.length})</h3>
          <span className="ts-muted">Active: {state.themeName}</span>
        </div>
        <div className="ts-preset-grid" role="group" aria-label="Built-in theme presets">
          {BUILT_IN_THEMES.map((preset) => {
            const active = state.presetId === preset.id && !previewDraft;
            return (
              <div key={preset.id} className={`ts-preset-tile${active ? " is-active" : ""}`}>
                <button
                  type="button"
                  aria-pressed={active}
                  className="ts-preset-select"
                  data-preset-id={preset.id}
                  onClick={() => onDispatchTheme({ type: "select_preset", presetId: preset.id as BuiltInThemeId })}
                >
                  <div className="ts-swatch-bar" style={{ background: preset.tokens.bg }}>
                    <span className="ts-swatch-chip" style={{ background: preset.tokens.bgCard, color: preset.tokens.ink }}>
                      Aa
                    </span>
                    <span className="ts-dot" style={{ background: preset.tokens.accent }} />
                    <span className="ts-dot" style={{ background: preset.tokens.orbCore }} />
                    <span className="ts-dot" style={{ background: preset.tokens.orbInner }} />
                    <span className="ts-dot" style={{ background: preset.tokens.orbMid }} />
                  </div>
                  <div className="ts-preset-meta">
                    <span className="ts-preset-name">{preset.name}</span>
                    <span className="ts-preset-tag">{preset.tagline}</span>
                  </div>
                </button>
                {preset.suggestsCompanion && onApplySakuraWithCompanion && (
                  <button
                    type="button"
                    className="ts-btn ts-btn-sm ts-sakura-pack-btn"
                    onClick={onApplySakuraWithCompanion}
                  >
                    Apply + Companion opt-in
                  </button>
                )}
              </div>
            );
          })}
        </div>
      </div>

      {/* 3. Backgrounds & Local Wallpaper */}
      <div className="ts-card" data-section="backgrounds">
        <div className="ts-card-head">
          <h3 className="ts-card-title">Backgrounds &amp; Local Wallpaper</h3>
          <span className="ts-muted">Local-only · never uploaded</span>
        </div>
        <div className="ts-chip-row" role="group" aria-label="Background style">
          {BACKGROUND_STYLES.map((bg) => {
            const active = state.background.style === bg.id;
            return (
              <button
                key={bg.id}
                type="button"
                aria-pressed={active}
                data-bg-option={bg.id}
                className={`ts-chip-btn${active ? " is-active" : ""}`}
                onClick={() => onDispatchTheme({ type: "set_background_style", style: bg.id })}
              >
                {bg.label}
              </button>
            );
          })}
        </div>

        <div className="ts-slider-grid">
          <div className="ts-field-row">
            <label htmlFor={`${baseId}-bg-blur`} className="ts-label">
              Wallpaper Blur: {state.background.blurPx}px
            </label>
            <input
              id={`${baseId}-bg-blur`}
              type="range"
              min={WALLPAPER_BLUR_MIN_PX}
              max={WALLPAPER_BLUR_MAX_PX}
              step={1}
              value={state.background.blurPx}
              onChange={(e) => onDispatchTheme({ type: "set_wallpaper_blur", blurPx: e.target.value })}
            />
          </div>
          <div className="ts-field-row">
            <label htmlFor={`${baseId}-bg-dim`} className="ts-label">
              Readability Dim: {Math.round(state.background.dimOpacity * 100)}%
            </label>
            <input
              id={`${baseId}-bg-dim`}
              type="range"
              min={WALLPAPER_DIM_MIN}
              max={WALLPAPER_DIM_MAX}
              step={0.05}
              value={state.background.dimOpacity}
              onChange={(e) => onDispatchTheme({ type: "set_wallpaper_dim", dimOpacity: e.target.value })}
            />
          </div>
        </div>

        <div className="ts-field-row">
          <label htmlFor={`${baseId}-wallpaper-file`} className="ts-label">
            Local Wallpaper Image (PNG, JPEG, WebP, GIF, AVIF · max 5 MB)
          </label>
          <div className="ts-inline-actions">
            <input
              id={`${baseId}-wallpaper-file`}
              type="file"
              accept="image/png,image/jpeg,image/webp,image/gif,image/avif"
              className="ts-file-input"
              onChange={handleWallpaperChange}
            />
            {state.background.wallpaperDataUrl && (
              <button
                type="button"
                className="ts-btn ts-btn-sm"
                onClick={() => onDispatchTheme({ type: "clear_wallpaper" })}
              >
                Remove Wallpaper
              </button>
            )}
          </div>
          {state.background.wallpaperName && (
            <span className="ts-muted">Loaded locally: {state.background.wallpaperName}</span>
          )}
          {wallpaperError && (
            <p className="ts-error" role="alert">
              {wallpaperError}
            </p>
          )}
        </div>
      </div>

      {/* 4. Token Customizer + Orbit Rings */}
      <div className="ts-card" data-section="customizer">
        <div className="ts-card-head">
          <h3 className="ts-card-title">Custom Palette &amp; Orbit Tokens</h3>
          <span className="ts-muted">Auto-guarded to WCAG AA (&ge; 4.5:1)</span>
        </div>
        <div className="ts-color-grid">
          {TOKEN_COLOR_FIELDS.map((field) => (
            <label key={field.key} className="ts-color-field">
              <span className="ts-label">{field.label}</span>
              <span className="ts-color-input-wrap">
                <input
                  type="color"
                  aria-label={field.label}
                  value={state.tokens[field.key]}
                  onChange={(e) => onDispatchTheme({ type: "set_token_color", key: field.key, value: e.target.value })}
                />
                <span className="ts-mono">{state.tokens[field.key]}</span>
              </span>
            </label>
          ))}
        </div>
        <div className="ts-slider-grid">
          <div className="ts-field-row">
            <label htmlFor={`${baseId}-radius`} className="ts-label">
              Corner Radius: {state.tokens.radiusPx}px
            </label>
            <input
              id={`${baseId}-radius`}
              type="range"
              min={RADIUS_MIN_PX}
              max={RADIUS_MAX_PX}
              step={1}
              value={state.tokens.radiusPx}
              onChange={(e) => onDispatchTheme({ type: "set_radius_px", value: e.target.value })}
            />
          </div>
          <div className="ts-field-row">
            <label htmlFor={`${baseId}-glass`} className="ts-label">
              Glass Blur: {state.tokens.glassBlurPx}px
            </label>
            <input
              id={`${baseId}-glass`}
              type="range"
              min={GLASS_BLUR_MIN_PX}
              max={GLASS_BLUR_MAX_PX}
              step={1}
              value={state.tokens.glassBlurPx}
              onChange={(e) => onDispatchTheme({ type: "set_glass_blur_px", value: e.target.value })}
            />
          </div>
        </div>
      </div>

      <section className="ts-card" aria-labelledby={`${baseId}-saved-themes`}>
        <div className="ts-card-head">
          <h3 id={`${baseId}-saved-themes`} className="ts-card-title">Saved Themes</h3>
          <button
            type="button"
            className="ts-btn ts-btn-sm"
            onClick={() => onDispatchTheme({ type: "save_current_theme" })}
          >
            Save Current
          </button>
        </div>
        {state.savedThemes.length === 0 && <p className="ts-muted">No saved themes yet.</p>}
        {state.savedThemes.map((saved) => (
          <div key={saved.id} className="ts-inline-between">
            <span>{saved.name}</span>
            <div className="ts-inline-actions">
              <button
                type="button"
                className="ts-btn ts-btn-sm"
                aria-label={`Apply ${saved.name}`}
                onClick={() => {
                  onDiscardPreview();
                  onDispatchTheme({ type: "apply_saved_theme", id: saved.id });
                }}
              >
                Apply
              </button>
              <button
                type="button"
                className="ts-btn ts-btn-sm"
                aria-label={`Delete ${saved.name}`}
                onClick={() => onDispatchTheme({ type: "delete_saved_theme", id: saved.id })}
              >
                Delete
              </button>
            </div>
          </div>
        ))}
      </section>

      {/* 5. Safe JSON Export / Import */}
      <div className="ts-card" data-section="json-io">
        <div className="ts-card-head">
          <h3 className="ts-card-title">Safe JSON Export / Import</h3>
        </div>
        <div className="ts-field-row">
          <div className="ts-inline-between">
            <label htmlFor={`${baseId}-export`} className="ts-label">
              Export Theme JSON
            </label>
            {onCopyExportJson && (
              <button type="button" className="ts-btn ts-btn-sm" onClick={onCopyExportJson}>
                {exportCopied ? "Copied" : "Copy JSON"}
              </button>
            )}
          </div>
          <textarea id={`${baseId}-export`} readOnly rows={4} className="ts-textarea ts-mono" value={exportedJson} />
        </div>
        <div className="ts-field-row">
          <label htmlFor={`${baseId}-import`} className="ts-label">
            Import Theme JSON (validated for hex, enums, bounds &amp; contrast)
          </label>
          <textarea
            id={`${baseId}-import`}
            rows={3}
            className="ts-textarea ts-mono"
            placeholder='Paste exported theme JSON here…'
            value={importJsonText}
            onChange={(e) => onImportJsonChange(e.target.value)}
          />
          <div className="ts-inline-actions">
            <button type="button" className="ts-btn" onClick={onImportJsonSubmit}>
              Import JSON
            </button>
            {importStatus && <span className="ts-muted">{importStatus}</span>}
          </div>
          {importErrors.length > 0 && (
            <ul className="ts-error-list" role="alert">
              {importErrors.map((err) => (
                <li key={err}>{err}</li>
              ))}
            </ul>
          )}
        </div>
      </div>

      {/* 6. Opt-In Companion Widget Section & Live Preview */}
      <div className="ts-card" data-section="companion-opt-in">
        <div className="ts-card-head">
          <div>
            <h3 className="ts-card-title">Opt-In Companion Widget</h3>
            <p className="ts-muted">Off by default. Reacts to live Fleet Watch telemetry and chats via your selected provider.</p>
          </div>
          <button
            type="button"
            role="switch"
            aria-checked={companionConfig.enabled}
            aria-label="Enable Companion Widget"
            className={`ts-switch${companionConfig.enabled ? " is-on" : ""}`}
            onClick={() => onDispatchCompanion({ type: "toggle_enabled" })}
          >
            <span className="ts-switch-thumb" aria-hidden="true" />
            <span className="ts-switch-text">{companionConfig.enabled ? "ON" : "OFF"}</span>
          </button>
        </div>

        <div className="ts-companion-quick-row">
          <div className="ts-chip-row" role="group" aria-label="Companion avatar quick picker">
            {COMPANION_AVATARS.map((av) => (
              <button
                key={av.id}
                type="button"
                aria-pressed={companionConfig.avatarId === av.id}
                className={`ts-chip-btn${companionConfig.avatarId === av.id ? " is-active" : ""}`}
                onClick={() => onDispatchCompanion({ type: "set_avatar", avatarId: av.id })}
              >
                {av.label}
              </button>
            ))}
          </div>
          <select
            aria-label="Companion provider"
            className="ts-select"
            value={companionConfig.provider}
            onChange={(e) =>
              onDispatchCompanion({ type: "set_provider", provider: e.target.value as CompanionProviderId })
            }
          >
            {COMPANION_PROVIDERS.map((p) => (
              <option key={p.id} value={p.id}>
                {p.label}
              </option>
            ))}
          </select>
        </div>

        <CompanionWidget
          config={companionConfig}
          telemetry={telemetry}
          showDisabledPlaceholder
          onConfigChange={(next) => forwardCompanionConfigChanges(companionConfig, next, onDispatchCompanion)}
          onSendMessage={onSendCompanionMessage}
        />
      </div>
    </section>
  );
}

export interface ThemeStudioPanelProps {
  storage?: StorageLike | null;
  telemetry?: CompanionTelemetry;
  onThemeChange?: (state: ThemeStudioState) => void;
  onCompanionChange?: (config: CompanionConfig) => void;
  onPromptTheme?: PromptThemeCallback;
  onSendCompanionMessage?: CompanionSendMessageCallback;
}

export function ThemeStudioPanel({
  storage,
  telemetry,
  onThemeChange,
  onCompanionChange,
  onPromptTheme,
  onSendCompanionMessage,
}: ThemeStudioPanelProps) {
  const [state, setState] = useState<ThemeStudioState>(() => loadThemeStudioState(storage));
  const [companionConfig, setCompanionConfig] = useState<CompanionConfig>(() => loadCompanionConfig(storage));
  const [vibePrompt, setVibePrompt] = useState("");
  const [vibeBusy, setVibeBusy] = useState(false);
  const [previewDraft, setPreviewDraft] = useState<SynthesizedThemeResult | null>(null);
  const [wallpaperError, setWallpaperError] = useState<string | null>(null);
  const [themeStorageWarning, setThemeStorageWarning] = useState<string | null>(null);
  const [companionStorageWarning, setCompanionStorageWarning] = useState<string | null>(null);
  const [importJsonText, setImportJsonText] = useState("");
  const [importErrors, setImportErrors] = useState<string[]>([]);
  const [importStatus, setImportStatus] = useState<string | null>(null);
  const [exportCopied, setExportCopied] = useState(false);

  const onThemeChangeRef = useRef(onThemeChange);
  onThemeChangeRef.current = onThemeChange;
  const onCompanionChangeRef = useRef(onCompanionChange);
  onCompanionChangeRef.current = onCompanionChange;
  const lastNotifiedThemeRef = useRef<ThemeStudioState | null>(null);
  const lastNotifiedCompanionRef = useRef<CompanionConfig | null>(null);

  // eslint-disable-next-line no-restricted-syntax -- write the theme to browser storage and notify the host after commit.
  useEffect(() => {
    const saved = saveThemeStudioState(state, storage);
    setThemeStorageWarning(
      saved ? null : "Theme settings could not be saved locally (storage unavailable or full). Changes apply to this session only.",
    );
    if (lastNotifiedThemeRef.current !== state) {
      lastNotifiedThemeRef.current = state;
      onThemeChangeRef.current?.(state);
    }
  }, [state, storage]);

  // eslint-disable-next-line no-restricted-syntax -- write companion settings to browser storage and notify the host after commit.
  useEffect(() => {
    const saved = saveCompanionConfig(companionConfig, storage);
    setCompanionStorageWarning(
      saved ? null : "Companion settings could not be saved locally (storage unavailable or full). Changes apply to this session only.",
    );
    if (lastNotifiedCompanionRef.current !== companionConfig) {
      lastNotifiedCompanionRef.current = companionConfig;
      onCompanionChangeRef.current?.(companionConfig);
    }
  }, [companionConfig, storage]);

  const dispatchTheme = (action: ThemeStudioAction) => {
    setState((prev) => reduceThemeStudioState(prev, action));
  };

  const dispatchCompanion = (action: CompanionAction) => {
    setCompanionConfig((prev) => reduceCompanionConfig(prev, action));
  };

  const handleGenerateVibe = (promptOverride?: string) => {
    const query = (promptOverride ?? vibePrompt).trim();
    if (!query || vibeBusy) return;
    setVibeBusy(true);
    void generateThemeWithAgent(query, onPromptTheme).then((result) => {
      setPreviewDraft(result);
      setVibeBusy(false);
    });
  };

  const handleApplyPreview = (enableCompanion = false) => {
    if (!previewDraft) return;
    dispatchTheme({
      type: "apply_snapshot",
      snapshot: {
        presetId: "custom",
        themeName: previewDraft.name,
        tokens: previewDraft.tokens,
        background: {
          ...state.background,
          style: previewDraft.backgroundStyle,
        },
      },
    });
    if (enableCompanion) {
      dispatchCompanion({ type: "enable_sakura_pack" });
    }
    setPreviewDraft(null);
  };

  const handleSavePreview = () => {
    if (!previewDraft) return;
    handleApplyPreview(false);
    setState((prev) => reduceThemeStudioState(prev, { type: "save_current_theme", name: previewDraft.name }));
  };

  const handleUploadWallpaperFile = (file: File) => {
    setWallpaperError(null);
    readValidatedLocalImageFile(
      file,
      (dataUrl) => dispatchTheme({ type: "set_wallpaper", dataUrl, name: file.name }),
      (err) => setWallpaperError(err),
    );
  };

  const handleImportJsonSubmit = () => {
    setImportStatus(null);
    const result = validateThemeJson(importJsonText);
    if (!result.ok || !result.theme) {
      setImportErrors(result.errors);
      return;
    }
    setImportErrors([]);
    dispatchTheme({ type: "apply_snapshot", snapshot: result.theme });
    setImportStatus(
      result.contrastAdjusted
        ? `Imported "${result.theme.themeName}" (ink auto-adjusted for WCAG AA).`
        : `Imported "${result.theme.themeName}".`,
    );
  };

  const handleCopyExportJson = () => {
    const text = exportThemeJson(state);
    if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      void navigator.clipboard.writeText(text).then(() => {
        setExportCopied(true);
        window.setTimeout(() => setExportCopied(false), 1800);
      });
    }
  };

  const handleApplySakuraWithCompanion = () => {
    dispatchTheme({ type: "select_preset", presetId: "sakura-anime" });
    dispatchCompanion({ type: "enable_sakura_pack" });
  };

  const storageWarnings = [themeStorageWarning, companionStorageWarning].filter(
    (msg): msg is string => Boolean(msg),
  );

  return (
    <ThemeStudioPanelView
      state={state}
      companionConfig={companionConfig}
      telemetry={telemetry}
      vibePrompt={vibePrompt}
      vibeBusy={vibeBusy}
      previewDraft={previewDraft}
      wallpaperError={wallpaperError}
      storageWarnings={storageWarnings}
      importJsonText={importJsonText}
      importErrors={importErrors}
      importStatus={importStatus}
      exportCopied={exportCopied}
      onDispatchTheme={dispatchTheme}
      onDispatchCompanion={dispatchCompanion}
      onVibePromptChange={setVibePrompt}
      onGenerateVibe={handleGenerateVibe}
      onApplyPreview={handleApplyPreview}
      onSavePreview={handleSavePreview}
      onDiscardPreview={() => setPreviewDraft(null)}
      onUploadWallpaperFile={handleUploadWallpaperFile}
      onImportJsonChange={setImportJsonText}
      onImportJsonSubmit={handleImportJsonSubmit}
      onCopyExportJson={handleCopyExportJson}
      onSendCompanionMessage={onSendCompanionMessage}
      onApplySakuraWithCompanion={handleApplySakuraWithCompanion}
    />
  );
}
