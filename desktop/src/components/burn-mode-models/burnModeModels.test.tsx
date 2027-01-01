// @vitest-environment jsdom
import { V1_ROUTES } from "../../generated/v1-client";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "../../App";
import { ViewActive } from "../../KeepAlive";
import { fetchBurnModeModels, patchBurnModeModels, type BurnModeModelsMap } from "../../daemonApi";
import { BurnModeModelsCard } from "./BurnModeModelsCard";
import {
  MAX_BURN_MODE_MODELS,
  MAX_MODEL_KEY_LEN,
  addBurnModeModel,
  applyBurnModeModelsPatchLocal,
  normalizeBurnModeModels,
  removeBurnModeModel,
  setBurnModeModel,
  summarizeBurnModeModels,
  validateModelKey,
} from "./burnModeModelsModel";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("burnModeModelsModel pure helpers", () => {
  it("validates valid and invalid model keys cleanly", () => {
    expect(validateModelKey("gemini-4-neon")).toEqual({
      valid: true,
      normalizedKey: "gemini-4-neon",
      errorCode: null,
      error: null,
    });
    expect(validateModelKey("  claude-opus-5-5  ")).toEqual({
      valid: true,
      normalizedKey: "claude-opus-5-5",
      errorCode: null,
      error: null,
    });
    expect(validateModelKey("gpt-5.4").valid).toBe(true);

    expect(validateModelKey("").errorCode).toBe("empty");
    expect(validateModelKey("   ").errorCode).toBe("empty");
    expect(validateModelKey("a".repeat(MAX_MODEL_KEY_LEN + 1)).errorCode).toBe("too_long");
    expect(validateModelKey("bad model").errorCode).toBe("invalid_chars");
    expect(validateModelKey("bad/model").errorCode).toBe("invalid_chars");
    expect(validateModelKey("bad\\model").errorCode).toBe("invalid_chars");
    expect(validateModelKey("bad..model").errorCode).toBe("invalid_chars");
    expect(validateModelKey("bad\nmodel").errorCode).toBe("invalid_chars");
  });

  it("supports add, toggle, remove, duplicate detection, and max override cap", () => {
    const start: BurnModeModelsMap = {
      "gemini-4-neon": true,
      "gemini-4-hydrogen": true,
      "claude-opus-5-5": false,
    };

    const dup = addBurnModeModel(start, "gemini-4-neon", false);
    expect(dup.ok).toBe(false);
    expect(dup.errorCode).toBe("duplicate");
    expect(dup.patch).toBeNull();

    const added = addBurnModeModel(start, "custom-fast-v2", true);
    expect(added.ok).toBe(true);
    expect(added.next["custom-fast-v2"]).toBe(true);
    expect(added.patch).toEqual({ "custom-fast-v2": true });

    const toggled = setBurnModeModel(added.next, "claude-opus-5-5", true);
    expect(toggled.ok).toBe(true);
    expect(toggled.next["claude-opus-5-5"]).toBe(true);
    expect(toggled.patch).toEqual({ "claude-opus-5-5": true });

    const missingToggle = setBurnModeModel(toggled.next, "unknown-model", true);
    expect(missingToggle.ok).toBe(false);
    expect(missingToggle.errorCode).toBe("not_found");

    const removed = removeBurnModeModel(toggled.next, "custom-fast-v2");
    expect(removed.ok).toBe(true);
    expect(removed.next["custom-fast-v2"]).toBeUndefined();
    expect(removed.patch).toEqual({ "custom-fast-v2": null });

    const full: BurnModeModelsMap = {};
    for (let i = 0; i < MAX_BURN_MODE_MODELS; i += 1) {
      full[`model-${i}`] = i % 2 === 0;
    }
    const overCap = addBurnModeModel(full, "one-too-many", true);
    expect(overCap.ok).toBe(false);
    expect(overCap.errorCode).toBe("limit_reached");
  });

  it("normalizes untrusted maps, summarizes counts, and applies local patches", () => {
    const cleaned = normalizeBurnModeModels({
      "gemini-4-neon": true,
      "bad/key": true,
      "non-bool": "yes",
      "claude-opus-5-5": false,
    });
    expect(cleaned).toEqual({
      "gemini-4-neon": true,
      "claude-opus-5-5": false,
    });
    expect(summarizeBurnModeModels(cleaned)).toEqual({
      total: 2,
      enabledCount: 1,
      disabledCount: 1,
      text: "1 ON · 1 OFF",
    });
    expect(summarizeBurnModeModels({}).text).toBe("No model overrides");

    const patched = applyBurnModeModelsPatchLocal(cleaned, {
      "gemini-4-neon": null,
      "gemini-4-hydrogen": true,
    });
    expect(patched).toEqual({
      "claude-opus-5-5": false,
      "gemini-4-hydrogen": true,
    });
  });
});

describe("BurnModeModelsCard UI", () => {
  it("keeps __proto__ as a model ID through load, toggle and removal", async () => {
    const loadModels = vi.fn().mockResolvedValue({ ok: true, burn_mode_models: { ["__proto__"]: false } });
    const saveModels = vi.fn().mockResolvedValueOnce({ ["__proto__"]: true }).mockResolvedValueOnce({});
    render(<BurnModeModelsCard loadModels={loadModels} saveModels={saveModels} />);
    const toggle = await screen.findByRole<HTMLInputElement>("checkbox", { name: "Burn mode for __proto__" });
    expect(toggle.checked).toBe(false);
    await act(async () => { fireEvent.click(toggle); });
    expect(saveModels).toHaveBeenCalledWith({ ["__proto__"]: true });
    expect(toggle.checked).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "Remove __proto__ override" }));
    await screen.findByTestId("burn-mode-models-empty");
    expect(saveModels).toHaveBeenLastCalledWith({ ["__proto__"]: null });
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("distinguishes an unavailable initial read from a confirmed empty map", async () => {
    const loadModels = vi.fn().mockResolvedValueOnce({ ok: false, burn_mode_models: {} })
      .mockResolvedValueOnce({ ok: true, burn_mode_models: {} });
    const view = (active: boolean) => <ViewActive.Provider value={active}>
      <BurnModeModelsCard loadModels={loadModels} />
    </ViewActive.Provider>;
    const { rerender } = render(view(true));
    expect((await screen.findByRole("alert")).textContent).toMatch(/unavailable/i);
    expect(screen.queryByTestId("burn-mode-models-empty")).toBeNull();
    rerender(view(false));
    rerender(view(true));
    expect(await screen.findByTestId("burn-mode-models-empty")).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("retains confirmed overrides on a failed refresh and clears them on a valid empty map", async () => {
    const loadModels = vi.fn().mockResolvedValueOnce({ ok: true, burn_mode_models: { alpha: false } })
      .mockResolvedValueOnce({ ok: false, burn_mode_models: {} })
      .mockResolvedValueOnce({ ok: true, burn_mode_models: {} });
    const view = (active: boolean) => <ViewActive.Provider value={active}>
      <BurnModeModelsCard loadModels={loadModels} />
    </ViewActive.Provider>;
    const { rerender } = render(view(true));
    await screen.findByText("alpha");
    rerender(view(false));
    rerender(view(true));
    expect((await screen.findByRole("alert")).textContent).toMatch(/stale/i);
    expect(screen.getByRole<HTMLInputElement>("checkbox", { name: "Burn mode for alpha" }).checked).toBe(false);
    rerender(view(false));
    rerender(view(true));
    expect(await screen.findByTestId("burn-mode-models-empty")).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("rolls back unconfirmed toggles and removals, accepting an empty map for the last removal", async () => {
    const saveModels = vi.fn().mockResolvedValueOnce({}).mockResolvedValueOnce({ alpha: true })
      .mockResolvedValueOnce({ alpha: false }).mockResolvedValueOnce({});
    render(<BurnModeModelsCard initialModels={{ alpha: false }} saveModels={saveModels} />);
    const toggle = () => screen.getByRole<HTMLInputElement>("checkbox", { name: "Burn mode for alpha" });
    await act(async () => { fireEvent.click(toggle()); });
    expect(toggle().checked).toBe(false);
    expect(screen.getByRole("alert").textContent).toMatch(/confirm/i);
    const remove = () => screen.getByRole("button", { name: "Remove alpha override" });
    await act(async () => { fireEvent.click(remove()); });
    expect(toggle().checked).toBe(false);
    expect(screen.getByRole("alert")).toBeTruthy();
    await act(async () => { fireEvent.click(toggle()); });
    expect(toggle().checked).toBe(false);
    expect(screen.getByRole("alert")).toBeTruthy();
    await act(async () => { fireEvent.click(remove()); });
    expect(screen.getByTestId("burn-mode-models-empty")).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("preserves a custom draft on a missing confirmation and accepts an authoritative retry", async () => {
    const saveModels = vi.fn().mockResolvedValueOnce(undefined)
      .mockResolvedValueOnce({ alpha: true, beta: false });
    render(<BurnModeModelsCard initialModels={{}} saveModels={saveModels} />);
    const input = screen.getByTestId<HTMLInputElement>("burn-mode-model-input");
    fireEvent.change(input, { target: { value: "alpha" } });
    const add = screen.getByRole("button", { name: "Add model" });
    fireEvent.click(add);
    expect((await screen.findByRole("alert")).textContent).toMatch(/confirm/i);
    expect(input.value).toBe("alpha");
    expect(screen.queryByText("alpha")).toBeNull();
    fireEvent.click(add);
    await screen.findByText("beta");
    expect(screen.getByText("alpha")).toBeTruthy();
    expect(input.value).toBe("");
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it.each([
    { ok: true, toggles: {} },
    { ok: false, toggles: { burn_mode_models: {} } },
    { ok: true, toggles: { burn_mode_models: { alpha: "false" } } },
  ])("rejects failed or malformed maps on read and save (%j)", async (reply) => {
    vi.stubGlobal("fetch", vi.fn(async () => Response.json(reply)));
    expect((await fetchBurnModeModels()).ok).toBe(false);
    await expect(patchBurnModeModels({ alpha: null })).rejects.toThrow();
  });

  it.each(["success", "error"])("keeps a saved preset after a late initial load (%s)", async (result) => {
    let release!: () => void;
    const gate = new Promise<void>((resolve) => { release = resolve; });
    const loadModels = async () => {
      await gate;
      if (result === "error") throw new Error("stale load");
      return { ok: true, burn_mode_models: { "gemini-4-neon": false } };
    };
    const saveModels = vi.fn(async () => ({ "gemini-4-neon": true }));
    render(<BurnModeModelsCard loadModels={loadModels} saveModels={saveModels} />);
    await act(async () => { fireEvent.click(screen.getByTestId("burn-mode-preset-gemini-4-neon")); });
    expect(saveModels).toHaveBeenCalledOnce();
    await act(async () => { release(); });
    const toggle = screen.getByRole("checkbox", { name: "Burn mode for gemini-4-neon" }) as HTMLInputElement;
    expect(toggle.checked).toBe(true);
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("renders per-model toggles and supports toggle, add custom, validation, and remove", async () => {
    let serverState: BurnModeModelsMap = {
      "gemini-4-neon": true,
      "gemini-4-hydrogen": true,
      "claude-opus-5-5": false,
    };

    const saveModels = vi.fn(async (patch: Record<string, boolean | null>) => {
      serverState = applyBurnModeModelsPatchLocal(serverState, patch);
      return serverState;
    });

    render(<BurnModeModelsCard initialModels={serverState} saveModels={saveModels} />);

    expect(screen.getByTestId("burn-model-row-gemini-4-neon")).toBeTruthy();
    expect(screen.getByTestId("burn-model-row-gemini-4-hydrogen")).toBeTruthy();
    expect(screen.getByTestId("burn-model-row-claude-opus-5-5")).toBeTruthy();

    const opusCheckbox = screen.getByRole("checkbox", {
      name: "Burn mode for claude-opus-5-5",
    }) as HTMLInputElement;
    expect(opusCheckbox.checked).toBe(false);

    // Toggle claude-opus-5-5 ON
    fireEvent.click(opusCheckbox);
    await waitFor(() => {
      expect(saveModels).toHaveBeenCalledWith({ "claude-opus-5-5": true });
    });
    expect((screen.getByRole("checkbox", { name: "Burn mode for claude-opus-5-5" }) as HTMLInputElement).checked).toBe(
      true,
    );

    // Reject invalid model ID
    const input = screen.getByTestId("burn-mode-model-input") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "bad/model name" } });
    fireEvent.click(screen.getByTestId("burn-mode-model-add-btn"));
    expect(screen.getByTestId("burn-mode-models-error").textContent).toContain("printable ASCII");

    // Add valid custom model override
    fireEvent.change(input, { target: { value: "my-custom-model-v1" } });
    fireEvent.change(screen.getByTestId("burn-mode-model-choice"), { target: { value: "off" } });
    fireEvent.click(screen.getByTestId("burn-mode-model-add-btn"));

    await waitFor(() => {
      expect(saveModels).toHaveBeenCalledWith({ "my-custom-model-v1": false });
    });
    expect(screen.getByTestId("burn-model-row-my-custom-model-v1")).toBeTruthy();

    // Remove custom model override
    fireEvent.click(screen.getByRole("button", { name: "Remove my-custom-model-v1 override" }));
    await waitFor(() => {
      expect(saveModels).toHaveBeenCalledWith({ "my-custom-model-v1": null });
    });
    expect(screen.queryByTestId("burn-model-row-my-custom-model-v1")).toBeNull();
  });

  it("rolls back optimistic state and shows an alert when save fails", async () => {
    const saveModels = vi.fn(async () => {
      throw new Error("Daemon unavailable");
    });

    render(<BurnModeModelsCard initialModels={{ "gemini-4-neon": true }} saveModels={saveModels} />);
    const checkbox = screen.getByRole("checkbox", { name: "Burn mode for gemini-4-neon" }) as HTMLInputElement;
    expect(checkbox.checked).toBe(true);

    fireEvent.click(checkbox);
    await waitFor(() => {
      expect(screen.getByTestId("burn-mode-models-error").textContent).toContain("Daemon unavailable");
    });
    expect((screen.getByRole("checkbox", { name: "Burn mode for gemini-4-neon" }) as HTMLInputElement).checked).toBe(
      true,
    );
  });

  it("loads and patches via the toggles HTTP fallback cleanly with same-origin credentials", async () => {
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === "string" ? input : input.toString();
      if (url === V1_ROUTES.getToggles && (!init || !init.method)) {
        expect(init?.credentials).toBe("same-origin");
        return new Response(
          JSON.stringify({
            schema_version: 1,
            toggles: { burn_mode_models: { "gemini-4-neon": true } },
            provider_pacing: {},
          }),
          { status: 200 },
        );
      }
      if (url === V1_ROUTES.patchToggles && init?.method === "PATCH") {
        expect(init?.credentials).toBe("same-origin");
        return new Response(
          JSON.stringify({
            schema_version: 1,
            ok: true,
            toggles: { burn_mode_models: { "gemini-4-neon": false } },
            provider_pacing: {},
          }),
          { status: 200 },
        );
      }
      return new Response("Not Found", { status: 404 });
    });
    vi.stubGlobal("fetch", fetchMock);

    const loaded = await fetchBurnModeModels();
    expect(loaded).toEqual({ ok: true, burn_mode_models: { "gemini-4-neon": true } });

    const patched = await patchBurnModeModels({ "gemini-4-neon": false });
    expect(patched).toEqual({ "gemini-4-neon": false });
  });

  it("mounts Per-Model Burn Mode Overrides inside the Providers (Timeline) view", () => {
    const { container } = render(<App initialView="providers" />);
    expect(container.innerHTML).toContain("Per-Model Burn Mode Overrides");
    expect(screen.getByTestId("burn-mode-models-card")).toBeTruthy();
  });
});
