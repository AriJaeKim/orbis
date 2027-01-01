import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";

import {
  BACKGROUND_STYLES,
  BUILT_IN_THEMES,
  GUARD_DARK_INK,
  GUARD_LIGHT_INK,
  MAX_WALLPAPER_BYTES,
  THEME_STUDIO_STORAGE_KEY,
  WALLPAPER_DIM_MIN,
  WCAG_AA_MIN_CONTRAST,
  blendHexOver,
  contrastRatio,
  createDefaultThemeStudioState,
  enforceContrastGuard,
  exportThemeJson,
  generateThemeWithAgent,
  guardInkForSurface,
  guardSubtitleInk,
  loadThemeStudioState,
  readValidatedLocalImageFile,
  reduceThemeStudioState,
  relativeLuminance,
  saveThemeStudioState,
  synthesizeThemeFromPrompt,
  themeTokensToCssVars,
  validateLocalImageFile,
  validateThemeJson,
  validateWallpaperDataUrl,
  type StorageLike,
  type ThemeTokens,
} from "./themeStudioState";
import {
  INITIAL_COMPANION_ALERT_HOLD_STATE,
  COMPANION_AVATARS,
  COMPANION_PROVIDERS,
  COMPANION_STORAGE_KEY,
  DEFAULT_COMPANION_CONFIG,
  advanceCompanionAlertHold,
  deriveCompanionMood,
  dispatchCompanionChat,
  loadCompanionConfig,
  reduceCompanionConfig,
  saveCompanionConfig,
  type CompanionConfig,
} from "./companionState";
import { CompanionAvatar, CompanionWidget, CompanionWidgetView } from "./CompanionWidget";
import {
  ThemeStudioPanel,
  ThemeStudioPanelView,
  forwardCompanionConfigChanges,
} from "./ThemeStudioPanel";

function createMemoryStorage(): StorageLike & { store: Map<string, string> } {
  const store = new Map<string, string>();
  return {
    store,
    getItem: (key: string) => store.get(key) ?? null,
    setItem: (key: string, value: string) => {
      store.set(key, value);
    },
  };
}

// Tiny 1x1 transparent PNG data URL (local raster payload)
const SAMPLE_PNG_DATA_URL =
  "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

describe("Theme Studio — Curated Themes & WCAG AA Contrast Guard", () => {
  it("provides all 7 curated built-in themes and every preset meets WCAG AA >= 4.5:1 contrast", () => {
    expect(BUILT_IN_THEMES.map((t) => t.id)).toEqual([
      "obsidian",
      "alabaster",
      "midnight-neon",
      "forest-calm",
      "amber-terminal",
      "sakura-anime",
      "high-contrast",
    ]);

    for (const preset of BUILT_IN_THEMES) {
      const cardContrast = contrastRatio(preset.tokens.ink, preset.tokens.bgCard);
      const bgContrast = contrastRatio(preset.tokens.ink, preset.tokens.bg);
      expect(cardContrast, `${preset.id} ink on bgCard`).toBeGreaterThanOrEqual(WCAG_AA_MIN_CONTRAST);
      expect(bgContrast, `${preset.id} ink on bg`).toBeGreaterThanOrEqual(WCAG_AA_MIN_CONTRAST);
    }

    const sakura = BUILT_IN_THEMES.find((t) => t.id === "sakura-anime");
    expect(sakura?.suggestsCompanion).toBe(true);
  });

  it("computes relativeLuminance and contrastRatio accurately and fixes low-contrast pairs to >= 4.5:1", () => {
    expect(relativeLuminance("#000000")).toBeCloseTo(0, 5);
    expect(relativeLuminance("#ffffff")).toBeCloseTo(1, 5);
    expect(contrastRatio("#ffffff", "#000000")).toBeCloseTo(21, 3);

    const base: ThemeTokens = { ...BUILT_IN_THEMES[0].tokens };

    // Dark-on-dark fails AA -> auto-adjusts to crisp light ink (#f4f6fb)
    const darkFail = enforceContrastGuard({ ...base, bgCard: "#141821", ink: "#242a38" });
    expect(darkFail.adjusted).toBe(true);
    expect(darkFail.contrastBefore).toBeLessThan(WCAG_AA_MIN_CONTRAST);
    expect(darkFail.tokens.ink).toBe(GUARD_LIGHT_INK);
    expect(darkFail.contrastAfter).toBeGreaterThanOrEqual(WCAG_AA_MIN_CONTRAST);

    // Light-on-light fails AA -> auto-adjusts to crisp dark ink (#11131a)
    const lightFail = enforceContrastGuard({ ...base, bgCard: "#fafafa", ink: "#d6d9e0" });
    expect(lightFail.adjusted).toBe(true);
    expect(lightFail.tokens.ink).toBe(GUARD_DARK_INK);
    expect(lightFail.contrastAfter).toBeGreaterThanOrEqual(WCAG_AA_MIN_CONTRAST);

    // Mid-gray card still guarantees >= 4.5:1 via pure fallback
    const midGray = enforceContrastGuard({ ...base, bgCard: "#777777", ink: "#666666" });
    expect(midGray.adjusted).toBe(true);
    expect(midGray.contrastAfter).toBeGreaterThanOrEqual(WCAG_AA_MIN_CONTRAST);

    // Already compliant pair is left untouched
    const alreadyOk = enforceContrastGuard({ ...base, bgCard: "#10122a", ink: "#f1f5ff" });
    expect(alreadyOk.adjusted).toBe(false);
    expect(alreadyOk.tokens.ink).toBe("#f1f5ff");
  });

  it.each(["#0b0e14", "#777777", "#38d9c0", "#ffffff"])(
    "sets an AA primary button foreground against accent %s",
    (accent) => {
      const state = createDefaultThemeStudioState();
      const vars = themeTokensToCssVars({ ...state, tokens: { ...state.tokens, accent } });
      expect(vars["--fw-accent"]).toBe(accent);
      expect(contrastRatio(vars["--ts-accent-ink"], accent)).toBeGreaterThanOrEqual(WCAG_AA_MIN_CONTRAST);
    },
  );
});

describe("Theme Studio — Prompted Theme Synthesis & Safe JSON Validation", () => {
  it("synthesizes deterministic themes for named vibes and unknown prompts with AA contrast", () => {
    const sakura = synthesizeThemeFromPrompt("anime sakura");
    expect(sakura.matchedVibe).toBe("anime-sakura");
    expect(sakura.suggestsCompanion).toBe(true);
    expect(sakura.backgroundStyle).toBe("starfield");
    expect(contrastRatio(sakura.tokens.ink, sakura.tokens.bgCard)).toBeGreaterThanOrEqual(WCAG_AA_MIN_CONTRAST);

    const cyber = synthesizeThemeFromPrompt("cyberpunk tokyo rain");
    expect(cyber.matchedVibe).toBe("cyberpunk-tokyo-rain");
    expect(cyber.backgroundStyle).toBe("grid");
    expect(contrastRatio(cyber.tokens.ink, cyber.tokens.bgCard)).toBeGreaterThanOrEqual(WCAG_AA_MIN_CONTRAST);

    const rams = synthesizeThemeFromPrompt("dieter rams");
    expect(rams.matchedVibe).toBe("dieter-rams");
    expect(relativeLuminance(rams.tokens.bgCard)).toBeGreaterThan(0.8);
    expect(contrastRatio(rams.tokens.ink, rams.tokens.bgCard)).toBeGreaterThanOrEqual(WCAG_AA_MIN_CONTRAST);

    const autumn = synthesizeThemeFromPrompt("cozy autumn library");
    const matcha = synthesizeThemeFromPrompt("forest matcha");
    const ocean = synthesizeThemeFromPrompt("ocean midnight");
    expect(autumn.matchedVibe).toBe("cozy-autumn-library");
    expect(matcha.matchedVibe).toBe("forest-matcha");
    expect(ocean.matchedVibe).toBe("ocean-midnight");

    // Unknown prompt fallback is deterministic and WCAG AA compliant
    const fallbackA = synthesizeThemeFromPrompt("velvet compass midnight");
    const fallbackB = synthesizeThemeFromPrompt("velvet compass midnight");
    expect(fallbackA.tokens).toEqual(fallbackB.tokens);
    expect(contrastRatio(fallbackA.tokens.ink, fallbackA.tokens.bgCard)).toBeGreaterThanOrEqual(WCAG_AA_MIN_CONTRAST);
  });

  it("supports pluggable async LLM callback while sanitizing output and enforcing contrast", async () => {
    const mockAgent = vi.fn(async () => ({
      bg: "#120826",
      bgCard: "#1b0d38",
      ink: "#221044", // Deliberately terrible contrast -> must be fixed
      accent: "#ff66cc",
      orbCore: "url(javascript:alert(1))", // Must be ignored/rejected
      radiusPx: 99, // Must be clamped to 20
    }));

    const result = await generateThemeWithAgent("synthwave studio", mockAgent);
    expect(mockAgent).toHaveBeenCalledWith("synthwave studio");
    expect(result.source).toBe("agent");
    expect(result.contrastAdjusted).toBe(true);
    expect(result.tokens.bgCard).toBe("#1b0d38");
    expect(result.tokens.ink).toBe(GUARD_LIGHT_INK);
    expect(result.tokens.radiusPx).toBe(20);
    expect(result.tokens.orbCore).toMatch(/^#[0-9a-f]{6}$/);

    // Graceful fallback when LLM callback throws
    const failingAgent = vi.fn(async () => {
      throw new Error("offline");
    });
    const fallback = await generateThemeWithAgent("ocean midnight", failingAgent);
    expect(fallback.source).toBe("local");
    expect(fallback.matchedVibe).toBe("ocean-midnight");
  });

  it("round-trips valid JSON export/import and strictly rejects CSS injection, bad hex, and out-of-range values", () => {
    const initial = createDefaultThemeStudioState();
    const exported = exportThemeJson(initial);
    const roundTrip = validateThemeJson(exported);
    expect(roundTrip.ok).toBe(true);
    expect(roundTrip.theme?.tokens).toEqual(initial.tokens);

    // CSS injection in color token
    const cssInjected = JSON.stringify({
      formatVersion: 1,
      name: "Bad",
      tokens: {
        ...initial.tokens,
        accent: "#ff00aa; background: url(javascript:alert(1))",
      },
    });
    const cssResult = validateThemeJson(cssInjected);
    expect(cssResult.ok).toBe(false);
    expect(cssResult.errors.some((e) => e.includes("disallowed CSS"))).toBe(true);

    // Invalid hex color + out-of-range bounds + invalid background enum
    const invalidFields = JSON.stringify({
      formatVersion: 1,
      name: "Invalid",
      tokens: {
        ...initial.tokens,
        bg: "rgb(10, 20, 30)",
        radiusPx: 42,
        glassBlurPx: -4,
      },
      background: {
        style: "video-stream",
        blurPx: 80,
        dimOpacity: 0.99,
      },
    });
    const invalidResult = validateThemeJson(invalidFields);
    expect(invalidResult.ok).toBe(false);
    expect(invalidResult.errors.length).toBeGreaterThanOrEqual(4);

    // Prototype pollution key rejected
    const protoPolluted = '{"__proto__": {"polluted": true}, "tokens": {}}';
    expect(validateThemeJson(protoPolluted).ok).toBe(false);

    // Valid low-contrast JSON passes validation and gets auto-adjusted for AA
    const lowContrastImport = validateThemeJson(
      JSON.stringify({
        formatVersion: 1,
        name: "Low Contrast",
        tokens: { ...initial.tokens, bgCard: "#ffffff", ink: "#eeeeee" },
      }),
    );
    expect(lowContrastImport.ok).toBe(true);
    expect(lowContrastImport.contrastAdjusted).toBe(true);
    expect(lowContrastImport.theme?.tokens.ink).toBe(GUARD_DARK_INK);
  });
});

describe("Theme Studio — Backgrounds, Wallpaper MIME Validation, Clamping & Persistence", () => {
  it("lists saved palettes after remount and restores or deletes them by ID", () => {
    const storage = createMemoryStorage();
    const palette = reduceThemeStudioState(
      reduceThemeStudioState(createDefaultThemeStudioState(), {
        type: "set_token_color",
        key: "accent",
        value: "#0b0e14",
      }),
      { type: "set_background_style", style: "grid" },
    );
    const saved = reduceThemeStudioState(palette, { type: "save_current_theme", name: "Dark Accent" });
    const switched = reduceThemeStudioState(saved, { type: "select_preset", presetId: "alabaster" });
    expect(saveThemeStudioState(switched, storage)).toBe(true);

    const remounted = renderToStaticMarkup(<ThemeStudioPanel storage={storage} />);
    expect(remounted).toContain('data-preset="alabaster"');
    expect(remounted).toContain("Saved Themes");
    expect(remounted).toContain('aria-label="Apply Dark Accent"');
    expect(remounted).toContain('aria-label="Delete Dark Accent"');

    const reloaded = loadThemeStudioState(storage);
    const id = reloaded.savedThemes[0].id;
    const restored = reduceThemeStudioState(reloaded, { type: "apply_saved_theme", id });
    expect(restored.presetId).toBe("custom");
    expect(restored.themeName).toBe("Dark Accent");
    expect(restored.tokens).toEqual(palette.tokens);
    expect(restored.background.style).toBe("grid");
    expect(reduceThemeStudioState(restored, { type: "undo" }).presetId).toBe("alabaster");
    expect(saveThemeStudioState(restored, storage)).toBe(true);

    const applied = renderToStaticMarkup(<ThemeStudioPanel storage={storage} />);
    expect(applied).toContain('data-preset="custom"');
    expect(applied).toContain('data-bg-style="grid"');
    expect(applied).toContain("--fw-accent:#0b0e14");

    const deleted = reduceThemeStudioState(restored, { type: "delete_saved_theme", id });
    expect(deleted.tokens).toEqual(restored.tokens);
    expect(reduceThemeStudioState(deleted, { type: "apply_saved_theme", id })).toBe(deleted);
    expect(saveThemeStudioState(deleted, storage)).toBe(true);
    const afterDelete = renderToStaticMarkup(<ThemeStudioPanel storage={storage} />);
    expect(afterDelete).toContain("No saved themes yet.");
    expect(afterDelete).not.toContain('aria-label="Apply Dark Accent"');
  });

  it("switches across all 5 background styles, validates local wallpaper MIME/size, and clamps blur/dim", () => {
    let state = createDefaultThemeStudioState();

    for (const bg of BACKGROUND_STYLES) {
      state = reduceThemeStudioState(state, { type: "set_background_style", style: bg.id });
      expect(state.background.style).toBe(bg.id);
    }

    // Valid local PNG data URL accepted
    expect(validateWallpaperDataUrl(SAMPLE_PNG_DATA_URL).ok).toBe(true);
    state = reduceThemeStudioState(state, {
      type: "set_wallpaper",
      dataUrl: SAMPLE_PNG_DATA_URL,
      name: "desk.png",
    });
    expect(state.background.style).toBe("wallpaper");
    expect(state.background.wallpaperDataUrl).toBe(SAMPLE_PNG_DATA_URL);
    expect(state.background.wallpaperName).toBe("desk.png");

    // Reject remote scheme, SVG script vector, HTML data URL, and oversized payload
    expect(validateWallpaperDataUrl("//cdn.invalid/pic.png").ok).toBe(false);
    expect(validateWallpaperDataUrl("javascript:alert(1)").ok).toBe(false);
    expect(validateWallpaperDataUrl("data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=").ok).toBe(false);
    expect(validateWallpaperDataUrl("data:text/html;base64,PGgxPmg8L2gxPg==").ok).toBe(false);
    const oversized = `data:image/png;base64,${"A".repeat(7_200_000)}`;
    expect(validateWallpaperDataUrl(oversized).ok).toBe(false);

    // Reducer ignores invalid wallpaper without mutating existing wallpaper
    const afterInvalid = reduceThemeStudioState(state, {
      type: "set_wallpaper",
      dataUrl: "data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=",
    });
    expect(afterInvalid.background.wallpaperDataUrl).toBe(SAMPLE_PNG_DATA_URL);

    // Blur (0..24) and Dim (0..0.85) clamping
    state = reduceThemeStudioState(state, { type: "set_wallpaper_blur", blurPx: -5 });
    expect(state.background.blurPx).toBe(0);
    state = reduceThemeStudioState(state, { type: "set_wallpaper_blur", blurPx: 99 });
    expect(state.background.blurPx).toBe(24);

    state = reduceThemeStudioState(state, { type: "set_wallpaper_dim", dimOpacity: -0.4 });
    expect(state.background.dimOpacity).toBe(0);
    state = reduceThemeStudioState(state, { type: "set_wallpaper_dim", dimOpacity: 1.5 });
    expect(state.background.dimOpacity).toBe(0.85);

    // Persistence via fw_theme_studio_v1 + Undo
    const storage = createMemoryStorage();
    saveThemeStudioState(state, storage);
    expect(storage.store.has(THEME_STUDIO_STORAGE_KEY)).toBe(true);
    const restored = loadThemeStudioState(storage);
    expect(restored.background.blurPx).toBe(24);
    expect(restored.background.dimOpacity).toBe(0.85);
    expect(restored.background.wallpaperDataUrl).toBe(SAMPLE_PNG_DATA_URL);

    // Undo restores previous preset
    const switched = reduceThemeStudioState(state, { type: "select_preset", presetId: "alabaster" });
    expect(switched.presetId).toBe("alabaster");
    const undone = reduceThemeStudioState(switched, { type: "undo" });
    expect(undone.presetId).toBe(state.presetId);

    // CSS custom properties output contains Orbit ring tokens
    const vars = themeTokensToCssVars(switched);
    expect(vars["--fw-orb-core"]).toBe(switched.tokens.orbCore);
    expect(vars["--fw-orb-outer"]).toBe(switched.tokens.orbOuter);
  });
});

describe("Opt-In Companion Widget — Default OFF, Live Telemetry Moods & Chat", () => {
  it("defaults to OFF (opt-in only) and renders nothing until explicitly enabled", () => {
    expect(DEFAULT_COMPANION_CONFIG.enabled).toBe(false);

    const storage = createMemoryStorage();
    const loaded = loadCompanionConfig(storage);
    expect(loaded.enabled).toBe(false);

    // Unmounted when disabled and showDisabledPlaceholder is false (default)
    const emptyHtml = renderToStaticMarkup(<CompanionWidget storage={storage} />);
    expect(emptyHtml).toBe("");

    // Renders opt-in placeholder only when requested
    const placeholderHtml = renderToStaticMarkup(<CompanionWidget storage={storage} showDisabledPlaceholder />);
    expect(placeholderHtml).toContain("Companion Widget is Off");
    expect(placeholderHtml).toContain("Enable Companion");

    // Enabling via sakura pack turns companion on with Sakura avatar
    const enabled = reduceCompanionConfig(loaded, { type: "enable_sakura_pack" });
    expect(enabled.enabled).toBe(true);
    expect(enabled.avatarId).toBe("sakura-anime");
    saveCompanionConfig(enabled, storage);
    expect(storage.store.has(COMPANION_STORAGE_KEY)).toBe(true);
    expect(loadCompanionConfig(storage).enabled).toBe(true);
  });

  it("derives live telemetry moods accurately (pass -> happy, hold -> sleepy, running -> focused, fail -> alert, idle -> calm)", () => {
    expect(deriveCompanionMood({ gateStatus: "pass" }).mood).toBe("happy");
    expect(deriveCompanionMood({ pacingMode: "hold" }).mood).toBe("sleepy");
    expect(deriveCompanionMood({ gateStatus: "running" }).mood).toBe("focused");
    expect(deriveCompanionMood({ activeAgents: 3 }).mood).toBe("focused");
    expect(deriveCompanionMood({ gateStatus: "fail" }).mood).toBe("alert");
    expect(deriveCompanionMood({ health: "stale" }).mood).toBe("alert");
    expect(deriveCompanionMood({ errorCount: 2 }).mood).toBe("alert");
    expect(deriveCompanionMood({ gateStatus: "idle", activeAgents: 0, errorCount: 0 })).toMatchObject({
      mood: "calm",
      statusLine: expect.stringContaining("All quiet on deck"),
    });

    // Renders mood attributes & stylized inline SVGs for all 4 built-in avatars
    for (const avatar of COMPANION_AVATARS) {
      const svgHtml = renderToStaticMarkup(
        <CompanionAvatar avatarId={avatar.id} customAvatarDataUrl={null} mood="happy" name="Sakura" />,
      );
      expect(svgHtml).toContain("<svg");
      expect(svgHtml).toContain(`data-avatar="${avatar.id}"`);
      expect(svgHtml).toContain('data-mood="happy"');
    }
  });

  it("holds the alert expression through warning/healthy replay until two new healthy snapshots", () => {
    let state = INITIAL_COMPANION_ALERT_HOLD_STATE;
    let entries = 0;
    let clears = 0;

    for (let id = 1; id <= 20; id += 1) {
      const telemetry =
        id % 2 === 1
          ? { snapshotId: id, gateStatus: "pass" as const, errorCount: 1 }
          : { snapshotId: id, gateStatus: "pass" as const, errorCount: 0 };
      const update = advanceCompanionAlertHold(state, telemetry);
      state = update.state;
      if (update.transition === "entered") entries += 1;
      if (update.transition === "cleared") clears += 1;
      expect(state.active).toBe(true);
    }

    expect(entries).toBe(1);
    expect(clears).toBe(0);

    for (const snapshotId of [21, 22]) {
      const update = advanceCompanionAlertHold(state, {
        snapshotId,
        gateStatus: "pass",
        errorCount: 0,
        health: "running",
      });
      state = update.state;
      if (update.transition === "entered") entries += 1;
      if (update.transition === "cleared") clears += 1;
    }

    expect(state.active).toBe(false);
    expect(entries).toBe(1);
    expect(clears).toBe(1);
  });

  it.each([
    ["gate failure", { gateStatus: "fail" as const }],
    ["stale telemetry", { health: "stale" as const }],
  ])("shows an alert on the next render after %s", (_label, telemetry) => {
    expect(deriveCompanionMood(telemetry).mood).toBe("alert");
    const update = advanceCompanionAlertHold(INITIAL_COMPANION_ALERT_HOLD_STATE, telemetry);
    expect(update.transition).toBe("entered");
    expect(update.state.active).toBe(true);
  });

  it("does not clear the held alert for duplicate or out-of-order healthy snapshots", () => {
    let state = advanceCompanionAlertHold(INITIAL_COMPANION_ALERT_HOLD_STATE, {
      snapshotId: 10,
      gateStatus: "fail",
    }).state;

    const healthy = { gateStatus: "pass" as const, errorCount: 0, health: "running" as const };
    state = advanceCompanionAlertHold(state, { ...healthy, snapshotId: 11 }).state;
    state = advanceCompanionAlertHold(state, { ...healthy, snapshotId: 11 }).state;
    state = advanceCompanionAlertHold(state, { ...healthy, snapshotId: 9 }).state;

    expect(state.active).toBe(true);
    expect(state.healthySnapshots).toBe(1);
    expect(state.lastSnapshotId).toBe(11);
  });

  it("reports missing or explicitly unknown telemetry without claiming that the fleet is idle", () => {
    const cases = [
      undefined,
      {},
      { gateStatus: "idle", activeAgents: 0 },
      { gateStatus: "idle", errorCount: 0 },
      { activeAgents: 0, errorCount: 0 },
      { gateStatus: "unknown", activeAgents: 0, errorCount: 0 },
      { gateStatus: "idle", activeAgents: 0, errorCount: 0, health: "unknown" },
    ] as const;
    for (const telemetry of cases) {
      expect(deriveCompanionMood(telemetry).statusLine).toBe("Telemetry unavailable");
    }
  });

  it("dispatches chat messages through onSendMessage with persona & provider, with offline fallback", async () => {
    const config = reduceCompanionConfig(
      reduceCompanionConfig(DEFAULT_COMPANION_CONFIG, { type: "set_enabled", enabled: true }),
      { type: "set_provider", provider: "claude" },
    );
    const moodState = deriveCompanionMood({ gateStatus: "pass" });

    const onSend = vi.fn(async (text: string, persona: string, provider: string) => {
      return `Reply from ${provider}: ${text} (${persona.slice(0, 12)})`;
    });

    const dispatched = await dispatchCompanionChat("How is CORE looking?", config, moodState, onSend);
    expect(onSend).toHaveBeenCalledWith("How is CORE looking?", config.personaPrompt, "claude");
    expect(dispatched?.ok).toBe(true);
    expect(dispatched?.usedOfflineFallback).toBe(false);
    if (!dispatched?.ok) throw new Error("Expected provider dispatch to succeed");
    expect(dispatched.mode).toBe("provider");
    expect(dispatched.userMessage.role).toBe("user");
    expect(dispatched.assistantMessage.source).toBe("provider");
    expect(dispatched.assistantMessage.text).toContain("Reply from claude");

    // Offline fallback preview when callback is omitted
    const offline = await dispatchCompanionChat("Status check", config, moodState);
    expect(offline?.ok).toBe(true);
    expect(offline?.usedOfflineFallback).toBe(true);
    if (!offline?.ok) throw new Error("Expected offline preview dispatch to succeed");
    expect(offline.mode).toBe("offline-preview");
    expect(offline.assistantMessage.source).toBe("offline-preview");
    expect(offline.assistantMessage.text).toContain("offline preview");
    expect(offline.assistantMessage.text).toContain("Cheering");

    // Verify rendered widget displays active provider, mood, and messages
    const html = renderToStaticMarkup(
      <CompanionWidgetView
        config={config}
        telemetry={{ gateStatus: "pass" }}
        messages={[dispatched.userMessage, dispatched.assistantMessage]}
        draftText=""
        hasProviderCallback
        customizeOpen
        onDraftChange={() => undefined}
        onSend={() => undefined}
        onDispatch={() => undefined}
      />,
    );
    expect(html).toContain('data-mood="happy"');
    expect(html).toContain("Cheering");
    expect(html).toContain("Reply from claude");
    for (const provider of COMPANION_PROVIDERS) {
      expect(html).toContain(provider.label);
    }
  });
});

describe("ThemeStudioPanel — End-to-End View Rendering", () => {
  it("renders all 7 theme presets, 5 backgrounds, Vibe preview, JSON I/O, and opt-in Companion toggle", () => {
    const storage = createMemoryStorage();
    const html = renderToStaticMarkup(<ThemeStudioPanel storage={storage} telemetry={{ activeAgents: 2 }} />);

    expect(html).toContain("Theme Studio &amp; Backgrounds");
    expect(html).toContain("WCAG AA");
    expect(html).toContain("Vibe a Theme");

    for (const preset of BUILT_IN_THEMES) {
      expect(html).toContain(`data-preset-id="${preset.id}"`);
      expect(html).toContain(preset.name);
    }

    for (const bg of BACKGROUND_STYLES) {
      expect(html).toContain(`data-bg-option="${bg.id}"`);
    }

    // Opt-in companion switch starts OFF
    expect(html).toContain('aria-label="Enable Companion Widget"');
    expect(html).toContain('aria-checked="false"');
    expect(html).toContain("Companion Widget is Off");

    // Live Vibe preview banner renders Apply, Apply + Companion, Save, and Discard
    const preview = synthesizeThemeFromPrompt("anime sakura");
    const previewHtml = renderToStaticMarkup(
      <ThemeStudioPanelView
        state={createDefaultThemeStudioState()}
        companionConfig={DEFAULT_COMPANION_CONFIG}
        vibePrompt="anime sakura"
        previewDraft={preview}
        importJsonText=""
        importErrors={[]}
        onDispatchTheme={() => undefined}
        onDispatchCompanion={() => undefined}
        onVibePromptChange={() => undefined}
        onGenerateVibe={() => undefined}
        onApplyPreview={() => undefined}
        onSavePreview={() => undefined}
        onDiscardPreview={() => undefined}
        onImportJsonChange={() => undefined}
        onImportJsonSubmit={() => undefined}
      />,
    );
    expect(previewHtml).toContain('data-testid="vibe-preview-banner"');
    expect(previewHtml).toContain("Live Preview: Anime Sakura");
    expect(previewHtml).toContain("Apply + Companion");
  });

  it("renders validated local wallpaper layer with blur & dim and removes it when cleared", () => {
    const base = createDefaultThemeStudioState();
    const withWallpaper = reduceThemeStudioState(
      reduceThemeStudioState(
        reduceThemeStudioState(base, {
          type: "set_wallpaper",
          dataUrl: SAMPLE_PNG_DATA_URL,
          name: "studio.png",
        }),
        { type: "set_wallpaper_blur", blurPx: 12 },
      ),
      { type: "set_wallpaper_dim", dimOpacity: 0.65 },
    );

    const viewProps = {
      companionConfig: DEFAULT_COMPANION_CONFIG,
      vibePrompt: "",
      previewDraft: null,
      importJsonText: "",
      importErrors: [] as string[],
      onDispatchTheme: () => undefined,
      onDispatchCompanion: () => undefined,
      onVibePromptChange: () => undefined,
      onGenerateVibe: () => undefined,
      onApplyPreview: () => undefined,
      onSavePreview: () => undefined,
      onDiscardPreview: () => undefined,
      onImportJsonChange: () => undefined,
      onImportJsonSubmit: () => undefined,
    };

    const htmlWithWallpaper = renderToStaticMarkup(<ThemeStudioPanelView state={withWallpaper} {...viewProps} />);
    expect(htmlWithWallpaper).toContain('data-testid="ts-wallpaper-layer"');
    expect(htmlWithWallpaper).toContain('data-testid="ts-wallpaper-img"');
    expect(htmlWithWallpaper).toContain(`src="${SAMPLE_PNG_DATA_URL}"`);
    expect(htmlWithWallpaper).toContain("filter:blur(12px)");
    expect(htmlWithWallpaper).toContain('data-testid="ts-wallpaper-scrim"');
    expect(htmlWithWallpaper).toContain("opacity:0.65");

    // Removing the wallpaper visibly removes the rendered wallpaper layer
    const cleared = reduceThemeStudioState(withWallpaper, { type: "clear_wallpaper" });
    const htmlCleared = renderToStaticMarkup(<ThemeStudioPanelView state={cleared} {...viewProps} />);
    expect(htmlCleared).not.toContain('data-testid="ts-wallpaper-layer"');
    expect(htmlCleared).not.toContain('data-testid="ts-wallpaper-img"');
    expect(htmlCleared).not.toContain('data-testid="ts-wallpaper-scrim"');

    // Unvalidated remote URL injected into state is never rendered in <img src>
    const tainted = {
      ...withWallpaper,
      background: { ...withWallpaper.background, wallpaperDataUrl: "https://evil.example/bg.png" },
    };
    const htmlTainted = renderToStaticMarkup(<ThemeStudioPanelView state={tainted} {...viewProps} />);
    expect(htmlTainted).not.toContain('data-testid="ts-wallpaper-layer"');
    expect(htmlTainted).not.toContain("evil.example");
  });

  it("forwards all Companion widget edits through panel state and persists/reloads every field", () => {
    const storage = createMemoryStorage();
    let config: CompanionConfig = loadCompanionConfig(storage);
    const dispatch = (action: Parameters<typeof reduceCompanionConfig>[1]) => {
      config = reduceCompanionConfig(config, action);
    };

    // Simulate editing enabled, name, personaPrompt, provider, avatarId, and customAvatarDataUrl
    const edited: CompanionConfig = {
      enabled: true,
      name: "Mina",
      personaPrompt: "Concise telemetry scout for Fleet Watch.",
      provider: "gemini",
      avatarId: "custom",
      customAvatarDataUrl: SAMPLE_PNG_DATA_URL,
    };
    forwardCompanionConfigChanges(config, edited, dispatch);
    expect(config).toEqual(edited);

    // Persist and reload from storage
    expect(saveCompanionConfig(config, storage)).toBe(true);
    const reloaded = loadCompanionConfig(storage);
    expect(reloaded).toEqual(edited);

    // Switch back to a built-in avatar and clear custom image
    const switchedBuiltIn: CompanionConfig = {
      ...reloaded,
      avatarId: "neon-cyber",
      customAvatarDataUrl: null,
    };
    forwardCompanionConfigChanges(reloaded, switchedBuiltIn, dispatch);
    expect(config.avatarId).toBe("neon-cyber");
    expect(config.customAvatarDataUrl).toBeNull();
    expect(saveCompanionConfig(config, storage)).toBe(true);
    expect(loadCompanionConfig(storage)).toEqual(switchedBuiltIn);
  });

  it("never throws during JSON import error formatting on object-valued fields with null toString", () => {
    const nullProto = Object.create(null);
    const badObject = { toString: null, valueOf: null };

    const res1 = validateThemeJson({
      formatVersion: badObject,
      presetId: badObject,
      tokens: createDefaultThemeStudioState().tokens,
    });
    expect(res1.ok).toBe(false);
    expect(res1.errors).toContain("formatVersion must be a number.");
    expect(res1.errors).toContain("presetId must be a string.");

    const res2 = validateThemeJson({
      formatVersion: nullProto,
      presetId: nullProto,
      tokens: createDefaultThemeStudioState().tokens,
    });
    expect(res2.ok).toBe(false);
    expect(res2.errors).toContain("formatVersion must be a number.");
    expect(res2.errors).toContain("presetId must be a string.");
  });

  it("enforces strict base64 padding, rejects oversized File before FileReader, and guards CompanionAvatar render boundary", () => {
    // Strict base64 payload & padding rejection
    expect(validateWallpaperDataUrl("data:image/png;base64,====").ok).toBe(false);
    expect(validateWallpaperDataUrl("data:image/png;base64,A===").ok).toBe(false);
    expect(validateWallpaperDataUrl("data:image/png;base64,AA=A").ok).toBe(false);
    expect(validateWallpaperDataUrl("data:image/png;base64,AAA").ok).toBe(false);
    expect(validateWallpaperDataUrl("data:image/png;base64,AA====").ok).toBe(false);
    expect(validateWallpaperDataUrl("data:image/png;base64,AB==").ok).toBe(false);
    expect(validateWallpaperDataUrl("data:image/png;base64,AAB=").ok).toBe(false);
    expect(validateWallpaperDataUrl("data:image/png;base64,AA==").ok).toBe(true);
    expect(validateWallpaperDataUrl("data:image/png;base64,AAA=").ok).toBe(true);

    // Pre-check rejects oversized File BEFORE FileReader is invoked
    const oversizedFile = { size: MAX_WALLPAPER_BYTES + 1, type: "image/png" } as File;
    expect(validateLocalImageFile(oversizedFile).ok).toBe(false);

    const originalFileReader = globalThis.FileReader;
    const readerCtorSpy = vi.fn();
    globalThis.FileReader = readerCtorSpy as unknown as typeof FileReader;
    try {
      const onValid = vi.fn();
      const onError = vi.fn();
      readValidatedLocalImageFile(oversizedFile, onValid, onError);
      expect(readerCtorSpy).not.toHaveBeenCalled();
      expect(onValid).not.toHaveBeenCalled();
      expect(onError).toHaveBeenCalledWith(expect.stringContaining("5 MB"));
    } finally {
      globalThis.FileReader = originalFileReader;
    }

    // CompanionAvatar render boundary rejects unvalidated/remote/SVG URLs and falls back to inline SVG
    const remoteAvatarHtml = renderToStaticMarkup(
      <CompanionAvatar
        avatarId="custom"
        customAvatarDataUrl="https://evil.example/avatar.png"
        mood="calm"
        name="Sakura"
      />,
    );
    expect(remoteAvatarHtml).not.toContain("<img");
    expect(remoteAvatarHtml).not.toContain("evil.example");
    expect(remoteAvatarHtml).toContain("<svg");

    const svgAvatarHtml = renderToStaticMarkup(
      <CompanionAvatar
        avatarId="custom"
        customAvatarDataUrl="data:image/svg+xml;base64,PHN2Zz48L3N2Zz4="
        mood="calm"
        name="Sakura"
      />,
    );
    expect(svgAvatarHtml).not.toContain("<img");
    expect(svgAvatarHtml).toContain("<svg");

    // Valid raster data URL renders <img src>
    const validAvatarHtml = renderToStaticMarkup(
      <CompanionAvatar
        avatarId="custom"
        customAvatarDataUrl={SAMPLE_PNG_DATA_URL}
        mood="happy"
        name="Sakura"
      />,
    );
    expect(validAvatarHtml).toContain("<img");
    expect(validAvatarHtml).toContain(`src="${SAMPLE_PNG_DATA_URL}"`);
  });

  it("surfaces non-fatal storage warning banners when persistence fails", () => {
    const failingStorage: StorageLike = {
      getItem: () => null,
      setItem: () => {
        throw new Error("QuotaExceededError");
      },
    };
    expect(saveThemeStudioState(createDefaultThemeStudioState(), failingStorage)).toBe(false);
    expect(saveCompanionConfig(DEFAULT_COMPANION_CONFIG, failingStorage)).toBe(false);

    const warningHtml = renderToStaticMarkup(
      <ThemeStudioPanelView
        state={createDefaultThemeStudioState()}
        companionConfig={DEFAULT_COMPANION_CONFIG}
        vibePrompt=""
        previewDraft={null}
        storageWarnings={["Theme settings could not be saved locally."]}
        importJsonText=""
        importErrors={[]}
        onDispatchTheme={() => undefined}
        onDispatchCompanion={() => undefined}
        onVibePromptChange={() => undefined}
        onGenerateVibe={() => undefined}
        onApplyPreview={() => undefined}
        onSavePreview={() => undefined}
        onDiscardPreview={() => undefined}
        onImportJsonChange={() => undefined}
        onImportJsonSubmit={() => undefined}
      />,
    );
    expect(warningHtml).toContain('data-testid="ts-storage-warning"');
    expect(warningHtml).toContain("Theme settings could not be saved locally.");
  });

  it("guards dispatchCompanionChat on config.enabled and fails cleanly without offline fallback on blank or rejected provider replies", async () => {
    const moodState = deriveCompanionMood({ gateStatus: "pass" });
    const onSend = vi.fn(async () => "Should not be called");

    // Disabled config refuses dispatch without invoking onSendMessage
    const disabledResult = await dispatchCompanionChat("Hello", DEFAULT_COMPANION_CONFIG, moodState, onSend);
    expect(disabledResult).toBeNull();
    expect(onSend).not.toHaveBeenCalled();

    // Enabled config with blank provider response returns explicit failure with zero fake assistant replies
    const enabledConfig = reduceCompanionConfig(DEFAULT_COMPANION_CONFIG, { type: "set_enabled", enabled: true });
    const blankProvider = vi.fn(async () => "   ");
    const blankResult = await dispatchCompanionChat("Ping", enabledConfig, moodState, blankProvider);
    expect(blankProvider).toHaveBeenCalledTimes(1);
    expect(blankResult).toMatchObject({
      ok: false,
      mode: "provider",
      reason: "empty-reply",
      usedOfflineFallback: false,
    });

    // Enabled config with rejecting provider returns explicit failure with zero fake assistant replies
    const failingProvider = vi.fn(async () => {
      throw new Error("Connection refused");
    });
    const errorResult = await dispatchCompanionChat("Ping", enabledConfig, moodState, failingProvider);
    expect(failingProvider).toHaveBeenCalledTimes(1);
    expect(errorResult).toMatchObject({
      ok: false,
      mode: "provider",
      reason: "error",
      usedOfflineFallback: false,
    });
    if (!errorResult || errorResult.ok) throw new Error("Expected provider error result");
    expect(errorResult.error).toContain("Connection refused");
  });

  it("guards --ts-canvas-ink >= 4.5:1 against bg while keeping --ts-ink >= 4.5:1 against bgCard", () => {
    // Mixed polarity: bright light canvas bg (#ffffff) with dark card (#131822) and light ink (#eef2f8)
    const base = createDefaultThemeStudioState();
    const mixedState = {
      ...base,
      tokens: {
        ...base.tokens,
        bg: "#ffffff",
        bgCard: "#131822",
        ink: "#eef2f8",
      },
    };
    const vars = themeTokensToCssVars(mixedState);
    expect(vars["--ts-ink"]).toBe("#eef2f8");
    expect(contrastRatio(vars["--ts-ink"], mixedState.tokens.bgCard)).toBeGreaterThanOrEqual(WCAG_AA_MIN_CONTRAST);
    expect(vars["--ts-canvas-ink"]).toBe(GUARD_DARK_INK);
    expect(contrastRatio(vars["--ts-canvas-ink"], mixedState.tokens.bg)).toBeGreaterThanOrEqual(WCAG_AA_MIN_CONTRAST);

    // Direct helper test for dark canvas with dark ink
    const darkCanvasGuard = guardInkForSurface("#1a1a1a", "#0b0e14");
    expect(darkCanvasGuard.adjusted).toBe(true);
    expect(darkCanvasGuard.ink).toBe(GUARD_LIGHT_INK);
    expect(darkCanvasGuard.contrastAfter).toBeGreaterThanOrEqual(WCAG_AA_MIN_CONTRAST);

    // Panel renders both CSS custom properties in inline style
    const html = renderToStaticMarkup(
      <ThemeStudioPanelView
        state={mixedState}
        companionConfig={DEFAULT_COMPANION_CONFIG}
        vibePrompt=""
        previewDraft={null}
        importJsonText=""
        importErrors={[]}
        onDispatchTheme={() => undefined}
        onDispatchCompanion={() => undefined}
        onVibePromptChange={() => undefined}
        onGenerateVibe={() => undefined}
        onApplyPreview={() => undefined}
        onSavePreview={() => undefined}
        onDiscardPreview={() => undefined}
        onImportJsonChange={() => undefined}
        onImportJsonSubmit={() => undefined}
      />,
    );
    expect(html).toContain(`--ts-canvas-ink:${GUARD_DARK_INK}`);
    expect(html).toContain("--ts-ink:#eef2f8");
  });

  it("guarantees >= 4.5:1 sRGB contrast for header title and subtitle over white, black, and split backgrounds at minimum dim in applied and preview states", () => {
    const base = createDefaultThemeStudioState();
    const withMinDimWallpaper = reduceThemeStudioState(
      reduceThemeStudioState(base, {
        type: "set_wallpaper",
        dataUrl: SAMPLE_PNG_DATA_URL,
        name: "split-contrast.png",
      }),
      { type: "set_wallpaper_dim", dimOpacity: WALLPAPER_DIM_MIN },
    );

    const previewDraft = synthesizeThemeFromPrompt("anime sakura");
    const boundaryState = {
      ...withMinDimWallpaper,
      tokens: {
        ...withMinDimWallpaper.tokens,
        bgCard: "#767676",
        ink: "#ffffff",
      },
    };

    const backdropHalves = ["#ffffff", "#000000"] as const;
    const scenarios = [
      { label: "applied-default", snapshot: withMinDimWallpaper, preview: null },
      { label: "applied-boundary-midgray", snapshot: boundaryState, preview: null },
      { label: "preview-sakura", snapshot: withMinDimWallpaper, preview: previewDraft },
    ];

    const viewProps = {
      companionConfig: DEFAULT_COMPANION_CONFIG,
      vibePrompt: "",
      importJsonText: "",
      importErrors: [] as string[],
      onDispatchTheme: () => undefined,
      onDispatchCompanion: () => undefined,
      onVibePromptChange: () => undefined,
      onGenerateVibe: () => undefined,
      onApplyPreview: () => undefined,
      onSavePreview: () => undefined,
      onDiscardPreview: () => undefined,
      onImportJsonChange: () => undefined,
      onImportJsonSubmit: () => undefined,
    };

    for (const scenario of scenarios) {
      const activeTokens = scenario.preview ? scenario.preview.tokens : scenario.snapshot.tokens;
      const activeBgStyle = scenario.preview ? scenario.preview.backgroundStyle : scenario.snapshot.background.style;
      const vars = themeTokensToCssVars({
        presetId: scenario.snapshot.presetId,
        themeName: scenario.preview ? scenario.preview.name : scenario.snapshot.themeName,
        tokens: activeTokens,
        background: {
          ...scenario.snapshot.background,
          style: activeBgStyle,
        },
      });

      // Header backing is opaque (--ts-head-bg = bgCard), so at dimOpacity = WALLPAPER_DIM_MIN
      // over #ffffff, #000000, or a split #ffffff/#000000 wallpaper, the effective surface is headBg.
      const headBg = vars["--ts-head-bg"];
      const headInk = vars["--ts-head-ink"];
      const subtitleInk = vars["--ts-head-subtitle-ink"];

      for (const backdrop of backdropHalves) {
        const dimmedBackdrop = blendHexOver(
          scenario.snapshot.tokens.bg,
          backdrop,
          scenario.snapshot.background.dimOpacity,
        );
        const effectiveSurface = blendHexOver(headBg, dimmedBackdrop, 1);
        expect(contrastRatio(headInk, effectiveSurface), `${scenario.label} title over ${backdrop}`).toBeGreaterThanOrEqual(
          WCAG_AA_MIN_CONTRAST,
        );
        expect(
          contrastRatio(subtitleInk, effectiveSurface),
          `${scenario.label} subtitle over ${backdrop}`,
        ).toBeGreaterThanOrEqual(WCAG_AA_MIN_CONTRAST);
      }

      // Split high-contrast minimum across both halves must also satisfy >= 4.5:1
      const splitMinTitle = Math.min(
        ...backdropHalves.map((b) => contrastRatio(headInk, blendHexOver(headBg, b, 1))),
      );
      const splitMinSubtitle = Math.min(
        ...backdropHalves.map((b) => contrastRatio(subtitleInk, blendHexOver(headBg, b, 1))),
      );
      expect(splitMinTitle).toBeGreaterThanOrEqual(WCAG_AA_MIN_CONTRAST);
      expect(splitMinSubtitle).toBeGreaterThanOrEqual(WCAG_AA_MIN_CONTRAST);

      const html = renderToStaticMarkup(
        <ThemeStudioPanelView state={scenario.snapshot} previewDraft={scenario.preview} {...viewProps} />,
      );
      expect(html).toContain('data-testid="ts-head-copy"');
      expect(html).toContain(`--ts-head-bg:${headBg}`);
      expect(html).toContain(`--ts-head-ink:${headInk}`);
      expect(html).toContain(`--ts-head-subtitle-ink:${subtitleInk}`);
    }

    // guardSubtitleInk falls back to full headInk when 0.78 blend would dip below 4.5:1
    expect(guardSubtitleInk("#ffffff", "#767676")).toBe("#ffffff");
  });

  it("keeps wallpaper visible outside the header backing surface and scopes the contrast badge to checked pairs", () => {
    const base = createDefaultThemeStudioState();
    const withWallpaper = reduceThemeStudioState(
      reduceThemeStudioState(base, {
        type: "set_wallpaper",
        dataUrl: SAMPLE_PNG_DATA_URL,
        name: "visible-bg.png",
      }),
      { type: "set_wallpaper_dim", dimOpacity: WALLPAPER_DIM_MIN },
    );

    const viewProps = {
      companionConfig: DEFAULT_COMPANION_CONFIG,
      vibePrompt: "",
      previewDraft: null,
      importJsonText: "",
      importErrors: [] as string[],
      onDispatchTheme: () => undefined,
      onDispatchCompanion: () => undefined,
      onVibePromptChange: () => undefined,
      onGenerateVibe: () => undefined,
      onApplyPreview: () => undefined,
      onSavePreview: () => undefined,
      onDiscardPreview: () => undefined,
      onImportJsonChange: () => undefined,
      onImportJsonSubmit: () => undefined,
    };

    const htmlWallpaper = renderToStaticMarkup(<ThemeStudioPanelView state={withWallpaper} {...viewProps} />);
    // Wallpaper layer is rendered as a sibling outside ts-head / ts-head-copy
    const wallpaperIdx = htmlWallpaper.indexOf('data-testid="ts-wallpaper-layer"');
    const headIdx = htmlWallpaper.indexOf('<header class="ts-head">');
    const headCopyIdx = htmlWallpaper.indexOf('data-testid="ts-head-copy"');
    expect(wallpaperIdx).toBeGreaterThan(-1);
    expect(headIdx).toBeGreaterThan(wallpaperIdx);
    expect(headCopyIdx).toBeGreaterThan(headIdx);

    // Contrast badge scopes itself to backed surfaces when custom wallpaper is active
    expect(htmlWallpaper).toContain('data-contrast-scope="backed-surfaces-only"');
    expect(htmlWallpaper).toContain("Backed Surfaces Only");
    expect(htmlWallpaper).toContain(
      'data-checked-pairs="header-title/head-bg,header-subtitle/head-bg,card-ink/bgCard,canvas-ink/bg"',
    );

    // Without custom wallpaper, badge scopes to checked theme surfaces (Header & Cards)
    const htmlSolid = renderToStaticMarkup(<ThemeStudioPanelView state={base} {...viewProps} />);
    expect(htmlSolid).toContain('data-contrast-scope="theme-surfaces"');
    expect(htmlSolid).toContain("Header &amp; Cards");
  });
});
