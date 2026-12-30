/**
 * Glass Default Interface Style Token System & WCAG 2.1 Contrast Guard.
 *
 * Pure, DOM-free token definitions for dark, light, and high-contrast Glass
 * themes, reduced-transparency / reduced-motion fallbacks, and a strict
 * WCAG 2.1 contrast-ratio validator and contrast guard.
 */

export const INTERFACE_STYLES = ["glass", "solid", "instrument", "material", "gallery"] as const;
export type InterfaceStyle = (typeof INTERFACE_STYLES)[number];
export const DEFAULT_INTERFACE_STYLE: InterfaceStyle = "glass";

export const GLASS_THEME_MODES = ["dark", "light", "high-contrast"] as const;
export type GlassThemeMode = (typeof GLASS_THEME_MODES)[number];
export const DEFAULT_GLASS_THEME_MODE: GlassThemeMode = "dark";

export const GLASS_COLOR_TOKEN_KEYS = [
  "surface",
  "glass-bg",
  "glass-border",
  "text",
  "subtle",
  "accent",
  "ok",
  "warn",
  "bad",
] as const;
export type GlassColorTokenKey = (typeof GLASS_COLOR_TOKEN_KEYS)[number];

export const GLASS_FOREGROUND_TOKEN_KEYS = [
  "text",
  "subtle",
  "accent",
  "ok",
  "warn",
  "bad",
] as const;
export type GlassForegroundTokenKey = (typeof GLASS_FOREGROUND_TOKEN_KEYS)[number];

export const GLASS_SURFACE_TOKEN_KEYS = [
  "surface",
  "glass-bg",
  "glass-bg-opaque",
] as const;
export type GlassSurfaceTokenKey = (typeof GLASS_SURFACE_TOKEN_KEYS)[number];

/** WCAG 2.1 AA minimum contrast ratio for normal text. */
export const WCAG_AA_MIN_CONTRAST = 4.5;
/** WCAG 2.1 AAA minimum contrast ratio enforced for high-contrast themes. */
export const WCAG_AAA_MIN_CONTRAST = 7.0;

export interface GlassColorTokens {
  surface: string;
  "glass-bg": string;
  "glass-border": string;
  text: string;
  subtle: string;
  accent: string;
  ok: string;
  warn: string;
  bad: string;
}

export interface GlassReducedTransparencyTokens {
  "glass-bg-opaque": string;
  "glass-border-opaque": string;
}

export interface GlassEffectTokens {
  blurPx: number;
  saturatePct: number;
}

export interface GlassMotionTokens {
  transitionFastMs: number;
  transitionBaseMs: number;
}

export interface GlassThemePalette {
  style: InterfaceStyle;
  mode: GlassThemeMode;
  colorScheme: "dark" | "light";
  tokens: GlassColorTokens;
  reducedTransparency: GlassReducedTransparencyTokens;
  effects: GlassEffectTokens;
  motion: GlassMotionTokens;
}

export interface GlassAccessibilityPreferences {
  reducedTransparency?: boolean;
  reducedMotion?: boolean;
}

export interface RgbColor {
  r: number;
  g: number;
  b: number;
}

export interface RgbaColor extends RgbColor {
  a: number;
}

export interface ContrastPairCheck {
  foregroundToken: GlassForegroundTokenKey;
  surfaceToken: GlassSurfaceTokenKey;
  foreground: string;
  surface: string;
  effectiveSurface: string | null;
  ratio: number | null;
  minRatio: number;
  pass: boolean;
  reason?: string;
}

export interface GlassContrastReport {
  mode: GlassThemeMode;
  minRatio: number;
  ok: boolean;
  minObservedRatio: number;
  checks: ContrastPairCheck[];
  failures: ContrastPairCheck[];
}

export interface GlassContrastAdjustment {
  token: GlassForegroundTokenKey;
  from: string;
  to: string;
  minRatioBefore: number;
  minRatioAfter: number;
}

export interface GlassContrastGuardResult {
  palette: GlassThemePalette;
  adjusted: boolean;
  adjustments: GlassContrastAdjustment[];
  reportBefore: GlassContrastReport;
  reportAfter: GlassContrastReport;
}

/**
 * Built-in Glass Interface Style palettes.
 * Values are mirrored in `glassTokens.css` and verified by `glassTheme.test.ts`.
 */
export const GLASS_THEME_PALETTES: Readonly<Record<GlassThemeMode, GlassThemePalette>> = {
  dark: {
    style: "glass",
    mode: "dark",
    colorScheme: "dark",
    tokens: {
      surface: "#0b0f17",
      "glass-bg": "rgba(18, 25, 41, 0.76)",
      "glass-border": "rgba(148, 175, 224, 0.22)",
      text: "#eef2fa",
      subtle: "#9fb0cc",
      accent: "#45e0ac",
      ok: "#38d39f",
      warn: "#f5b84b",
      bad: "#ff7a7d",
    },
    reducedTransparency: {
      "glass-bg-opaque": "#121929",
      "glass-border-opaque": "#2d3c59",
    },
    effects: {
      blurPx: 16,
      saturatePct: 140,
    },
    motion: {
      transitionFastMs: 120,
      transitionBaseMs: 200,
    },
  },
  light: {
    style: "glass",
    mode: "light",
    colorScheme: "light",
    tokens: {
      surface: "#edf2f9",
      "glass-bg": "rgba(255, 255, 255, 0.78)",
      "glass-border": "rgba(15, 23, 42, 0.16)",
      text: "#0f172a",
      subtle: "#475569",
      accent: "#046c56",
      ok: "#0f6e43",
      warn: "#92400e",
      bad: "#b91c1c",
    },
    reducedTransparency: {
      "glass-bg-opaque": "#ffffff",
      "glass-border-opaque": "#cbd5e1",
    },
    effects: {
      blurPx: 14,
      saturatePct: 135,
    },
    motion: {
      transitionFastMs: 120,
      transitionBaseMs: 200,
    },
  },
  "high-contrast": {
    style: "glass",
    mode: "high-contrast",
    colorScheme: "dark",
    tokens: {
      surface: "#000000",
      "glass-bg": "rgba(10, 14, 22, 0.94)",
      "glass-border": "#ffffff",
      text: "#ffffff",
      subtle: "#d4deee",
      accent: "#5fffe0",
      ok: "#6bffb8",
      warn: "#ffe066",
      bad: "#ff9e9e",
    },
    reducedTransparency: {
      "glass-bg-opaque": "#080b12",
      "glass-border-opaque": "#ffffff",
    },
    effects: {
      blurPx: 0,
      saturatePct: 100,
    },
    motion: {
      transitionFastMs: 120,
      transitionBaseMs: 200,
    },
  },
} as const;

const MODE_SET = new Set<string>(GLASS_THEME_MODES);
const FORBIDDEN_CSS_CHARS = /[;{}<>]|url\s*\(|expression\s*\(|javascript:|@import/i;
const HEX_3 = /^#([0-9a-f]{3})$/i;
const HEX_4 = /^#([0-9a-f]{4})$/i;
const HEX_6 = /^#([0-9a-f]{6})$/i;
const HEX_8 = /^#([0-9a-f]{8})$/i;
const RGB_COMMA = /^rgba?\(\s*([+-]?\d+(?:\.\d+)?)\s*,\s*([+-]?\d+(?:\.\d+)?)\s*,\s*([+-]?\d+(?:\.\d+)?)(?:\s*,\s*([+-]?\d*\.?\d+%?))?\s*\)$/i;
const RGB_SPACE = /^rgba?\(\s*([+-]?\d+(?:\.\d+)?)\s+([+-]?\d+(?:\.\d+)?)\s+([+-]?\d+(?:\.\d+)?)(?:\s*\/\s*([+-]?\d*\.?\d+%?))?\s*\)$/i;

export function isGlassThemeMode(value: unknown): value is GlassThemeMode {
  return typeof value === "string" && MODE_SET.has(value);
}

export function resolveGlassThemeMode(
  value: unknown,
  fallback: GlassThemeMode = DEFAULT_GLASS_THEME_MODE,
): GlassThemeMode {
  return isGlassThemeMode(value) ? value : fallback;
}

export function minContrastForMode(mode: GlassThemeMode): number {
  return mode === "high-contrast" ? WCAG_AAA_MIN_CONTRAST : WCAG_AA_MIN_CONTRAST;
}

export function getGlassThemePalette(mode: GlassThemeMode = DEFAULT_GLASS_THEME_MODE): GlassThemePalette {
  const palette = GLASS_THEME_PALETTES[mode];
  return {
    ...palette,
    tokens: { ...palette.tokens },
    reducedTransparency: { ...palette.reducedTransparency },
    effects: { ...palette.effects },
    motion: { ...palette.motion },
  };
}

function parseRgbChannel(raw: string): number | null {
  const num = Number(raw);
  if (!Number.isFinite(num) || num < 0 || num > 255) return null;
  return num;
}

function parseAlpha(raw: string | undefined): number | null {
  if (raw === undefined) return 1;
  if (raw.endsWith("%")) {
    const pct = Number(raw.slice(0, -1));
    if (!Number.isFinite(pct) || pct < 0 || pct > 100) return null;
    return pct / 100;
  }
  const num = Number(raw);
  if (!Number.isFinite(num) || num < 0 || num > 1) return null;
  return num;
}

/**
 * Parse a strict CSS hex or rgb()/rgba() color into RGBA channels.
 * Rejects malformed strings, out-of-range channels, and CSS injection tokens.
 */
export function parseCssColor(input: unknown): RgbaColor | null {
  if (typeof input !== "string") return null;
  const trimmed = input.trim();
  if (!trimmed || FORBIDDEN_CSS_CHARS.test(trimmed)) return null;

  let m = HEX_6.exec(trimmed);
  if (m) {
    const hex = m[1];
    return {
      r: Number.parseInt(hex.slice(0, 2), 16),
      g: Number.parseInt(hex.slice(2, 4), 16),
      b: Number.parseInt(hex.slice(4, 6), 16),
      a: 1,
    };
  }

  m = HEX_3.exec(trimmed);
  if (m) {
    const [r, g, b] = m[1];
    return {
      r: Number.parseInt(`${r}${r}`, 16),
      g: Number.parseInt(`${g}${g}`, 16),
      b: Number.parseInt(`${b}${b}`, 16),
      a: 1,
    };
  }

  m = HEX_8.exec(trimmed);
  if (m) {
    const hex = m[1];
    return {
      r: Number.parseInt(hex.slice(0, 2), 16),
      g: Number.parseInt(hex.slice(2, 4), 16),
      b: Number.parseInt(hex.slice(4, 6), 16),
      a: Number.parseInt(hex.slice(6, 8), 16) / 255,
    };
  }

  m = HEX_4.exec(trimmed);
  if (m) {
    const [r, g, b, a] = m[1];
    return {
      r: Number.parseInt(`${r}${r}`, 16),
      g: Number.parseInt(`${g}${g}`, 16),
      b: Number.parseInt(`${b}${b}`, 16),
      a: Number.parseInt(`${a}${a}`, 16) / 255,
    };
  }

  m = RGB_COMMA.exec(trimmed) ?? RGB_SPACE.exec(trimmed);
  if (m) {
    const r = parseRgbChannel(m[1]);
    const g = parseRgbChannel(m[2]);
    const b = parseRgbChannel(m[3]);
    const a = parseAlpha(m[4]);
    if (r === null || g === null || b === null || a === null) return null;
    return { r, g, b, a };
  }

  return null;
}

export function formatHexColor(color: RgbColor): string {
  const clampByte = (v: number) => Math.max(0, Math.min(255, Math.round(v)));
  const hex = (v: number) => clampByte(v).toString(16).padStart(2, "0");
  return `#${hex(color.r)}${hex(color.g)}${hex(color.b)}`;
}

/**
 * Porter-Duff source-over compositing in sRGB space.
 */
export function compositeOver(foreground: RgbaColor, background: RgbColor): RgbColor {
  const a = Math.max(0, Math.min(1, foreground.a));
  return {
    r: foreground.r * a + background.r * (1 - a),
    g: foreground.g * a + background.g * (1 - a),
    b: foreground.b * a + background.b * (1 - a),
  };
}

function srgbToLinear(channel255: number): number {
  const s = Math.max(0, Math.min(255, channel255)) / 255;
  return s <= 0.04045 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
}

/**
 * WCAG 2.1 relative luminance in [0, 1].
 */
export function relativeLuminance(color: RgbColor): number {
  const r = srgbToLinear(color.r);
  const g = srgbToLinear(color.g);
  const b = srgbToLinear(color.b);
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

export function contrastRatioRgb(a: RgbColor, b: RgbColor): number {
  const lumA = relativeLuminance(a);
  const lumB = relativeLuminance(b);
  const lighter = Math.max(lumA, lumB);
  const darker = Math.min(lumA, lumB);
  return (lighter + 0.05) / (darker + 0.05);
}

function resolveOpaqueColor(input: string, backdrop?: string): RgbColor | null {
  const parsed = parseCssColor(input);
  if (!parsed) return null;
  if (parsed.a >= 1) return parsed;
  if (!backdrop) return null;
  const backParsed = parseCssColor(backdrop);
  if (!backParsed || backParsed.a < 1) return null;
  return compositeOver(parsed, backParsed);
}

export function relativeLuminanceFromCss(input: string, backdrop?: string): number | null {
  const resolved = resolveOpaqueColor(input, backdrop);
  return resolved ? relativeLuminance(resolved) : null;
}

/**
 * Pure WCAG 2.1 contrast ratio in [1, 21] between two CSS colors.
 * Translucent backgrounds are alpha-composited over `backdrop`; translucent
 * foregrounds are alpha-composited over the resolved opaque background.
 * Returns `null` if either color is invalid or translucent without an opaque backdrop.
 */
export function contrastRatio(
  foreground: string,
  background: string,
  backdrop?: string,
): number | null {
  const bg = resolveOpaqueColor(background, backdrop);
  if (!bg) return null;
  const fgParsed = parseCssColor(foreground);
  if (!fgParsed) return null;
  const fg = fgParsed.a < 1 ? compositeOver(fgParsed, bg) : fgParsed;
  return contrastRatioRgb(fg, bg);
}

/**
 * Validate every foreground token (`text`, `subtle`, `accent`, `ok`, `warn`, `bad`)
 * against `surface`, alpha-composited `glass-bg`, and `glass-bg-opaque`.
 *
 * Defaults to >= 4.5:1 (WCAG 2.1 AA) for dark/light and >= 7:1 (WCAG 2.1 AAA)
 * for high-contrast.
 */
export function validateGlassThemeContrast(
  palette: GlassThemePalette,
  minRatioOverride?: number,
): GlassContrastReport {
  const minRatio =
    typeof minRatioOverride === "number" && Number.isFinite(minRatioOverride) && minRatioOverride >= 1
      ? minRatioOverride
      : minContrastForMode(palette.mode);

  const surfaceRaw = palette.tokens.surface;
  const surfaceRgb = resolveOpaqueColor(surfaceRaw);

  const surfaceEntries: readonly {
    token: GlassSurfaceTokenKey;
    raw: string;
    resolved: RgbColor | null;
  }[] = [
    { token: "surface", raw: surfaceRaw, resolved: surfaceRgb },
    {
      token: "glass-bg",
      raw: palette.tokens["glass-bg"],
      resolved: resolveOpaqueColor(palette.tokens["glass-bg"], surfaceRaw),
    },
    {
      token: "glass-bg-opaque",
      raw: palette.reducedTransparency["glass-bg-opaque"],
      resolved: resolveOpaqueColor(palette.reducedTransparency["glass-bg-opaque"]),
    },
  ];

  const checks: ContrastPairCheck[] = [];
  const failures: ContrastPairCheck[] = [];
  let minObservedRatio = Number.POSITIVE_INFINITY;

  for (const fgToken of GLASS_FOREGROUND_TOKEN_KEYS) {
    const fgRaw = palette.tokens[fgToken];
    const fgParsed = parseCssColor(fgRaw);

    for (const surfaceEntry of surfaceEntries) {
      if (!surfaceEntry.resolved) {
        const check: ContrastPairCheck = {
          foregroundToken: fgToken,
          surfaceToken: surfaceEntry.token,
          foreground: fgRaw,
          surface: surfaceEntry.raw,
          effectiveSurface: null,
          ratio: null,
          minRatio,
          pass: false,
          reason: `Invalid or unresolved surface color for "${surfaceEntry.token}": ${surfaceEntry.raw}`,
        };
        checks.push(check);
        failures.push(check);
        minObservedRatio = 0;
        continue;
      }

      const effectiveSurface = formatHexColor(surfaceEntry.resolved);

      if (!fgParsed) {
        const check: ContrastPairCheck = {
          foregroundToken: fgToken,
          surfaceToken: surfaceEntry.token,
          foreground: fgRaw,
          surface: surfaceEntry.raw,
          effectiveSurface,
          ratio: null,
          minRatio,
          pass: false,
          reason: `Invalid foreground color for "${fgToken}": ${fgRaw}`,
        };
        checks.push(check);
        failures.push(check);
        minObservedRatio = 0;
        continue;
      }

      const effectiveFg = fgParsed.a < 1 ? compositeOver(fgParsed, surfaceEntry.resolved) : fgParsed;
      const ratio = contrastRatioRgb(effectiveFg, surfaceEntry.resolved);
      if (ratio < minObservedRatio) minObservedRatio = ratio;
      const pass = ratio >= minRatio;

      const check: ContrastPairCheck = {
        foregroundToken: fgToken,
        surfaceToken: surfaceEntry.token,
        foreground: fgRaw,
        surface: surfaceEntry.raw,
        effectiveSurface,
        ratio,
        minRatio,
        pass,
        reason: pass
          ? undefined
          : `"${fgToken}" (${fgRaw}) on "${surfaceEntry.token}" (${effectiveSurface}) is ${ratio.toFixed(2)}:1 (< ${minRatio.toFixed(1)}:1)`,
      };
      checks.push(check);
      if (!pass) failures.push(check);
    }
  }

  return {
    mode: palette.mode,
    minRatio,
    ok: failures.length === 0,
    minObservedRatio: Number.isFinite(minObservedRatio) ? minObservedRatio : 0,
    checks,
    failures,
  };
}

const WHITE_RGB: RgbColor = { r: 255, g: 255, b: 255 };
const BLACK_RGB: RgbColor = { r: 0, g: 0, b: 0 };

function minRatioAgainstSurfaces(fg: RgbColor, surfaces: readonly RgbColor[]): number {
  let min = Number.POSITIVE_INFINITY;
  for (const bg of surfaces) {
    const r = contrastRatioRgb(fg, bg);
    if (r < min) min = r;
  }
  return Number.isFinite(min) ? min : 0;
}

function mixRgb(a: RgbColor, b: RgbColor, t: number): RgbColor {
  return {
    r: Math.round(a.r + (b.r - a.r) * t),
    g: Math.round(a.g + (b.g - a.g) * t),
    b: Math.round(a.b + (b.b - a.b) * t),
  };
}

/**
 * Pure WCAG 2.1 Contrast Guard.
 * If any foreground token falls below the palette's required contrast threshold
 * (`>= 4.5:1` for dark/light, `>= 7:1` for high-contrast), shifts that token
 * minimally toward white or black so it meets the target across all backing surfaces
 * while preserving hue intent as closely as possible.
 */
export function guardGlassThemePalette(
  palette: GlassThemePalette,
  minRatioOverride?: number,
): GlassContrastGuardResult {
  const reportBefore = validateGlassThemeContrast(palette, minRatioOverride);
  const nextPalette: GlassThemePalette = {
    ...palette,
    tokens: { ...palette.tokens },
    reducedTransparency: { ...palette.reducedTransparency },
    effects: { ...palette.effects },
    motion: { ...palette.motion },
  };

  if (reportBefore.ok) {
    return {
      palette: nextPalette,
      adjusted: false,
      adjustments: [],
      reportBefore,
      reportAfter: reportBefore,
    };
  }

  const resolvedSurfaces: RgbColor[] = [];
  const surfaceRgb = resolveOpaqueColor(nextPalette.tokens.surface);
  const glassBgRgb = resolveOpaqueColor(nextPalette.tokens["glass-bg"], nextPalette.tokens.surface);
  const opaqueBgRgb = resolveOpaqueColor(nextPalette.reducedTransparency["glass-bg-opaque"]);
  if (surfaceRgb) resolvedSurfaces.push(surfaceRgb);
  if (glassBgRgb) resolvedSurfaces.push(glassBgRgb);
  if (opaqueBgRgb) resolvedSurfaces.push(opaqueBgRgb);

  if (resolvedSurfaces.length === 0) {
    return {
      palette: nextPalette,
      adjusted: false,
      adjustments: [],
      reportBefore,
      reportAfter: reportBefore,
    };
  }

  const targetMin = reportBefore.minRatio;
  const whiteMin = minRatioAgainstSurfaces(WHITE_RGB, resolvedSurfaces);
  const blackMin = minRatioAgainstSurfaces(BLACK_RGB, resolvedSurfaces);
  const targetPole = whiteMin >= blackMin ? WHITE_RGB : BLACK_RGB;
  const adjustments: GlassContrastAdjustment[] = [];

  for (const fgToken of GLASS_FOREGROUND_TOKEN_KEYS) {
    const tokenFailures = reportBefore.failures.filter((f) => f.foregroundToken === fgToken);
    if (tokenFailures.length === 0) continue;

    const raw = nextPalette.tokens[fgToken];
    const parsed = parseCssColor(raw);
    const startRgb: RgbColor = parsed
      ? parsed.a < 1
        ? compositeOver(parsed, resolvedSurfaces[0])
        : parsed
      : targetPole;

    const beforeMin = parsed ? minRatioAgainstSurfaces(startRgb, resolvedSurfaces) : 0;

    let chosenRgb: RgbColor = targetPole;
    if (parsed && minRatioAgainstSurfaces(targetPole, resolvedSurfaces) >= targetMin) {
      let lo = 0;
      let hi = 1;
      for (let i = 0; i < 24; i++) {
        const mid = (lo + hi) / 2;
        const candidate = mixRgb(startRgb, targetPole, mid);
        if (minRatioAgainstSurfaces(candidate, resolvedSurfaces) >= targetMin) {
          hi = mid;
        } else {
          lo = mid;
        }
      }
      const best = mixRgb(startRgb, targetPole, hi);
      chosenRgb = minRatioAgainstSurfaces(best, resolvedSurfaces) >= targetMin ? best : targetPole;
    }

    const chosenHex = formatHexColor(chosenRgb);
    const afterMin = minRatioAgainstSurfaces(chosenRgb, resolvedSurfaces);
    nextPalette.tokens[fgToken] = chosenHex;
    adjustments.push({
      token: fgToken,
      from: raw,
      to: chosenHex,
      minRatioBefore: beforeMin,
      minRatioAfter: afterMin,
    });
  }

  const reportAfter = validateGlassThemeContrast(nextPalette, minRatioOverride);
  return {
    palette: nextPalette,
    adjusted: adjustments.length > 0,
    adjustments,
    reportBefore,
    reportAfter,
  };
}

/**
 * Resolve the exact CSS custom property map for a Glass mode and accessibility preferences.
 */
export function resolveGlassCssVariables(
  mode: GlassThemeMode = DEFAULT_GLASS_THEME_MODE,
  prefs: GlassAccessibilityPreferences = {},
): Record<string, string> {
  const palette = GLASS_THEME_PALETTES[mode];
  const reducedTransparency = Boolean(prefs.reducedTransparency);
  const reducedMotion = Boolean(prefs.reducedMotion);

  return {
    "--surface": palette.tokens.surface,
    "--glass-bg": reducedTransparency
      ? palette.reducedTransparency["glass-bg-opaque"]
      : palette.tokens["glass-bg"],
    "--glass-border": reducedTransparency
      ? palette.reducedTransparency["glass-border-opaque"]
      : palette.tokens["glass-border"],
    "--glass-bg-opaque": palette.reducedTransparency["glass-bg-opaque"],
    "--glass-border-opaque": palette.reducedTransparency["glass-border-opaque"],
    "--text": palette.tokens.text,
    "--subtle": palette.tokens.subtle,
    "--accent": palette.tokens.accent,
    "--ok": palette.tokens.ok,
    "--warn": palette.tokens.warn,
    "--bad": palette.tokens.bad,
    "--glass-blur": reducedTransparency ? "0px" : `${palette.effects.blurPx}px`,
    "--glass-saturate": reducedTransparency ? "100%" : `${palette.effects.saturatePct}%`,
    "--glass-transition-fast": reducedMotion ? "0ms" : `${palette.motion.transitionFastMs}ms`,
    "--glass-transition-base": reducedMotion ? "0ms" : `${palette.motion.transitionBaseMs}ms`,
  };
}

/** Canonical theme and v0.8 compatibility mirror. */
export function createGlassThemeAttributes(
  mode: GlassThemeMode = DEFAULT_GLASS_THEME_MODE,
  style: InterfaceStyle = DEFAULT_INTERFACE_STYLE,
): Record<string, string> {
  return {
    "data-design-theme": style,
    "data-interface-style": style,
    "data-theme-mode": mode,
  };
}
