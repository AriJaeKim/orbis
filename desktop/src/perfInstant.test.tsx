// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ImprovementLoops } from "./components/scheduled-tasks/ImprovementLoops";
import type { LoopCatalog, LoopsClient } from "./components/scheduled-tasks/loopsClient";
import { KeepAlive, useOnReshow } from "./KeepAlive";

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
