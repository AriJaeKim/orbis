// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ImprovementLoops } from "./ImprovementLoops";
import { parseLoopCatalog, type LoopEntry, type LoopsClient } from "./loopsClient";
import { createPayload, schedulePatch, type ScheduleInput } from "./scheduleClient";

afterEach(cleanup);

const rawLoop = {
  id: "nightly-review", category: "improvement", name: "Nightly review", description: "Reviews open PRs.",
  enabled: false, default_enabled: false, opted_in: false, effective_active: false, inactive_reason: "disabled",
  cadence: "0 3 * * *", default_cadence: "0 3 * * *", provider: "claude", default_provider: "claude",
  has_override: false, updated_at_ms: 1,
};

describe("loop catalog", () => {
  it("parses loops and the scheduler, dropping malformed rows", () => {
    const catalog = parseLoopCatalog({
      loops: [rawLoop, { id: "broken" }],
      scheduler: { mode: "daemon", executes: true, degraded: false, reason: null },
    });
    expect(catalog.loops.map((l) => l.id)).toEqual(["nightly-review"]);
    expect(catalog.scheduler).toEqual({ mode: "daemon", executes: true, degraded: false, reason: null });
    expect(() => parseLoopCatalog({})).toThrow();
  });

  it("toggles a loop and shows the row the daemon returns", async () => {
    const loop = parseLoopCatalog({ loops: [rawLoop] }).loops[0];
    const enabled: LoopEntry = { ...loop, enabled: true, effectiveActive: true, inactiveReason: null };
    const client: LoopsClient = {
      list: vi.fn().mockResolvedValue({ loops: [loop], scheduler: null }),
      update: vi.fn().mockResolvedValue(enabled),
    };
    render(<ImprovementLoops client={client} />);
    fireEvent.click(await screen.findByRole("checkbox", { name: "Enabled" }));
    await waitFor(() => expect(client.update).toHaveBeenCalledWith("nightly-review", { enabled: true }));
    expect(await screen.findByText("Nightly review updated.")).toBeTruthy();
    expect(screen.getByText("Active")).toBeTruthy();
  });

  it("reports a failed read without rows", async () => {
    const client: LoopsClient = { list: vi.fn().mockRejectedValue(new Error("down")), update: vi.fn() };
    render(<ImprovementLoops client={client} />);
    expect(await screen.findByText("Loops could not be read from the daemon.")).toBeTruthy();
    expect(screen.queryByRole("checkbox")).toBeNull();
  });

  it("disables Refresh while loading and ignores a slow refresh that resolves after a newer update", async () => {
    const loop = parseLoopCatalog({ loops: [rawLoop] }).loops[0];
    const enabled: LoopEntry = { ...loop, enabled: true, effectiveActive: true, inactiveReason: null };
    let resolveSlowRefresh!: (value: { loops: LoopEntry[]; scheduler: null }) => void;
    const slowRefresh = new Promise<{ loops: LoopEntry[]; scheduler: null }>((resolve) => {
      resolveSlowRefresh = resolve;
    });
    const list = vi.fn()
      .mockResolvedValueOnce({ loops: [loop], scheduler: null })
      .mockReturnValueOnce(slowRefresh);
    const update = vi.fn().mockResolvedValue(enabled);
    const client: LoopsClient = { list, update };

    render(<ImprovementLoops client={client} />);
    const checkbox = await screen.findByRole("checkbox", { name: "Enabled" }) as HTMLInputElement;
    const refreshBtn = screen.getByRole("button", { name: "Refresh" }) as HTMLButtonElement;
    expect(refreshBtn.disabled).toBe(false);

    // Start a slow refresh; Refresh must be disabled while it is in flight.
    fireEvent.click(refreshBtn);
    expect(refreshBtn.disabled).toBe(true);

    // Perform an update while the slow refresh is still pending.
    fireEvent.click(checkbox);
    await waitFor(() => expect(update).toHaveBeenCalledWith("nightly-review", { enabled: true }));
    expect(await screen.findByText("Nightly review updated.")).toBeTruthy();
    expect(screen.getByText("Active")).toBeTruthy();

    // Now resolve the stale slow refresh with old disabled state; it must NOT overwrite the newer update.
    resolveSlowRefresh({ loops: [loop], scheduler: null });
    await Promise.resolve();
    await waitFor(() => expect(screen.getByText("Active")).toBeTruthy());
    expect((screen.getByRole("checkbox", { name: "Enabled" }) as HTMLInputElement).checked).toBe(true);
    expect(refreshBtn.disabled).toBe(false);
  });
});

describe("schedule route, provider and model", () => {
  const base: ScheduleInput = { name: "n", prompt: "p", cadence: { kind: "cron", expression: "0 9 * * *" } };

  it("omits blank provider and model on create and sends the route as execution_mode", () => {
    expect(createPayload({ ...base, provider: " ", model: "", route: "delegate" }))
      .toEqual({ ...base, execution_mode: "delegate" });
    expect(createPayload({ ...base, provider: "codex", model: "gpt-5" })).toEqual({ ...base, provider: "codex", model: "gpt-5" });
  });

  it("patches only changed fields and clears a removed provider", () => {
    const before = { ...base, provider: "codex", route: "console" as const };
    expect(schedulePatch(before, { ...base, provider: "", route: "direct" })).toEqual({ provider: "", execution_mode: "direct" });
    expect(schedulePatch(before, { ...before })).toEqual({});
  });
});
