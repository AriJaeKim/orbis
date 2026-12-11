export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

export const THEME_STUDIO_STORAGE_KEY = "fw_theme_studio_v1";
export const THEME_EXPORT_FORMAT_VERSION = 1;
export const WCAG_AA_MIN_CONTRAST = 4.5;
export const GUARD_LIGHT_INK = "#f4f6fb";
export const GUARD_DARK_INK = "#11131a";

export const RADIUS_MIN_PX = 4;
export const RADIUS_MAX_PX = 20;
export const GLASS_BLUR_MIN_PX = 0;
export const GLASS_BLUR_MAX_PX = 20;
export const WALLPAPER_BLUR_MIN_PX = 0;
export const WALLPAPER_BLUR_MAX_PX = 24;
export const WALLPAPER_DIM_MIN = 0;
export const WALLPAPER_DIM_MAX = 0.85;
export const MAX_WALLPAPER_BYTES = 5 * 1024 * 1024;
export const MAX_HISTORY_ENTRIES = 10;
export const MAX_SAVED_THEMES = 12;

export const ALLOWED_WALLPAPER_MIMES = [
  "image/png",
  "image/jpeg",
  "image/webp",
  "image/gif",
  "image/avif",
] as const;

export type AllowedWallpaperMime = (typeof ALLOWED_WALLPAPER_MIMES)[number];

export type BuiltInThemeId =
  | "obsidian"
  | "alabaster"
  | "midnight-neon"
  | "forest-calm"
  | "amber-terminal"
  | "sakura-anime"
  | "high-contrast";

export type BackgroundStyle = "solid" | "aurora" | "grid" | "starfield" | "wallpaper";

export const BACKGROUND_STYLES: readonly {
  id: BackgroundStyle;
  label: string;
  description: string;
}[] = [
  { id: "solid", label: "Solid", description: "Clean distraction-free matte canvas" },
  { id: "aurora", label: "Aurora", description: "Theme-harmonized soft radial mesh" },
  { id: "grid", label: "Grid", description: "Technical blueprint dot & coordinate grid" },
  { id: "starfield", label: "Starfield", description: "Deep space micro-star backdrop" },
  { id: "wallpaper", label: "Wallpaper", description: "Local-only image with blur & dim controls" },
] as const;

export interface ThemeTokens {
  bg: string;
  bgCard: string;
  ink: string;
  accent: string;
  orbCore: string;
  orbInner: string;
  orbMid: string;
  orbOuter: string;
  radiusPx: number;
  glassBlurPx: number;
}

export interface BackgroundConfig {
  style: BackgroundStyle;
  wallpaperDataUrl: string | null;
  wallpaperName: string | null;
  blurPx: number;
  dimOpacity: number;
}

export interface BuiltInThemePreset {
  id: BuiltInThemeId;
  name: string;
  tagline: string;
  polarity: "dark" | "light";
  defaultBackground: BackgroundStyle;
  suggestsCompanion?: boolean;
  tokens: ThemeTokens;
}

export interface ThemeSnapshot {
  presetId: BuiltInThemeId | "custom";
  themeName: string;
  tokens: ThemeTokens;
  background: BackgroundConfig;
}

export interface SavedCustomTheme {
  id: string;
  name: string;
  tokens: ThemeTokens;
  backgroundStyle: BackgroundStyle;
}

export interface ThemeStudioState extends ThemeSnapshot {
  savedThemes: SavedCustomTheme[];
  history: ThemeSnapshot[];
}

export interface ContrastGuardResult {
  tokens: ThemeTokens;
  adjusted: boolean;
  contrastBefore: number;
  contrastAfter: number;
  reason: string | null;
}

export interface WallpaperValidationResult {
  ok: boolean;
  mime?: AllowedWallpaperMime;
  estimatedBytes?: number;
  error?: string;
}

export interface ThemeJsonExport {
  formatVersion: number;
  name: string;
  presetId: BuiltInThemeId | "custom";
  tokens: ThemeTokens;
  background: BackgroundConfig;
}

export interface ThemeJsonValidationResult {
  ok: boolean;
  theme?: ThemeSnapshot;
  contrastAdjusted?: boolean;
  errors: string[];
}

export interface SynthesizedThemeResult {
  name: string;
  prompt: string;
  matchedVibe: string;
  tokens: ThemeTokens;
  backgroundStyle: BackgroundStyle;
  suggestsCompanion: boolean;
  contrastAdjusted: boolean;
  source: "local" | "agent";
}

export type PromptThemeCallback = (prompt: string) => Promise<Partial<ThemeTokens>>;

export const BUILT_IN_THEMES: readonly BuiltInThemePreset[] = [
  {
    id: "obsidian",
    name: "Obsidian",
    tagline: "Crisp dark charcoal with gold & cyan Orbit rings",
    polarity: "dark",
    defaultBackground: "aurora",
    tokens: {
      bg: "#0b0e14",
      bgCard: "#131822",
      ink: "#eef2f8",
      accent: "#38d9c0",
      orbCore: "#f0c14b",
      orbInner: "#38d9c0",
      orbMid: "#56b4e9",
      orbOuter: "#33415c",
      radiusPx: 12,
      glassBlurPx: 10,
    },
  },
  {
    id: "alabaster",
    name: "Alabaster",
    tagline: "Clean warm daylight studio with slate ink",
    polarity: "light",
    defaultBackground: "solid",
    tokens: {
      bg: "#f5f2eb",
      bgCard: "#ffffff",
      ink: "#161922",
      accent: "#0f766e",
      orbCore: "#0f766e",
      orbInner: "#2563eb",
      orbMid: "#b45309",
      orbOuter: "#64748b",
      radiusPx: 12,
      glassBlurPx: 6,
    },
  },
  {
    id: "midnight-neon",
    name: "Midnight Neon",
    tagline: "Deep indigo-black with electric cyan & magenta",
    polarity: "dark",
    defaultBackground: "grid",
    tokens: {
      bg: "#070816",
      bgCard: "#10122a",
      ink: "#f1f5ff",
      accent: "#22e6f5",
      orbCore: "#ff4fd8",
      orbInner: "#22e6f5",
      orbMid: "#9d6cff",
      orbOuter: "#383f78",
      radiusPx: 12,
      glassBlurPx: 14,
    },
  },
  {
    id: "forest-calm",
    name: "Forest Calm",
    tagline: "Deep pine & muted sage for quiet long sessions",
    polarity: "dark",
    defaultBackground: "aurora",
    tokens: {
      bg: "#0b1411",
      bgCard: "#12201b",
      ink: "#eaf4ee",
      accent: "#6ec99b",
      orbCore: "#95d5b2",
      orbInner: "#6ec99b",
      orbMid: "#52b788",
      orbOuter: "#2d4a3e",
      radiusPx: 12,
      glassBlurPx: 8,
    },
  },
  {
    id: "amber-terminal",
    name: "Amber Terminal",
    tagline: "Warm espresso shell with phosphor amber telemetry",
    polarity: "dark",
    defaultBackground: "grid",
    tokens: {
      bg: "#120d08",
      bgCard: "#1d150e",
      ink: "#f8ecd8",
      accent: "#f5a623",
      orbCore: "#ffb703",
      orbInner: "#f5a623",
      orbMid: "#e07a24",
      orbOuter: "#5c4328",
      radiusPx: 8,
      glassBlurPx: 2,
    },
  },
  {
    id: "sakura-anime",
    name: "Sakura Studio",
    tagline: "Dusk plum, blossom pink & starlight glow — pairs with Companion",
    polarity: "dark",
    defaultBackground: "starfield",
    suggestsCompanion: true,
    tokens: {
      bg: "#160f1e",
      bgCard: "#22172f",
      ink: "#fdf2f8",
      accent: "#ff8ac6",
      orbCore: "#ffd166",
      orbInner: "#ff8ac6",
      orbMid: "#c084fc",
      orbOuter: "#5a3d73",
      radiusPx: 16,
      glassBlurPx: 14,
    },
  },
  {
    id: "high-contrast",
    name: "High Contrast",
    tagline: "Pure black & razor borders for bright light / XREAL",
    polarity: "dark",
    defaultBackground: "solid",
    tokens: {
      bg: "#000000",
      bgCard: "#0a0a0a",
      ink: "#ffffff",
      accent: "#00f5d4",
      orbCore: "#ffff00",
      orbInner: "#00f5d4",
      orbMid: "#66ccff",
      orbOuter: "#ffffff",
      radiusPx: 6,
      glassBlurPx: 0,
    },
  },
] as const;

export const VIBE_PROMPT_SUGGESTIONS: readonly string[] = [
  "anime sakura",
  "cyberpunk tokyo rain",
  "cozy autumn library",
  "dieter rams",
  "forest matcha",
  "ocean midnight",
] as const;

const BUILT_IN_THEME_MAP: ReadonlyMap<BuiltInThemeId, BuiltInThemePreset> = new Map(
  BUILT_IN_THEMES.map((preset) => [preset.id, preset]),
);

const BACKGROUND_STYLE_SET = new Set<string>(BACKGROUND_STYLES.map((b) => b.id));
const COLOR_TOKEN_KEYS = [
  "bg",
  "bgCard",
  "ink",
  "accent",
  "orbCore",
  "orbInner",
  "orbMid",
  "orbOuter",
] as const;

const FORBIDDEN_CSS_PATTERN = /(?:[;{}<>]|url\s*\(|expression\s*\(|javascript:|@import|var\s*\()/i;
const STRICT_HEX_6 = /^#[0-9a-fA-F]{6}$/;
const STRICT_HEX_3 = /^#[0-9a-fA-F]{3}$/;

export function resolveStorage(explicit?: StorageLike | null): StorageLike | null {
  if (explicit !== undefined) return explicit;
  try {
    if (typeof globalThis !== "undefined" && "localStorage" in globalThis && globalThis.localStorage) {
      return globalThis.localStorage;
    }
  } catch {
    // Restricted storage environment (e.g., sandboxed iframe or SSR).
  }
  return null;
}

export function clampNumber(value: unknown, min: number, max: number, fallback: number): number {
  const num = typeof value === "number" ? value : typeof value === "string" && value.trim() !== "" ? Number(value) : NaN;
  if (!Number.isFinite(num)) return fallback;
  if (num < min) return min;
  if (num > max) return max;
  return num;
}

export function clampInt(value: unknown, min: number, max: number, fallback: number): number {
  return Math.round(clampNumber(value, min, max, fallback));
}

export function clampDimOpacity(value: unknown, fallback = 0.45): number {
  const clamped = clampNumber(value, WALLPAPER_DIM_MIN, WALLPAPER_DIM_MAX, fallback);
  return Math.round(clamped * 100) / 100;
}

export function normalizeHexColor(input: unknown): string | null {
  if (typeof input !== "string") return null;
  const trimmed = input.trim();
  if (FORBIDDEN_CSS_PATTERN.test(trimmed)) return null;
  if (STRICT_HEX_6.test(trimmed)) return trimmed.toLowerCase();
  if (STRICT_HEX_3.test(trimmed)) {
    const r = trimmed[1];
    const g = trimmed[2];
    const b = trimmed[3];
    return `#${r}${r}${g}${g}${b}${b}`.toLowerCase();
  }
  return null;
}

export function hexToRgb(hex: string): { r: number; g: number; b: number } | null {
  const normalized = normalizeHexColor(hex);
  if (!normalized) return null;
  const value = Number.parseInt(normalized.slice(1), 16);
  return {
    r: (value >> 16) & 0xff,
    g: (value >> 8) & 0xff,
    b: value & 0xff,
  };
}

function srgbChannelToLinear(channel255: number): number {
  const c = channel255 / 255;
  return c <= 0.04045 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4);
}

/** WCAG 2.1 relative luminance in [0, 1]. */
export function relativeLuminance(hex: string): number {
  const rgb = hexToRgb(hex);
  if (!rgb) return 0;
  const r = srgbChannelToLinear(rgb.r);
  const g = srgbChannelToLinear(rgb.g);
  const b = srgbChannelToLinear(rgb.b);
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

/** WCAG 2.1 contrast ratio in [1, 21]. */
export function contrastRatio(hexA: string, hexB: string): number {
  const lumA = relativeLuminance(hexA);
  const lumB = relativeLuminance(hexB);
  const lighter = Math.max(lumA, lumB);
  const darker = Math.min(lumA, lumB);
  return (lighter + 0.05) / (darker + 0.05);
}

/**
 * Guard a foreground ink color against an arbitrary surface hex color to WCAG AA (>= 4.5:1).
 * Auto-adjusts to crisp `#f4f6fb` or `#11131a` (falling back to `#ffffff`/`#000000`
 * only for exact mid-gray surfaces where neither off-white/off-black reaches 4.5:1).
 */
export function guardInkForSurface(
  ink: string,
  surface: string,
): { ink: string; adjusted: boolean; contrastBefore: number; contrastAfter: number } {
  const contrastBefore = contrastRatio(ink, surface);
  if (contrastBefore >= WCAG_AA_MIN_CONTRAST) {
    return {
      ink,
      adjusted: false,
      contrastBefore,
      contrastAfter: contrastBefore,
    };
  }

  const lightRatio = contrastRatio(GUARD_LIGHT_INK, surface);
  const darkRatio = contrastRatio(GUARD_DARK_INK, surface);
  let chosenInk = lightRatio >= darkRatio ? GUARD_LIGHT_INK : GUARD_DARK_INK;
  let contrastAfter = Math.max(lightRatio, darkRatio);

  if (contrastAfter < WCAG_AA_MIN_CONTRAST) {
    const pureWhiteRatio = contrastRatio("#ffffff", surface);
    const pureBlackRatio = contrastRatio("#000000", surface);
    chosenInk = pureWhiteRatio >= pureBlackRatio ? "#ffffff" : "#000000";
    contrastAfter = Math.max(pureWhiteRatio, pureBlackRatio);
  }

  return {
    ink: chosenInk,
    adjusted: true,
    contrastBefore,
    contrastAfter,
  };
}

/**
 * Composite a foreground hex color at `alpha` in [0, 1] over a background hex color in sRGB space.
 */
export function blendHexOver(foregroundHex: string, backgroundHex: string, alpha: number): string {
  const fg = hexToRgb(foregroundHex);
  const bg = hexToRgb(backgroundHex);
  if (!fg || !bg) {
    return normalizeHexColor(foregroundHex) ?? normalizeHexColor(backgroundHex) ?? "#000000";
  }
  const a = clampNumber(alpha, 0, 1, 1);
  const toHex = (value: number) => Math.round(value).toString(16).padStart(2, "0");
  const r = fg.r * a + bg.r * (1 - a);
  const g = fg.g * a + bg.g * (1 - a);
  const b = fg.b * a + bg.b * (1 - a);
  return `#${toHex(r)}${toHex(g)}${toHex(b)}`;
}

/**
 * Derive a muted header subtitle ink that preserves visual hierarchy when possible
 * while guaranteeing WCAG AA (>= 4.5:1) contrast against the header backing surface.
 */
export function guardSubtitleInk(headInkHex: string, headBgHex: string): string {
  const guardedHeadInk = guardInkForSurface(headInkHex, headBgHex).ink;
  const muted = blendHexOver(guardedHeadInk, headBgHex, 0.78);
  if (contrastRatio(muted, headBgHex) >= WCAG_AA_MIN_CONTRAST) {
    return muted;
  }
  return guardedHeadInk;
}

/**
 * Enforce WCAG AA (>= 4.5:1) text-on-card contrast.
 * Auto-adjusts `ink` to crisp `#f4f6fb` or `#11131a` (falling back to `#ffffff`/`#000000`
 * only for exact mid-gray cards where neither off-white/off-black reaches 4.5:1).
 */
export function enforceContrastGuard(tokens: ThemeTokens): ContrastGuardResult {
  const guarded = guardInkForSurface(tokens.ink, tokens.bgCard);
  if (!guarded.adjusted) {
    return {
      tokens: { ...tokens },
      adjusted: false,
      contrastBefore: guarded.contrastBefore,
      contrastAfter: guarded.contrastAfter,
      reason: null,
    };
  }

  return {
    tokens: { ...tokens, ink: guarded.ink },
    adjusted: true,
    contrastBefore: guarded.contrastBefore,
    contrastAfter: guarded.contrastAfter,
    reason: `Adjusted ink from ${tokens.ink} to ${guarded.ink} (${guarded.contrastBefore.toFixed(2)}:1 -> ${guarded.contrastAfter.toFixed(2)}:1 WCAG AA).`,
  };
}

/**
 * Pre-validate a local image File before invoking FileReader.
 * Rejects oversized or empty files and unsupported MIME types up front.
 */
export function validateLocalImageFile(file: Pick<File, "size" | "type">): WallpaperValidationResult {
  if (typeof file.size === "number" && file.size > MAX_WALLPAPER_BYTES) {
    const mb = (MAX_WALLPAPER_BYTES / (1024 * 1024)).toFixed(0);
    return { ok: false, error: `Local image exceeds the ${mb} MB size cap.` };
  }
  if (typeof file.size === "number" && file.size <= 0) {
    return { ok: false, error: "Image payload is empty." };
  }
  if (typeof file.type === "string" && file.type.trim().length > 0) {
    const mime = file.type.trim().toLowerCase();
    if (!ALLOWED_WALLPAPER_MIMES.includes(mime as AllowedWallpaperMime)) {
      return {
        ok: false,
        error: `Unsupported image MIME type "${mime}". Allowed: ${ALLOWED_WALLPAPER_MIMES.join(", ")}.`,
      };
    }
    return { ok: true, mime: mime as AllowedWallpaperMime, estimatedBytes: file.size };
  }
  return { ok: true, estimatedBytes: file.size };
}

/**
 * Validate a local image File up front (rejecting oversized files before invoking FileReader),
 * then read and validate the resulting raster data URL.
 */
export function readValidatedLocalImageFile(
  file: File,
  onValidDataUrl: (dataUrl: string) => void,
  onError: (message: string) => void,
): void {
  const precheck = validateLocalImageFile(file);
  if (!precheck.ok) {
    onError(precheck.error ?? "Invalid local image file.");
    return;
  }
  if (typeof FileReader === "undefined") {
    onError("Local file reader unavailable in this environment.");
    return;
  }
  const reader = new FileReader();
  reader.onload = () => {
    const dataUrl = typeof reader.result === "string" ? reader.result : "";
    const validation = validateWallpaperDataUrl(dataUrl);
    if (!validation.ok) {
      onError(validation.error ?? "Invalid local image file.");
      return;
    }
    onValidDataUrl(dataUrl);
  };
  reader.onerror = () => onError("Failed to read local image file.");
  reader.readAsDataURL(file);
}

/**
 * Strictly validate local-only `data:image/...;base64,...` wallpaper/avatar payloads.
 * Rejects external URLs, scripts, SVG data URLs, unsupported MIMEs, malformed base64/padding, and oversized payloads.
 */
export function validateWallpaperDataUrl(dataUrl: unknown): WallpaperValidationResult {
  if (typeof dataUrl !== "string") {
    return { ok: false, error: "Wallpaper must be a local image data URL." };
  }
  const trimmed = dataUrl.trim();
  if (!trimmed.startsWith("data:")) {
    return { ok: false, error: "Only local data: image URLs are allowed (never remote URLs)." };
  }
  if (FORBIDDEN_CSS_PATTERN.test(trimmed.slice(0, 64)) && !/^data:image\/[a-z]+;base64,/i.test(trimmed)) {
    return { ok: false, error: "Unsupported or unsafe data URL format." };
  }
  const headerMatch = trimmed.match(/^data:(image\/[a-z0-9.+-]+);base64,/i);
  if (!headerMatch) {
    return { ok: false, error: "Wallpaper must be a base64-encoded raster image data URL." };
  }
  const mime = headerMatch[1].toLowerCase();
  if (!ALLOWED_WALLPAPER_MIMES.includes(mime as AllowedWallpaperMime)) {
    return {
      ok: false,
      error: `Unsupported image MIME type "${mime}". Allowed: ${ALLOWED_WALLPAPER_MIMES.join(", ")}.`,
    };
  }
  const b64 = trimmed.slice(headerMatch[0].length);
  if (b64.length < 4) {
    return { ok: false, error: "Image payload is empty." };
  }
  if (b64.length % 4 !== 0 || !/^[A-Za-z0-9+/]+={0,2}$/.test(b64)) {
    return { ok: false, error: "Wallpaper base64 payload or padding is malformed." };
  }
  if (
    (b64.endsWith("==") && !/[AQgw]==$/.test(b64)) ||
    (!b64.endsWith("==") && b64.endsWith("=") && !/[AEIMQUYcgkosw048]=$/.test(b64))
  ) {
    return { ok: false, error: "Wallpaper base64 payload has non-zero padding bits." };
  }
  const padding = b64.endsWith("==") ? 2 : b64.endsWith("=") ? 1 : 0;
  const estimatedBytes = Math.floor((b64.length * 3) / 4) - padding;
  if (estimatedBytes <= 0) {
    return { ok: false, error: "Image payload is empty." };
  }
  if (estimatedBytes > MAX_WALLPAPER_BYTES) {
    const mb = (MAX_WALLPAPER_BYTES / (1024 * 1024)).toFixed(0);
    return { ok: false, error: `Local image exceeds the ${mb} MB size cap.` };
  }
  return { ok: true, mime: mime as AllowedWallpaperMime, estimatedBytes };
}

export function getBuiltInTheme(id: BuiltInThemeId): BuiltInThemePreset {
  return BUILT_IN_THEME_MAP.get(id) ?? BUILT_IN_THEMES[0];
}

export function createDefaultBackground(style: BackgroundStyle = "aurora"): BackgroundConfig {
  return {
    style,
    wallpaperDataUrl: null,
    wallpaperName: null,
    blurPx: 6,
    dimOpacity: 0.45,
  };
}

export function createDefaultThemeStudioState(): ThemeStudioState {
  const obsidian = getBuiltInTheme("obsidian");
  return {
    presetId: obsidian.id,
    themeName: obsidian.name,
    tokens: { ...obsidian.tokens },
    background: createDefaultBackground(obsidian.defaultBackground),
    savedThemes: [],
    history: [],
  };
}

function sanitizeLabel(value: unknown, fallback: string, maxLen = 48): string {
  if (typeof value !== "string") return fallback;
  const cleaned = value.replace(/[\r\n\t]+/g, " ").trim();
  if (!cleaned || FORBIDDEN_CSS_PATTERN.test(cleaned)) return fallback;
  return cleaned.slice(0, maxLen);
}

export function normalizeThemeTokens(raw: unknown, fallback: ThemeTokens = BUILT_IN_THEMES[0].tokens): ThemeTokens {
  const source = raw && typeof raw === "object" && !Array.isArray(raw) ? (raw as Record<string, unknown>) : {};
  const next: ThemeTokens = {
    bg: normalizeHexColor(source.bg) ?? fallback.bg,
    bgCard: normalizeHexColor(source.bgCard) ?? fallback.bgCard,
    ink: normalizeHexColor(source.ink) ?? fallback.ink,
    accent: normalizeHexColor(source.accent) ?? fallback.accent,
    orbCore: normalizeHexColor(source.orbCore) ?? fallback.orbCore,
    orbInner: normalizeHexColor(source.orbInner) ?? fallback.orbInner,
    orbMid: normalizeHexColor(source.orbMid) ?? fallback.orbMid,
    orbOuter: normalizeHexColor(source.orbOuter) ?? fallback.orbOuter,
    radiusPx: clampInt(source.radiusPx, RADIUS_MIN_PX, RADIUS_MAX_PX, fallback.radiusPx),
    glassBlurPx: clampInt(source.glassBlurPx, GLASS_BLUR_MIN_PX, GLASS_BLUR_MAX_PX, fallback.glassBlurPx),
  };
  return enforceContrastGuard(next).tokens;
}

export function normalizeBackgroundConfig(
  raw: unknown,
  fallback: BackgroundConfig = createDefaultBackground(),
): BackgroundConfig {
  const source = raw && typeof raw === "object" && !Array.isArray(raw) ? (raw as Record<string, unknown>) : {};
  const style: BackgroundStyle =
    typeof source.style === "string" && BACKGROUND_STYLE_SET.has(source.style)
      ? (source.style as BackgroundStyle)
      : fallback.style;
  let wallpaperDataUrl: string | null = null;
  if (typeof source.wallpaperDataUrl === "string" && source.wallpaperDataUrl.length > 0) {
    const check = validateWallpaperDataUrl(source.wallpaperDataUrl);
    wallpaperDataUrl = check.ok ? source.wallpaperDataUrl.trim() : null;
  }
  const wallpaperName =
    wallpaperDataUrl && typeof source.wallpaperName === "string"
      ? sanitizeLabel(source.wallpaperName, "Local wallpaper", 64)
      : null;

  return {
    style,
    wallpaperDataUrl,
    wallpaperName,
    blurPx: clampInt(source.blurPx, WALLPAPER_BLUR_MIN_PX, WALLPAPER_BLUR_MAX_PX, fallback.blurPx),
    dimOpacity: clampDimOpacity(source.dimOpacity, fallback.dimOpacity),
  };
}

function toSnapshot(state: ThemeSnapshot): ThemeSnapshot {
  return {
    presetId: state.presetId,
    themeName: state.themeName,
    tokens: { ...state.tokens },
    background: { ...state.background },
  };
}

export function normalizeThemeStudioState(raw: unknown): ThemeStudioState {
  const defaults = createDefaultThemeStudioState();
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return defaults;
  const obj = raw as Record<string, unknown>;
  const presetId: BuiltInThemeId | "custom" =
    typeof obj.presetId === "string" &&
    (obj.presetId === "custom" || BUILT_IN_THEME_MAP.has(obj.presetId as BuiltInThemeId))
      ? (obj.presetId as BuiltInThemeId | "custom")
      : defaults.presetId;
  const fallbackPreset = presetId === "custom" ? BUILT_IN_THEMES[0] : getBuiltInTheme(presetId);
  const tokens = normalizeThemeTokens(obj.tokens, fallbackPreset.tokens);
  const background = normalizeBackgroundConfig(obj.background, createDefaultBackground(fallbackPreset.defaultBackground));
  const themeName = sanitizeLabel(obj.themeName, fallbackPreset.name);

  const savedThemes: SavedCustomTheme[] = [];
  if (Array.isArray(obj.savedThemes)) {
    for (const item of obj.savedThemes.slice(0, MAX_SAVED_THEMES)) {
      if (!item || typeof item !== "object" || Array.isArray(item)) continue;
      const rec = item as Record<string, unknown>;
      const id = sanitizeLabel(rec.id, "", 40);
      const name = sanitizeLabel(rec.name, "", 48);
      if (!id || !name) continue;
      const bgStyle: BackgroundStyle =
        typeof rec.backgroundStyle === "string" && BACKGROUND_STYLE_SET.has(rec.backgroundStyle)
          ? (rec.backgroundStyle as BackgroundStyle)
          : "aurora";
      savedThemes.push({
        id,
        name,
        tokens: normalizeThemeTokens(rec.tokens, fallbackPreset.tokens),
        backgroundStyle: bgStyle,
      });
    }
  }

  return {
    presetId,
    themeName,
    tokens,
    background,
    savedThemes,
    history: [],
  };
}

export function loadThemeStudioState(storage?: StorageLike | null): ThemeStudioState {
  const store = resolveStorage(storage);
  if (!store) return createDefaultThemeStudioState();
  try {
    const raw = store.getItem(THEME_STUDIO_STORAGE_KEY);
    if (!raw) return createDefaultThemeStudioState();
    return normalizeThemeStudioState(JSON.parse(raw));
  } catch {
    return createDefaultThemeStudioState();
  }
}

export function saveThemeStudioState(state: ThemeStudioState, storage?: StorageLike | null): boolean {
  const store = resolveStorage(storage);
  if (!store) return false;
  try {
    const payload = {
      presetId: state.presetId,
      themeName: state.themeName,
      tokens: state.tokens,
      background: state.background,
      savedThemes: state.savedThemes.slice(0, MAX_SAVED_THEMES),
    };
    store.setItem(THEME_STUDIO_STORAGE_KEY, JSON.stringify(payload));
    return true;
  } catch {
    return false;
  }
}

export function exportThemeJson(state: ThemeSnapshot): string {
  const safeWallpaperDataUrl =
    state.background.wallpaperDataUrl && validateWallpaperDataUrl(state.background.wallpaperDataUrl).ok
      ? state.background.wallpaperDataUrl.trim()
      : null;
  const payload: ThemeJsonExport = {
    formatVersion: THEME_EXPORT_FORMAT_VERSION,
    name: state.themeName,
    presetId: state.presetId,
    tokens: { ...state.tokens },
    background: {
      style: state.background.style,
      wallpaperDataUrl: safeWallpaperDataUrl,
      wallpaperName: safeWallpaperDataUrl ? state.background.wallpaperName : null,
      blurPx: state.background.blurPx,
      dimOpacity: state.background.dimOpacity,
    },
  };
  return JSON.stringify(payload, null, 2);
}

/**
 * Strictly validate imported theme JSON.
 * Rejects malformed JSON, CSS injection tokens, invalid hex colors, invalid enums,
 * and out-of-range numeric bounds. Always enforces WCAG AA contrast.
 */
export function validateThemeJson(input: string | unknown): ThemeJsonValidationResult {
  const errors: string[] = [];
  let parsed: unknown = input;
  if (typeof input === "string") {
    if (input.trim().length === 0) {
      return { ok: false, errors: ["Theme JSON is empty."] };
    }
    try {
      parsed = JSON.parse(input);
    } catch {
      return { ok: false, errors: ["Invalid JSON syntax."] };
    }
  }

  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    return { ok: false, errors: ["Theme JSON must be a JSON object."] };
  }

  const root = parsed as Record<string, unknown>;
  for (const dangerous of ["__proto__", "constructor", "prototype"]) {
    if (Object.prototype.hasOwnProperty.call(root, dangerous)) {
      return { ok: false, errors: [`Disallowed property "${dangerous}".`] };
    }
  }

  if (root.formatVersion !== undefined) {
    if (typeof root.formatVersion !== "number" || !Number.isFinite(root.formatVersion)) {
      errors.push("formatVersion must be a number.");
    } else if (root.formatVersion !== THEME_EXPORT_FORMAT_VERSION) {
      errors.push(`Unsupported formatVersion ${root.formatVersion}. Expected ${THEME_EXPORT_FORMAT_VERSION}.`);
    }
  }

  let name = "Imported Theme";
  if (root.name !== undefined) {
    if (typeof root.name !== "string" || root.name.trim().length === 0) {
      errors.push("name must be a non-empty string.");
    } else if (FORBIDDEN_CSS_PATTERN.test(root.name)) {
      errors.push("name contains disallowed CSS or markup characters.");
    } else {
      name = root.name.trim().slice(0, 48);
    }
  }

  let presetId: BuiltInThemeId | "custom" = "custom";
  if (root.presetId !== undefined) {
    if (typeof root.presetId !== "string") {
      errors.push("presetId must be a string.");
    } else if (root.presetId === "custom" || BUILT_IN_THEME_MAP.has(root.presetId as BuiltInThemeId)) {
      presetId = root.presetId as BuiltInThemeId | "custom";
    } else {
      errors.push(`Unknown presetId "${root.presetId.slice(0, 48)}".`);
    }
  }

  const rawTokens = root.tokens;
  if (!rawTokens || typeof rawTokens !== "object" || Array.isArray(rawTokens)) {
    return { ok: false, errors: [...errors, "Missing required tokens object."] };
  }
  const tokenRec = rawTokens as Record<string, unknown>;

  const colors: Record<(typeof COLOR_TOKEN_KEYS)[number], string> = {
    bg: "#0b0e14",
    bgCard: "#131822",
    ink: "#eef2f8",
    accent: "#38d9c0",
    orbCore: "#f0c14b",
    orbInner: "#38d9c0",
    orbMid: "#56b4e9",
    orbOuter: "#33415c",
  };

  for (const key of COLOR_TOKEN_KEYS) {
    const val = tokenRec[key];
    if (typeof val !== "string") {
      errors.push(`tokens.${key} must be a hex color string.`);
      continue;
    }
    if (FORBIDDEN_CSS_PATTERN.test(val)) {
      errors.push(`tokens.${key} contains disallowed CSS characters.`);
      continue;
    }
    const normalized = normalizeHexColor(val);
    if (!normalized) {
      errors.push(`tokens.${key} ("${val}") is not a valid hex color.`);
      continue;
    }
    colors[key] = normalized;
  }

  const rawRadius = tokenRec.radiusPx;
  if (typeof rawRadius !== "number" || !Number.isFinite(rawRadius) || rawRadius < RADIUS_MIN_PX || rawRadius > RADIUS_MAX_PX) {
    errors.push(`tokens.radiusPx must be a number between ${RADIUS_MIN_PX} and ${RADIUS_MAX_PX}.`);
  }
  const rawGlassBlur = tokenRec.glassBlurPx;
  if (
    typeof rawGlassBlur !== "number" ||
    !Number.isFinite(rawGlassBlur) ||
    rawGlassBlur < GLASS_BLUR_MIN_PX ||
    rawGlassBlur > GLASS_BLUR_MAX_PX
  ) {
    errors.push(`tokens.glassBlurPx must be a number between ${GLASS_BLUR_MIN_PX} and ${GLASS_BLUR_MAX_PX}.`);
  }

  let background: BackgroundConfig = createDefaultBackground("solid");
  if (root.background !== undefined) {
    if (!root.background || typeof root.background !== "object" || Array.isArray(root.background)) {
      errors.push("background must be an object.");
    } else {
      const bgRec = root.background as Record<string, unknown>;
      if (typeof bgRec.style !== "string" || !BACKGROUND_STYLE_SET.has(bgRec.style)) {
        errors.push(`background.style must be one of: ${BACKGROUND_STYLES.map((b) => b.id).join(", ")}.`);
      }
      const blurVal = bgRec.blurPx ?? 6;
      if (typeof blurVal !== "number" || !Number.isFinite(blurVal) || blurVal < WALLPAPER_BLUR_MIN_PX || blurVal > WALLPAPER_BLUR_MAX_PX) {
        errors.push(`background.blurPx must be between ${WALLPAPER_BLUR_MIN_PX} and ${WALLPAPER_BLUR_MAX_PX}.`);
      }
      const dimVal = bgRec.dimOpacity ?? 0.45;
      if (typeof dimVal !== "number" || !Number.isFinite(dimVal) || dimVal < WALLPAPER_DIM_MIN || dimVal > WALLPAPER_DIM_MAX) {
        errors.push(`background.dimOpacity must be between ${WALLPAPER_DIM_MIN} and ${WALLPAPER_DIM_MAX}.`);
      }
      let wallpaperDataUrl: string | null = null;
      if (bgRec.wallpaperDataUrl !== undefined && bgRec.wallpaperDataUrl !== null) {
        const check = validateWallpaperDataUrl(bgRec.wallpaperDataUrl);
        if (!check.ok) {
          errors.push(`background.wallpaperDataUrl: ${check.error ?? "invalid"}`);
        } else {
          wallpaperDataUrl = (bgRec.wallpaperDataUrl as string).trim();
        }
      }
      let wallpaperName: string | null = null;
      if (bgRec.wallpaperName !== undefined && bgRec.wallpaperName !== null) {
        if (typeof bgRec.wallpaperName !== "string" || FORBIDDEN_CSS_PATTERN.test(bgRec.wallpaperName)) {
          errors.push("background.wallpaperName contains disallowed characters.");
        } else {
          wallpaperName = bgRec.wallpaperName.trim().slice(0, 64) || null;
        }
      }
      if (errors.length === 0) {
        background = {
          style: bgRec.style as BackgroundStyle,
          wallpaperDataUrl,
          wallpaperName,
          blurPx: Math.round(blurVal as number),
          dimOpacity: clampDimOpacity(dimVal as number),
        };
      }
    }
  }

  if (errors.length > 0) {
    return { ok: false, errors };
  }

  const guarded = enforceContrastGuard({
    ...colors,
    radiusPx: Math.round(rawRadius as number),
    glassBlurPx: Math.round(rawGlassBlur as number),
  });

  return {
    ok: true,
    contrastAdjusted: guarded.adjusted,
    errors: [],
    theme: {
      presetId,
      themeName: name,
      tokens: guarded.tokens,
      background,
    },
  };
}

interface VibeProfile {
  id: string;
  name: string;
  keywords: readonly string[];
  backgroundStyle: BackgroundStyle;
  suggestsCompanion?: boolean;
  tokens: ThemeTokens;
}

const VIBE_PROFILES: readonly VibeProfile[] = [
  {
    id: "anime-sakura",
    name: "Anime Sakura",
    keywords: ["sakura", "anime", "blossom", "cherry", "kawaii", "petal", "shojo", "pastel"],
    backgroundStyle: "starfield",
    suggestsCompanion: true,
    tokens: {
      bg: "#160f1e",
      bgCard: "#22172f",
      ink: "#fdf2f8",
      accent: "#ff8ac6",
      orbCore: "#ffd166",
      orbInner: "#ff8ac6",
      orbMid: "#c084fc",
      orbOuter: "#5a3d73",
      radiusPx: 16,
      glassBlurPx: 14,
    },
  },
  {
    id: "cyberpunk-tokyo-rain",
    name: "Cyberpunk Tokyo Rain",
    keywords: ["cyberpunk", "tokyo", "rain", "neon", "synthwave", "vaporwave", "blade", "akira", "cyber"],
    backgroundStyle: "grid",
    tokens: {
      bg: "#070917",
      bgCard: "#10142d",
      ink: "#eef6ff",
      accent: "#00f0ff",
      orbCore: "#ff2e97",
      orbInner: "#00f0ff",
      orbMid: "#9b5cff",
      orbOuter: "#2f3d73",
      radiusPx: 10,
      glassBlurPx: 14,
    },
  },
  {
    id: "cozy-autumn-library",
    name: "Cozy Autumn Library",
    keywords: ["autumn", "library", "cozy", "coffee", "espresso", "books", "warm", "fireplace", "amber", "cabin"],
    backgroundStyle: "aurora",
    tokens: {
      bg: "#16100c",
      bgCard: "#231912",
      ink: "#f7ece0",
      accent: "#e3964a",
      orbCore: "#f4b961",
      orbInner: "#e3964a",
      orbMid: "#c46238",
      orbOuter: "#614231",
      radiusPx: 14,
      glassBlurPx: 6,
    },
  },
  {
    id: "dieter-rams",
    name: "Dieter Rams Studio",
    keywords: ["dieter", "rams", "braun", "bauhaus", "swiss", "industrial", "minimal", "daylight", "paper", "alabaster"],
    backgroundStyle: "solid",
    tokens: {
      bg: "#f2f0eb",
      bgCard: "#ffffff",
      ink: "#181a1f",
      accent: "#d9480f",
      orbCore: "#d9480f",
      orbInner: "#2b8a3e",
      orbMid: "#364fc7",
      orbOuter: "#868e96",
      radiusPx: 6,
      glassBlurPx: 0,
    },
  },
  {
    id: "forest-matcha",
    name: "Forest Matcha",
    keywords: ["matcha", "forest", "moss", "sage", "pine", "botanical", "tea", "zen", "fern", "nature"],
    backgroundStyle: "aurora",
    tokens: {
      bg: "#0c1510",
      bgCard: "#14231a",
      ink: "#edf7ef",
      accent: "#88d498",
      orbCore: "#b7e4c7",
      orbInner: "#88d498",
      orbMid: "#52b788",
      orbOuter: "#2d4c3b",
      radiusPx: 12,
      glassBlurPx: 8,
    },
  },
  {
    id: "ocean-midnight",
    name: "Ocean Midnight",
    keywords: ["ocean", "midnight", "sea", "abyss", "marine", "deep", "arctic", "wave", "aqua", "bioluminescent"],
    backgroundStyle: "starfield",
    tokens: {
      bg: "#06101c",
      bgCard: "#0d1d31",
      ink: "#e9f4ff",
      accent: "#38bdf8",
      orbCore: "#2dd4bf",
      orbInner: "#38bdf8",
      orbMid: "#60a5fa",
      orbOuter: "#254569",
      radiusPx: 12,
      glassBlurPx: 12,
    },
  },
];

function hslToHex(hueDeg: number, satPct: number, lightPct: number): string {
  const h = ((hueDeg % 360) + 360) % 360;
  const s = Math.max(0, Math.min(100, satPct)) / 100;
  const l = Math.max(0, Math.min(100, lightPct)) / 100;
  const c = (1 - Math.abs(2 * l - 1)) * s;
  const x = c * (1 - Math.abs(((h / 60) % 2) - 1));
  const m = l - c / 2;
  let r = 0;
  let g = 0;
  let b = 0;
  if (h < 60) [r, g, b] = [c, x, 0];
  else if (h < 120) [r, g, b] = [x, c, 0];
  else if (h < 180) [r, g, b] = [0, c, x];
  else if (h < 240) [r, g, b] = [0, x, c];
  else if (h < 300) [r, g, b] = [x, 0, c];
  else [r, g, b] = [c, 0, x];
  const toByte = (v: number) => Math.round((v + m) * 255).toString(16).padStart(2, "0");
  return `#${toByte(r)}${toByte(g)}${toByte(b)}`;
}

function hashPrompt(text: string): number {
  let hash = 2166136261;
  for (let i = 0; i < text.length; i++) {
    hash ^= text.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  return hash >>> 0;
}

/**
 * Pure deterministic prompt-to-theme synthesizer ("Vibe a Theme").
 * Always passes output through `enforceContrastGuard()`.
 */
export function synthesizeThemeFromPrompt(prompt: string): SynthesizedThemeResult {
  const cleanPrompt = prompt.replace(/[\r\n\t]+/g, " ").trim();
  const normalized = cleanPrompt.toLowerCase();
  const words = normalized.split(/[^a-z0-9]+/).filter(Boolean);

  let bestProfile: VibeProfile | null = null;
  let bestScore = 0;
  for (const profile of VIBE_PROFILES) {
    let score = 0;
    for (const kw of profile.keywords) {
      if (words.includes(kw)) score += 3;
      else if (normalized.includes(kw)) score += 1;
    }
    if (score > bestScore) {
      bestScore = score;
      bestProfile = profile;
    }
  }

  let tokens: ThemeTokens;
  let backgroundStyle: BackgroundStyle;
  let matchedVibe: string;
  let name: string;
  let suggestsCompanion = false;

  if (bestProfile && bestScore > 0) {
    tokens = { ...bestProfile.tokens };
    backgroundStyle = bestProfile.backgroundStyle;
    matchedVibe = bestProfile.id;
    name = bestProfile.name;
    suggestsCompanion = Boolean(bestProfile.suggestsCompanion);
  } else {
    const seed = hashPrompt(normalized || "fleet-watch");
    const hue = seed % 360;
    const isLight = /\b(?:light|day|daylight|snow|cloud|ivory|sun|bright|white)\b/.test(normalized);
    const isHighContrast = /\b(?:contrast|xreal|sharp|pure)\b/.test(normalized);

    if (isHighContrast) {
      tokens = { ...getBuiltInTheme("high-contrast").tokens };
      backgroundStyle = "solid";
    } else if (isLight) {
      tokens = {
        bg: hslToHex(hue, 22, 95),
        bgCard: "#ffffff",
        ink: GUARD_DARK_INK,
        accent: hslToHex(hue, 65, 36),
        orbCore: hslToHex(hue, 72, 40),
        orbInner: hslToHex((hue + 35) % 360, 68, 44),
        orbMid: hslToHex((hue + 170) % 360, 58, 42),
        orbOuter: hslToHex(hue, 18, 52),
        radiusPx: 10,
        glassBlurPx: 6,
      };
      backgroundStyle = "solid";
    } else {
      tokens = {
        bg: hslToHex(hue, 28, 7),
        bgCard: hslToHex(hue, 26, 12),
        ink: GUARD_LIGHT_INK,
        accent: hslToHex((hue + 20) % 360, 78, 62),
        orbCore: hslToHex((hue + 48) % 360, 86, 66),
        orbInner: hslToHex((hue + 20) % 360, 78, 62),
        orbMid: hslToHex((hue + 195) % 360, 72, 64),
        orbOuter: hslToHex(hue, 30, 34),
        radiusPx: 12,
        glassBlurPx: 10,
      };
      const styles: BackgroundStyle[] = ["aurora", "grid", "starfield", "solid"];
      backgroundStyle = styles[seed % styles.length];
    }
    matchedVibe = "custom-vibe";
    const titleWords = words.slice(0, 3).map((w) => w.charAt(0).toUpperCase() + w.slice(1));
    name = titleWords.length > 0 ? titleWords.join(" ") : "Custom Vibe";
  }

  // Apply explicit style modifiers if present in the prompt.
  if (/\b(?:grid|blueprint|terminal)\b/.test(normalized)) backgroundStyle = "grid";
  else if (/\b(?:stars?|starfield|space|cosmos|galaxy)\b/.test(normalized)) backgroundStyle = "starfield";
  else if (/\b(?:aurora|glow|nebula)\b/.test(normalized)) backgroundStyle = "aurora";
  else if (/\b(?:flat|solid|matte)\b/.test(normalized)) backgroundStyle = "solid";

  if (/\b(?:sharp|boxy|square)\b/.test(normalized)) tokens.radiusPx = 6;
  else if (/\b(?:pill|soft|round|rounded)\b/.test(normalized)) tokens.radiusPx = 18;

  if (/\b(?:glass|frosted|blur)\b/.test(normalized)) tokens.glassBlurPx = 16;

  const guarded = enforceContrastGuard(tokens);
  return {
    name,
    prompt: cleanPrompt,
    matchedVibe,
    tokens: guarded.tokens,
    backgroundStyle,
    suggestsCompanion,
    contrastAdjusted: guarded.adjusted,
    source: "local",
  };
}

/**
 * Async wrapper supporting an optional live LLM theme generator hook
 * (`onPromptTheme`), with strict token sanitization and WCAG AA contrast guard.
 */
export async function generateThemeWithAgent(
  prompt: string,
  onPromptTheme?: PromptThemeCallback,
): Promise<SynthesizedThemeResult> {
  const baseline = synthesizeThemeFromPrompt(prompt);
  if (!onPromptTheme) return baseline;

  try {
    const partial = await onPromptTheme(prompt);
    if (!partial || typeof partial !== "object") return baseline;

    const merged: ThemeTokens = {
      bg: normalizeHexColor(partial.bg) ?? baseline.tokens.bg,
      bgCard: normalizeHexColor(partial.bgCard) ?? baseline.tokens.bgCard,
      ink: normalizeHexColor(partial.ink) ?? baseline.tokens.ink,
      accent: normalizeHexColor(partial.accent) ?? baseline.tokens.accent,
      orbCore: normalizeHexColor(partial.orbCore) ?? baseline.tokens.orbCore,
      orbInner: normalizeHexColor(partial.orbInner) ?? baseline.tokens.orbInner,
      orbMid: normalizeHexColor(partial.orbMid) ?? baseline.tokens.orbMid,
      orbOuter: normalizeHexColor(partial.orbOuter) ?? baseline.tokens.orbOuter,
      radiusPx: clampInt(partial.radiusPx, RADIUS_MIN_PX, RADIUS_MAX_PX, baseline.tokens.radiusPx),
      glassBlurPx: clampInt(partial.glassBlurPx, GLASS_BLUR_MIN_PX, GLASS_BLUR_MAX_PX, baseline.tokens.glassBlurPx),
    };
    const guarded = enforceContrastGuard(merged);
    return {
      ...baseline,
      tokens: guarded.tokens,
      contrastAdjusted: guarded.adjusted,
      source: "agent",
    };
  } catch {
    return baseline;
  }
}

export type ThemeStudioAction =
  | { type: "select_preset"; presetId: BuiltInThemeId }
  | { type: "set_token_color"; key: (typeof COLOR_TOKEN_KEYS)[number]; value: string }
  | { type: "set_radius_px"; value: number | string }
  | { type: "set_glass_blur_px"; value: number | string }
  | { type: "set_background_style"; style: BackgroundStyle }
  | { type: "set_wallpaper"; dataUrl: string; name?: string }
  | { type: "clear_wallpaper" }
  | { type: "set_wallpaper_blur"; blurPx: number | string }
  | { type: "set_wallpaper_dim"; dimOpacity: number | string }
  | { type: "apply_snapshot"; snapshot: ThemeSnapshot }
  | { type: "save_current_theme"; name?: string }
  | { type: "apply_saved_theme"; id: string }
  | { type: "delete_saved_theme"; id: string }
  | { type: "undo" }
  | { type: "reset" };

function pushHistory(state: ThemeStudioState): ThemeSnapshot[] {
  const next = [toSnapshot(state), ...state.history];
  return next.slice(0, MAX_HISTORY_ENTRIES);
}

export function reduceThemeStudioState(state: ThemeStudioState, action: ThemeStudioAction): ThemeStudioState {
  switch (action.type) {
    case "select_preset": {
      const preset = getBuiltInTheme(action.presetId);
      return {
        ...state,
        presetId: preset.id,
        themeName: preset.name,
        tokens: enforceContrastGuard({ ...preset.tokens }).tokens,
        background: {
          ...state.background,
          style: state.background.style === "wallpaper" && state.background.wallpaperDataUrl ? "wallpaper" : preset.defaultBackground,
        },
        history: pushHistory(state),
      };
    }

    case "set_token_color": {
      const normalized = normalizeHexColor(action.value);
      if (!normalized) return state;
      const guarded = enforceContrastGuard({ ...state.tokens, [action.key]: normalized });
      return {
        ...state,
        presetId: "custom",
        tokens: guarded.tokens,
      };
    }

    case "set_radius_px":
      return {
        ...state,
        presetId: "custom",
        tokens: {
          ...state.tokens,
          radiusPx: clampInt(action.value, RADIUS_MIN_PX, RADIUS_MAX_PX, state.tokens.radiusPx),
        },
      };

    case "set_glass_blur_px":
      return {
        ...state,
        presetId: "custom",
        tokens: {
          ...state.tokens,
          glassBlurPx: clampInt(action.value, GLASS_BLUR_MIN_PX, GLASS_BLUR_MAX_PX, state.tokens.glassBlurPx),
        },
      };

    case "set_background_style":
      return {
        ...state,
        background: {
          ...state.background,
          style: BACKGROUND_STYLE_SET.has(action.style) ? action.style : state.background.style,
        },
      };

    case "set_wallpaper": {
      const check = validateWallpaperDataUrl(action.dataUrl);
      if (!check.ok) return state;
      return {
        ...state,
        background: {
          ...state.background,
          style: "wallpaper",
          wallpaperDataUrl: action.dataUrl.trim(),
          wallpaperName: sanitizeLabel(action.name, "Local wallpaper", 64),
        },
      };
    }

    case "clear_wallpaper":
      return {
        ...state,
        background: {
          ...state.background,
          style: state.background.style === "wallpaper" ? "aurora" : state.background.style,
          wallpaperDataUrl: null,
          wallpaperName: null,
        },
      };

    case "set_wallpaper_blur":
      return {
        ...state,
        background: {
          ...state.background,
          blurPx: clampInt(action.blurPx, WALLPAPER_BLUR_MIN_PX, WALLPAPER_BLUR_MAX_PX, state.background.blurPx),
        },
      };

    case "set_wallpaper_dim":
      return {
        ...state,
        background: {
          ...state.background,
          dimOpacity: clampDimOpacity(action.dimOpacity, state.background.dimOpacity),
        },
      };

    case "apply_snapshot": {
      const guarded = enforceContrastGuard(normalizeThemeTokens(action.snapshot.tokens, state.tokens));
      return {
        ...state,
        presetId: action.snapshot.presetId,
        themeName: sanitizeLabel(action.snapshot.themeName, "Custom Theme"),
        tokens: guarded.tokens,
        background: normalizeBackgroundConfig(action.snapshot.background, state.background),
        history: pushHistory(state),
      };
    }

    case "save_current_theme": {
      const name = sanitizeLabel(action.name, state.themeName, 48);
      const id = `saved-${hashPrompt(`${name}-${state.tokens.bg}-${state.tokens.accent}`).toString(16)}`;
      const entry: SavedCustomTheme = {
        id,
        name,
        tokens: { ...state.tokens },
        backgroundStyle: state.background.style,
      };
      const filtered = state.savedThemes.filter((t) => t.id !== id && t.name !== name);
      return {
        ...state,
        savedThemes: [entry, ...filtered].slice(0, MAX_SAVED_THEMES),
      };
    }

    case "apply_saved_theme": {
      const saved = state.savedThemes.find((theme) => theme.id === action.id);
      if (!saved) return state;
      return reduceThemeStudioState(state, {
        type: "apply_snapshot",
        snapshot: {
          presetId: "custom",
          themeName: saved.name,
          tokens: saved.tokens,
          background: { ...state.background, style: saved.backgroundStyle },
        },
      });
    }

    case "delete_saved_theme":
      return {
        ...state,
        savedThemes: state.savedThemes.filter((t) => t.id !== action.id),
      };

    case "undo": {
      if (state.history.length === 0) return state;
      const [previous, ...rest] = state.history;
      return {
        ...state,
        presetId: previous.presetId,
        themeName: previous.themeName,
        tokens: { ...previous.tokens },
        background: { ...previous.background },
        history: rest,
      };
    }

    case "reset":
      return {
        ...createDefaultThemeStudioState(),
        savedThemes: state.savedThemes,
        history: pushHistory(state),
      };

    default:
      return state;
  }
}

const LIGHT_LUMINANCE_THRESHOLD = 0.45;
const SURFACE_RAISED_MIX_DARK = 0.06;
const SURFACE_RAISED_MIX_LIGHT = 0.04;
const SURFACE_HOVER_MIX_DARK = 0.11;
const SURFACE_HOVER_MIX_LIGHT = 0.08;
const HAIRLINE_ALPHA_DARK = 0.12;
const HAIRLINE_ALPHA_LIGHT = 0.14;
const STRONG_LINE_ALPHA_DARK = 0.22;
const STRONG_LINE_ALPHA_LIGHT = 0.24;
const FOCUS_LINE_ALPHA = 0.36;
const ACCENT_SOFT_ALPHA = 0.14;
const ACCENT_LINE_ALPHA = 0.4;
const GLASS_ALPHA_DARK = 0.78;
const GLASS_ALPHA_LIGHT = 0.84;
const SUBTLE_INK_MIX = 0.62;

function rgbaFromHex(hex: string, alpha: number, fallback: string): string {
  const rgb = hexToRgb(hex);
  if (!rgb) return fallback;
  return `rgba(${rgb.r}, ${rgb.g}, ${rgb.b}, ${alpha})`;
}

/** Convert ThemeStudioState to safe CSS custom properties across all active UI token families. */
export function themeTokensToCssVars(state: ThemeSnapshot): Record<string, string> {
  const { tokens, background } = state;
  const isLight = relativeLuminance(tokens.bg) > LIGHT_LUMINANCE_THRESHOLD;
  const cardInk = guardInkForSurface(tokens.ink, tokens.bgCard).ink;
  const canvasInk = guardInkForSurface(tokens.ink, tokens.bg).ink;
  const headBg = tokens.bgCard;
  const headInk = cardInk;
  const headSubtitleInk = guardSubtitleInk(headInk, headBg);
  const raisedSurface = blendHexOver(
    cardInk,
    tokens.bgCard,
    isLight ? SURFACE_RAISED_MIX_LIGHT : SURFACE_RAISED_MIX_DARK,
  );
  const hoverSurface = blendHexOver(
    cardInk,
    tokens.bgCard,
    isLight ? SURFACE_HOVER_MIX_LIGHT : SURFACE_HOVER_MIX_DARK,
  );
  const subtleInkCandidate = blendHexOver(cardInk, tokens.bgCard, SUBTLE_INK_MIX);
  const subtleInk =
    contrastRatio(subtleInkCandidate, tokens.bgCard) >= WCAG_AA_MIN_CONTRAST
      ? subtleInkCandidate
      : headSubtitleInk;
  const isHighContrast = state.presetId === "high-contrast";
  const hairlineColor = isHighContrast
    ? cardInk
    : rgbaFromHex(cardInk, isLight ? HAIRLINE_ALPHA_LIGHT : HAIRLINE_ALPHA_DARK, "rgba(255, 255, 255, 0.12)");
  const strongLineColor = isHighContrast
    ? cardInk
    : rgbaFromHex(cardInk, isLight ? STRONG_LINE_ALPHA_LIGHT : STRONG_LINE_ALPHA_DARK, "rgba(255, 255, 255, 0.22)");
  const focusLineColor = rgbaFromHex(tokens.accent, FOCUS_LINE_ALPHA, tokens.accent);
  const accentInk = guardInkForSurface("#0b0e14", tokens.accent).ink;
  const accentSoft = rgbaFromHex(tokens.accent, ACCENT_SOFT_ALPHA, "rgba(56, 211, 159, 0.14)");
  const accentLine = rgbaFromHex(tokens.accent, ACCENT_LINE_ALPHA, "rgba(56, 211, 159, 0.4)");
  const glassBg = rgbaFromHex(tokens.bgCard, isLight ? GLASS_ALPHA_LIGHT : GLASS_ALPHA_DARK, tokens.bgCard);

  return {
    "--bg": tokens.bg,
    "--bg-well": tokens.bg,
    "--bg-shell": tokens.bgCard,
    "--bg-card": tokens.bgCard,
    "--bg-raised": raisedSurface,
    "--bg-hover": hoverSurface,
    "--bg-inset": tokens.bg,
    "--panel": tokens.bgCard,
    "--panel-2": raisedSurface,
    "--line": hairlineColor,
    "--line-strong": strongLineColor,
    "--line-focus": focusLineColor,
    "--text": cardInk,
    "--muted": headSubtitleInk,
    "--ink": cardInk,
    "--ink-2": headSubtitleInk,
    "--ink-3": subtleInk,
    "--accent": tokens.accent,
    "--accent-ink": accentInk,
    "--accent-soft": accentSoft,
    "--accent-line": accentLine,
    "--radius": `${tokens.radiusPx}px`,
    "--fw-canvas": tokens.bg,
    "--fw-surface-1": tokens.bgCard,
    "--fw-surface-2": raisedSurface,
    "--fw-surface-hover": hoverSurface,
    "--fw-border-color": hairlineColor,
    "--fw-border-hairline": `1px solid ${hairlineColor}`,
    "--fw-text-primary": cardInk,
    "--fw-text-secondary": headSubtitleInk,
    "--fw-text-muted": subtleInk,
    "--fw-focus-ring": tokens.accent,
    "--surface": tokens.bg,
    "--subtle": headSubtitleInk,
    "--glass-bg": glassBg,
    "--glass-border": hairlineColor,
    "--glass-bg-opaque": tokens.bgCard,
    "--glass-border-opaque": strongLineColor,
    "--glass-blur": `${tokens.glassBlurPx}px`,
    "--gem-bg": tokens.bg,
    "--gem-surface": tokens.bgCard,
    "--gem-surface-2": raisedSurface,
    "--gem-accent": tokens.accent,
    "--gem-ink": cardInk,
    "--gem-muted": headSubtitleInk,
    "--gem-line": hairlineColor,
    "--fw-bg": tokens.bg,
    "--fw-bg-card": tokens.bgCard,
    "--ts-bg-card": tokens.bgCard,
    "--fw-ink": cardInk,
    "--ts-ink": cardInk,
    "--ts-canvas-ink": canvasInk,
    "--ts-head-bg": headBg,
    "--ts-head-ink": headInk,
    "--ts-head-subtitle-ink": headSubtitleInk,
    "--fw-accent": tokens.accent,
    "--ts-accent": tokens.accent,
    "--ts-accent-ink": accentInk,
    "--fw-orb-core": tokens.orbCore,
    "--fw-orb-inner": tokens.orbInner,
    "--fw-orb-mid": tokens.orbMid,
    "--fw-orb-outer": tokens.orbOuter,
    "--fw-radius-px": `${tokens.radiusPx}px`,
    "--fw-glass-blur-px": `${tokens.glassBlurPx}px`,
    "--fw-bg-blur-px": `${background.blurPx}px`,
    "--fw-bg-dim": String(background.dimOpacity),
    "--fw-color-scheme": isLight ? "light" : "dark",
  };
}

export interface StyleTargetLike {
  style: {
    setProperty(name: string, value: string): void;
    colorScheme?: string;
  };
  setAttribute?(name: string, value: string): void;
}

/** Apply all synchronized theme custom properties to a root element (e.g. document.documentElement). */
export function applyThemeVarsToElement(state: ThemeSnapshot, target: StyleTargetLike | null): Record<string, string> {
  const vars = themeTokensToCssVars(state);
  if (!target) return vars;
  for (const [key, value] of Object.entries(vars)) {
    target.style.setProperty(key, value);
  }
  const scheme = vars["--fw-color-scheme"] === "light" ? "light" : "dark";
  target.style.colorScheme = scheme;
  target.setAttribute?.(
    "data-theme-mode",
    state.presetId === "high-contrast" ? "high-contrast" : scheme,
  );
  return vars;
}
