// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { useState, type ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { AutoTaskRoutingSettings } from "./components/auto-task-routing/AutoTaskRoutingSettings";
import type { RoutingClient, RoutingSettings } from "./components/auto-task-routing/autoTaskRoutingClient";
import { createDefaultDynamicRagConfig, DynamicRagSettingsCard } from "./components/dynamic-rag";
import { ImprovementLoops } from "./components/scheduled-tasks/ImprovementLoops";
import { parseScheduleList, type ScheduleClient } from "./components/scheduled-tasks/scheduleClient";
import { ScheduledTasksPanel } from "./components/scheduled-tasks/ScheduledTasksPanel";
import type { LoopCatalog, LoopsClient } from "./components/scheduled-tasks/loopsClient";
import { KeepAlive, useOnReshow } from "./KeepAlive";
import { UpdatesView } from "./UpdatesPanel";
import { daemonUpdater } from "./updatesApi";

vi.mock("./updatesApi", async (importOriginal) => ({
  ...await importOriginal<typeof import("./updatesApi")>(),
  daemonUpdater: vi.fn(),
}));

afterEach(cleanup);

const loop = {
  id: "a", name: "Nightly", cadence: "0 1 * * *", provider: "p", enabled: false,
  defaultCadence: "0 1 * * *", defaultProvider: "p", effectiveActive: false, hasOverride: false,
};
const catalog = { loops: [loop], scheduler: null } as unknown as LoopCatalog;

describe("KeepAlive", () => {
  it("ignores unrelated ticks while hidden or unchanged, keeps drafts, and revalidates on reshow", () => {
    const renders = vi.fn();
    const reshown = vi.fn();
    function Form({ tick }: { tick: number }) {
      const [draft, setDraft] = useState("");
      useOnReshow(reshown);
      renders();
      return <input aria-label="draft" data-tick={tick} value={draft} onChange={(e) => setDraft(e.target.value)} />;
    }
    const view = (active: boolean, tick: number) => (
      <KeepAlive active={active} deps={[]}><Form tick={tick} /></KeepAlive>
    );
    const { rerender, container } = render(view(false, 0));
    expect(container.innerHTML).toBe("");
    rerender(view(true, 1));
    fireEvent.change(screen.getByLabelText("draft"), { target: { value: "typed" } });
    const settled = renders.mock.calls.length;
    rerender(view(true, 2));
    rerender(view(false, 3));
    const hidden = renders.mock.calls.length;
    rerender(view(false, 4));
    expect(renders.mock.calls.length).toBe(hidden);
    expect(hidden - settled).toBeLessThanOrEqual(1);
    expect(container.querySelector(".fw-view")?.hasAttribute("hidden")).toBe(true);
    expect(reshown).not.toHaveBeenCalled();
    rerender(view(true, 5));
    expect((screen.getByLabelText("draft") as HTMLInputElement).value).toBe("typed");
    expect(reshown).toHaveBeenCalledTimes(1);
  });
});

describe("cached views and optimistic saves", () => {
  it("paints cached loops on remount without a loading frame", async () => {
    const list = vi.fn().mockResolvedValue(catalog);
    const client = { list, update: vi.fn() } as unknown as LoopsClient;
    const first = render(<ImprovementLoops client={client} />);
    await screen.findByText("Nightly");
    first.unmount();
    list.mockReturnValue(new Promise(() => undefined));
    render(<ImprovementLoops client={client} />);
    expect(screen.getByText("Nightly")).toBeTruthy();
    expect(screen.queryByText("Loading loops…")).toBeNull();
  });

  it("flips a loop toggle before the daemon replies and reverts a refused one", async () => {
    let refuse: (reason: Error) => void = () => undefined;
    const client = {
      list: vi.fn().mockResolvedValue(catalog),
      update: vi.fn(() => new Promise((_, reject) => { refuse = reject; })),
    } as unknown as LoopsClient;
    render(<ImprovementLoops client={client} />);
    const box = await screen.findByRole("checkbox") as HTMLInputElement;
    fireEvent.click(box);
    expect((screen.getByRole("checkbox") as HTMLInputElement).checked).toBe(true);
    await act(async () => { refuse(new Error("no")); });
    expect((screen.getByRole("checkbox") as HTMLInputElement).checked).toBe(false);
  });
});

function retained(child: ReactNode) {
  const view = (active: boolean) => <KeepAlive active={active} deps={[]}>{child}</KeepAlive>;
  const { rerender } = render(view(true));
  return { reshow: async () => { rerender(view(false)); await act(async () => { rerender(view(true)); }); } };
}

describe("retained Settings cards", () => {
  it("re-reads the RAG policy on reshow and clears a failed save", async () => {
    const value = createDefaultDynamicRagConfig();
    const save = vi.fn().mockRejectedValue(new Error("no"));
    const feed = vi.fn().mockResolvedValue({ value, save });
    const card = retained(<DynamicRagSettingsCard feed={feed} />);
    await screen.findByText(/Daemon default profile/);
    await act(async () => { fireEvent.click(screen.getAllByRole("radio").find((r) => !(r as HTMLInputElement).checked)!); });
    expect(screen.getByRole("alert")).toBeTruthy();
    await card.reshow();
    expect(feed).toHaveBeenCalledTimes(2);
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("reloads clean routing rules on reshow and leaves an edited draft alone", async () => {
    const settings = (label: string): RoutingSettings => ({
      toggles: { auto_routing_rules: [
        { id: "standard", label, tier: "standard", model: "auto", effort: "medium", match_keywords: ["a"], enabled: true },
      ] },
      auto_routing_models: { light: ["auto"], standard: ["auto"], complex: ["auto"] },
    });
    const load = vi.fn().mockResolvedValue(settings("First"));
    const card = retained(<AutoTaskRoutingSettings client={{ load, save: vi.fn() } as unknown as RoutingClient} />);
    const input = await screen.findByLabelText("Label") as HTMLInputElement;
    load.mockResolvedValue(settings("Second"));
    await card.reshow();
    expect(input.value).toBe("Second");

    let reply: (value: RoutingSettings) => void = () => undefined;
    load.mockReturnValue(new Promise((resolve) => { reply = resolve; }));
    await card.reshow();
    fireEvent.change(input, { target: { value: "Typed" } });
    await act(async () => { reply(settings("Late")); });
    expect(input.value).toBe("Typed");
    await card.reshow();
    expect(load).toHaveBeenCalledTimes(3);
  });

  it("re-reads the auto-updater on reshow", async () => {
    vi.mocked(daemonUpdater).mockResolvedValue(
      { enabled: true, removed: false, rollbackSha: null, binarySha: null, cleared: null });
    const card = retained(<UpdatesView status={null} path="" channel="stable" airgap checking={false} result={null} />);
    await screen.findByText("Enabled");
    await card.reshow();
    expect(daemonUpdater).toHaveBeenCalledTimes(2);
  });
});

describe("schedule reshow during a save", () => {
  it("drops a background list read that began before the toggle", async () => {
    const list = () => parseScheduleList({ schedules: [
      { id: "a", name: "Nightly", prompt: "p", cadence: { kind: "interval", interval_secs: 3600 }, status: "active",
        next_run_at_ms: 1, run_count: 0 },
    ] });
    let reply: (value: ReturnType<typeof list>) => void = () => undefined;
    const client = {
      list: vi.fn().mockResolvedValue(list()),
      edit: vi.fn(() => new Promise(() => undefined)),
    } as unknown as ScheduleClient;
    const card = retained(<ScheduledTasksPanel client={client} />);
    await screen.findByRole("button", { name: "Pause" });
    vi.mocked(client.list).mockReturnValue(new Promise((resolve) => { reply = resolve; }));
    await card.reshow();
    fireEvent.click(screen.getByRole("button", { name: "Pause" }));
    await act(async () => { reply(list()); });
    expect(screen.getByRole("button", { name: "Resume" })).toBeTruthy();
  });
});
