import { afterEach, describe, expect, it, vi } from "vitest";
import { api } from "../api";
import { DEMO_PROVIDERS_PACING } from "../demo";
import { withPersistedModes } from "../pacingPersistence";
import { sanitizeView } from "../registry";
import type { PacingMode } from "../types";
import { loadPacing } from "./pacingFeed";
import { toggles } from "./panelFeeds";

vi.mock("./panelFeeds", () => ({ toggles: vi.fn() }));

function setup(modes: Record<string, PacingMode>, registered = true, providers = {}) {
  const pacing = Object.fromEntries(Object.entries(modes).map(([id, mode]) => [id, { mode }]));
  vi.mocked(toggles).mockImplementation(async patch => {
    Object.assign(pacing, patch?.provider_pacing);
    return { provider_pacing: structuredClone(pacing), providers };
  });
  return vi.spyOn(api, "providersPacing").mockResolvedValue({
    ...DEMO_PROVIDERS_PACING, effective_verified: true,
    pacing: registered ? [{ ...DEMO_PROVIDERS_PACING.pacing[0], provider_id: "codex", mode: "normal" }] : [],
  });
}

describe("pacing reconciliation", () => {
  afterEach(() => { vi.restoreAllMocks(); vi.clearAllMocks(); });

  it.each(["slow", "burn", "catch_up"] as const)("keeps a confirmed %s over a stale normal snapshot", async mode => {
    setup({});
    const setting = await loadPacing();
    const updated = await setting.save({ ...setting.value, codex: { ...setting.value.codex, mode } });
    expect(updated.value.codex.mode).toBe(mode);
    expect(updated.note).toBeUndefined();
  });

  it.each([["auto", "normal"], ["normal", "auto"]] as const)(
    "round trips %s to %s without collapsing the selection", async (initial, target) => {
      setup({ codex: initial });
      const before = await loadPacing();
      expect(before.value.codex.mode).toBe(initial);
      const updated = await before.save({ ...before.value, codex: { ...before.value.codex, mode: target } });
      expect(toggles).toHaveBeenCalledWith({ provider_pacing: { codex: { mode: target } } });
      expect(updated.value.codex.mode).toBe(target);
      expect(updated.note).toBeUndefined();
      expect((await loadPacing()).value.codex.mode).toBe(target);
    },
  );

  it("can undo confirmed Burn while the registry remains offline", async () => {
    const registry = setup({ codex: "auto" });
    const before = await loadPacing();
    registry.mockRejectedValue(Error("offline"));
    const updated = await before.save({ ...before.value, codex: { ...before.value.codex, mode: "burn" } });
    expect(updated.value.codex.mode).toBe("burn");
    expect(updated.note).toContain("could not be verified");
    expect((await updated.save(before.value)).value.codex.mode).toBe("auto");
    expect(toggles).toHaveBeenCalledWith({ provider_pacing: { codex: { mode: "auto" } } });
  });

  it("warns about cloud Burn after clearing a hold without changing refill mode", async () => {
    setup({ codex: "hold", openai: "burn" });
    const before = await loadPacing();
    const updated = await before.save({ ...before.value, codex: { ...before.value.codex, mode: "auto" } });
    expect(updated.value.codex.mode).toBe("auto");
    expect(updated.note).toContain("openai Burn can still prioritize codex");
  });

  it("warns that the separate provider Burn switch survives a save to Auto", async () => {
    setup({ codex: "burn" }, true, { codex: { burn_mode: true } });
    const before = await loadPacing();
    expect(before.value.codex.mode).toBe("burn");
    const updated = await before.save({ ...before.value, codex: { ...before.value.codex, mode: "auto" } });
    expect(updated.value.codex.mode).toBe("auto");
    expect(updated.note).toContain("codex has a separate Burn switch enabled");
    expect(updated.note).toContain("Refill can still use Burn capacity");
    expect(toggles).toHaveBeenCalledWith({ provider_pacing: { codex: { mode: "auto" } } });
  });

  it("retains a daemon hold even when neither alias has a registry row", async () => {
    const registry = setup({}, false);
    const empty = { ...DEMO_PROVIDERS_PACING, pacing: [],
      registry: { ...DEMO_PROVIDERS_PACING.registry, providers: {} } };
    const view = sanitizeView(withPersistedModes(empty, { openai: "hold", unrelated: "burn" }));
    expect(view.persisted_modes).toEqual({ openai: "hold" });
    registry.mockResolvedValue(view);
    expect((await loadPacing()).value.codex.mode).toBe("hold");
  });
});
