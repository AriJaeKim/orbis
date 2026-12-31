import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import { RefillHookPanel, RefillHookPanelView } from "./RefillHookPanel";
import {
  applyDraft,
  cloneRefillHookConfig,
  configToRawInputs,
  createDefaultRefillHookConfig,
  createRefillHookState,
  DEFAULT_REFILL_HOOK_CONFIG,
  EMPTY_FIELD_ERRORS,
  evaluateRefillPreview,
  formatMaxActiveStreams,
  fromSlotRefillConfig,
  isDirty,
  MAX_ACTIVE_STREAMS_MAX,
  MIN_ACTIVE_STREAMS_MAX,
  MIN_ACTIVE_STREAMS_MIN,
  RAM_CEILING_MAX,
  RAM_CEILING_MIN,
  resetDraft,
  restoreDefaults,
  toSlotRefillConfig,
  UNLIMITED_LABEL,
  validateBurnMinStreams,
  validateMaxActiveStreams,
  validateMinActiveStreams,
  validateRamCeilingPct,
  validateRefillHookConfig,
  type RefillHookConfig,
  type RefillHookFieldErrors,
  type RefillHookRawInputs,
} from "./refillHookModel";

const renderView = (
  draft: RefillHookConfig,
  committed: RefillHookConfig = draft,
  rawInputs: RefillHookRawInputs = configToRawInputs(draft),
  rawErrors: RefillHookFieldErrors = { ...EMPTY_FIELD_ERRORS },
) =>
  renderToStaticMarkup(
    <RefillHookPanelView
      draft={draft}
      committed={committed}
      rawInputs={rawInputs}
      rawErrors={rawErrors}
      onToggleEnabled={() => {}}
      onMinActiveStreamsChange={() => {}}
      onMaxActiveStreamsChange={() => {}}
      onMaxUnlimitedToggle={() => {}}
      onBurnMinStreamsChange={() => {}}
      onRamCeilingChange={() => {}}
      onApply={() => {}}
      onReset={() => {}}
      onRestoreDefaults={() => {}}
    />,
  );

describe("defaults and slot_refill wire mapping", () => {
  it("defaults to hook off, min 4, max null (∞ Unlimited), RAM ceiling 90%", () => {
    const cfg = createDefaultRefillHookConfig();
    expect(cfg).toEqual({
      enabled: false,
      minActiveStreams: 4,
      maxActiveStreams: null,
      burnMinStreams: null,
      ramCeilingPct: 90,
    });
    expect(formatMaxActiveStreams(cfg.maxActiveStreams)).toBe("∞ Unlimited");
    expect(UNLIMITED_LABEL).toBe("∞ Unlimited");
  });

  it("round-trips slot_refill wire config and falls back safely on missing fields", () => {
    const cfg: RefillHookConfig = {
      enabled: true,
      minActiveStreams: 8,
      maxActiveStreams: 24,
      burnMinStreams: null,
      ramCeilingPct: 85,
    };
    const wire = toSlotRefillConfig(cfg);
    expect(wire).toEqual({
      enabled: true,
      min_active_streams: 8,
      max_active_streams: 24,
      max_ram_pct: 85,
    });
    expect(fromSlotRefillConfig(wire)).toEqual(cfg);
    expect(evaluateRefillPreview(fromSlotRefillConfig(wire), 7, 85).shouldRefill).toBe(false);
    expect(evaluateRefillPreview(fromSlotRefillConfig(wire), 7, 84).streamsToSpawn).toBe(1);
    expect(fromSlotRefillConfig(undefined)).toEqual(DEFAULT_REFILL_HOOK_CONFIG);
    expect(fromSlotRefillConfig({ enabled: true })).toEqual({
      enabled: true,
      minActiveStreams: 4,
      maxActiveStreams: null,
      burnMinStreams: null,
      ramCeilingPct: 90,
    });
    expect(toSlotRefillConfig({ ...cfg, burnMinStreams: 1 })).toEqual({
      enabled: true,
      min_active_streams: 8,
      max_active_streams: 24,
      max_ram_pct: 85,
      burn_min_streams: 1,
    });
    expect(fromSlotRefillConfig({ burn_min_streams: 1 }).burnMinStreams).toBe(1);
    expect(toSlotRefillConfig(cfg, { burn_min_streams: 1 })).not.toHaveProperty("burn_min_streams");
  });
});

describe("field and cross-field validation", () => {
  it("validates Min Active Streams within 1..64", () => {
    expect(validateMinActiveStreams(MIN_ACTIVE_STREAMS_MIN)).toEqual({ valid: true, value: 1, error: null });
    expect(validateMinActiveStreams(MIN_ACTIVE_STREAMS_MAX)).toEqual({ valid: true, value: 64, error: null });
    expect(validateMinActiveStreams("4")).toEqual({ valid: true, value: 4, error: null });
    for (const bad of ["", "  ", "0", "-1", "65", "4.5", "abc", 0, 65, 2.5, Number.NaN, Number.POSITIVE_INFINITY]) {
      expect(validateMinActiveStreams(bad).valid, String(bad)).toBe(false);
    }
  });

  it("validates Max Active Streams (null / Unlimited or integer >= min)", () => {
    for (const unlim of [null, undefined, "", "  ", "unlimited", "Unlimited", "∞", "∞ Unlimited"]) {
      expect(validateMaxActiveStreams(unlim, 4)).toEqual({ valid: true, value: null, error: null });
    }
    expect(validateMaxActiveStreams("4", 4)).toEqual({ valid: true, value: 4, error: null });
    expect(validateMaxActiveStreams(MAX_ACTIVE_STREAMS_MAX, 4)).toEqual({
      valid: true,
      value: MAX_ACTIVE_STREAMS_MAX,
      error: null,
    });
    expect(validateMaxActiveStreams("3", 4).valid).toBe(false);
    expect(validateMaxActiveStreams(0, 1).valid).toBe(false);
    expect(validateMaxActiveStreams("12.5", 4).valid).toBe(false);
    expect(validateMaxActiveStreams(MAX_ACTIVE_STREAMS_MAX + 1, 4).valid).toBe(false);
    expect(validateMaxActiveStreams("nope", 4).valid).toBe(false);
  });

  it("validates RAM Ceiling % within 10..95", () => {
    expect(validateRamCeilingPct(RAM_CEILING_MIN)).toEqual({ valid: true, value: 10, error: null });
    expect(validateRamCeilingPct(RAM_CEILING_MAX)).toEqual({ valid: true, value: 95, error: null });
    expect(validateRamCeilingPct("90")).toEqual({ valid: true, value: 90, error: null });
    for (const bad of ["", "9", "96", "89.5", "high", 9, 96, 80.1, Number.NaN]) {
      expect(validateRamCeilingPct(bad).valid, String(bad)).toBe(false);
    }
  });

  it("validates the optional burn-mode minimum within 1..64 and at most the maximum", () => {
    expect(validateBurnMinStreams("  ", 8)).toEqual({ valid: true, value: null, error: null });
    expect(validateBurnMinStreams("8", 8)).toEqual({ valid: true, value: 8, error: null });
    expect(validateBurnMinStreams("9", null)).toEqual({ valid: true, value: 9, error: null });
    for (const bad of ["0", "9", "65", "2.5", "many"]) {
      expect(validateBurnMinStreams(bad, 8).valid, bad).toBe(false);
    }
    const draft = { ...createDefaultRefillHookConfig(), maxActiveStreams: 4, burnMinStreams: 5 };
    expect(validateRefillHookConfig(draft).errors.burnMinStreams).toMatch(/cannot exceed Max Active Streams/);
    expect(renderView(draft)).toContain("refill-hook-burn-error");
    expect(renderView(draft)).not.toContain("burn_min_streams");
  });

  it("enforces cross-field invariant maxActiveStreams >= minActiveStreams", () => {
    const invalid = validateRefillHookConfig({
      enabled: true,
      minActiveStreams: 12,
      maxActiveStreams: 8,
      burnMinStreams: null,
      ramCeilingPct: 90,
    });
    expect(invalid.valid).toBe(false);
    expect(invalid.errors.maxActiveStreams).toMatch(/cannot be less than Min Active Streams/i);
  });
});

describe("structural isDirty, draft lifecycle, and cloning", () => {
  it("compares structurally independent of object key order", () => {
    const a = createDefaultRefillHookConfig();
    const reordered = Object.fromEntries(Object.entries(a).reverse()) as RefillHookConfig;
    expect(JSON.stringify(a)).not.toBe(JSON.stringify(reordered));
    expect(isDirty(a, reordered)).toBe(false);
    expect(isDirty({ ...a, enabled: true }, a)).toBe(true);
    expect(isDirty({ ...a, minActiveStreams: 8 }, a)).toBe(true);
    expect(isDirty({ ...a, maxActiveStreams: 16 }, a)).toBe(true);
    expect(isDirty({ ...a, ramCeilingPct: 85 }, a)).toBe(true);
  });

  it("commits valid drafts, blocks invalid drafts, and clones snapshots independently", () => {
    const initial = createRefillHookState();
    expect(isDirty(initial.draft, initial.committed)).toBe(false);

    const edited = {
      ...initial,
      draft: { enabled: true, minActiveStreams: 8, maxActiveStreams: 16, burnMinStreams: null, ramCeilingPct: 85 },
    };
    expect(isDirty(edited.draft, edited.committed)).toBe(true);

    const applied = applyDraft(edited);
    expect(applied.applied).toBe(true);
    expect(isDirty(applied.next.draft, applied.next.committed)).toBe(false);

    // Mutating an emitted clone must not mutate committed state
    const emitted = cloneRefillHookConfig(applied.next.committed);
    emitted.enabled = false;
    emitted.minActiveStreams = 1;
    expect(applied.next.committed.enabled).toBe(true);
    expect(applied.next.committed.minActiveStreams).toBe(8);

    // Invalid draft cannot be applied
    const bad = applyDraft({
      ...applied.next,
      draft: { ...applied.next.draft, ramCeilingPct: 99 },
    });
    expect(bad.applied).toBe(false);
    expect(bad.next.committed.ramCeilingPct).toBe(85);
  });

  it("resetDraft reverts to committed and restoreDefaults stages defaults", () => {
    const state = createRefillHookState({
      enabled: true,
      minActiveStreams: 10,
      maxActiveStreams: 20,
      burnMinStreams: null,
      ramCeilingPct: 80,
    });
    const modified = {
      ...state,
      draft: { ...state.draft, minActiveStreams: 12 },
    };
    const reset = resetDraft(modified);
    expect(isDirty(reset.draft, reset.committed)).toBe(false);
    expect(reset.draft.minActiveStreams).toBe(10);

    const defaulted = restoreDefaults(state);
    expect(defaulted.draft).toEqual(DEFAULT_REFILL_HOOK_CONFIG);
    expect(defaulted.committed.enabled).toBe(true);
    expect(isDirty(defaulted.draft, defaulted.committed)).toBe(true);
  });
});

describe("refill policy preview", () => {
  it("fails closed when disabled, RAM unknown, or RAM >= ceiling, and spawns exact delta otherwise", () => {
    const off = createDefaultRefillHookConfig();
    expect(evaluateRefillPreview(off, 0, 50).shouldRefill).toBe(false);

    const on: RefillHookConfig = { enabled: true, minActiveStreams: 4, maxActiveStreams: null, burnMinStreams: null, ramCeilingPct: 90 };
    expect(evaluateRefillPreview(on, 1, null).shouldRefill).toBe(false);
    expect(evaluateRefillPreview(on, 1, 90).shouldRefill).toBe(false);
    expect(evaluateRefillPreview(on, 1, 92).shouldRefill).toBe(false);

    const spawn = evaluateRefillPreview(on, 1, 72);
    expect(spawn.shouldRefill).toBe(true);
    expect(spawn.streamsToSpawn).toBe(3);

    const satisfied = evaluateRefillPreview(on, 4, 72);
    expect(satisfied.shouldRefill).toBe(false);
    expect(satisfied.streamsToSpawn).toBe(0);
  });
});

describe("RefillHookPanel SSR rendering and dirty-only bar", () => {
  it("hides the Apply/Reset action bar completely when clean", () => {
    const html = renderToStaticMarkup(<RefillHookPanel />);
    expect(html).toContain("Engine Refill Hook &amp; Min Active Streams Floor");
    expect(html).toContain("slot_refill.enabled");
    expect(html).toContain("Hook Off");
    expect(html).toContain("∞ Unlimited");
    expect(html).toContain("90%");
    expect(html).not.toContain("refill-hook-action-bar");
    expect(html).not.toContain("Apply Changes");
  });

  it("shows the Apply/Reset action bar only when dirty", () => {
    const committed = createDefaultRefillHookConfig();
    const draft: RefillHookConfig = { ...committed, enabled: true, minActiveStreams: 6 };
    const html = renderView(draft, committed);
    expect(html).toContain("Hook Enabled");
    expect(html).toContain("refill-hook-action-bar");
    expect(html).toContain("Unsaved refill hook changes");
    expect(html).toContain("Apply Changes");
    expect(html).toContain("Reset");
    expect(html).not.toMatch(/data-testid="refill-hook-apply-btn"[^>]*disabled/);
  });

  it("keeps the Apply/Reset bar hidden when clean even if a raw input has a validation error", () => {
    const committed = createDefaultRefillHookConfig();
    const html = renderView(
      committed,
      committed,
      { ...configToRawInputs(committed), ramCeilingPct: "99" },
      { ...EMPTY_FIELD_ERRORS, ramCeilingPct: "RAM Ceiling must be between 10% and 95%." },
    );
    expect(html).toContain("RAM Ceiling must be between 10% and 95%.");
    expect(html).toContain("refill-hook-ram-error");
    expect(html).not.toContain("refill-hook-action-bar");
    expect(html).not.toContain("Apply Changes");
  });

  it("shows validation error and disables Apply button when dirty and raw input is invalid", () => {
    const committed = createDefaultRefillHookConfig();
    const draft: RefillHookConfig = { ...committed, enabled: true };
    const html = renderView(
      draft,
      committed,
      { ...configToRawInputs(draft), ramCeilingPct: "99" },
      { ...EMPTY_FIELD_ERRORS, ramCeilingPct: "RAM Ceiling must be between 10% and 95%." },
    );
    expect(html).toContain("refill-hook-action-bar");
    expect(html).toContain("Fix validation errors before applying.");
    expect(html).toContain("RAM Ceiling must be between 10% and 95%.");
    expect(html).toMatch(/data-testid="refill-hook-apply-btn"[^>]*disabled/);
  });
});
