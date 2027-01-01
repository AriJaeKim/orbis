// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { AgentBrainPanel } from "./AgentBrainPanel";
import type { LoadAgentFiles } from "./agentFileSettings";
import { TAB_META, createDefaultAgentBrainState, loadAgentBrainState, saveAgentBrainState, type StorageLike } from "./agentBrainState";

function createMemoryStorage(): StorageLike {
  const store = new Map<string, string>();
  return {
    getItem: (key) => store.get(key) ?? null,
    setItem: (key, value) => {
      store.set(key, value);
    },
    removeItem: (key) => {
      store.delete(key);
    },
  };
}

function assertSelectedAndFocused(expectedIndex: number) {
  const expectedTab = TAB_META[expectedIndex];
  const tabs = screen.getAllByRole("tab");
  expect(tabs).toHaveLength(TAB_META.length);

  const activeButton = document.getElementById(`ab-tab-${expectedTab.id}`);
  expect(activeButton).not.toBeNull();
  expect(document.activeElement).toBe(activeButton);

  for (const [idx, tab] of TAB_META.entries()) {
    const el = tabs[idx];
    const isSelected = tab.id === expectedTab.id;
    expect(el.getAttribute("aria-selected")).toBe(String(isSelected));
    expect(el.tabIndex).toBe(isSelected ? 0 : -1);
    expect(el.getAttribute("aria-controls")).toBe(`ab-panel-${tab.id}`);
  }

  const panels = screen.getAllByRole("tabpanel");
  expect(panels).toHaveLength(1);
  expect(panels[0].id).toBe(activeButton!.getAttribute("aria-controls"));
  expect(panels[0].getAttribute("aria-labelledby")).toBe(activeButton!.id);
  expect(panels[0].querySelector(`[data-subview="${expectedTab.id}"]`)).not.toBeNull();
}

describe("AgentBrainPanel keyboard tab focus", () => {
  afterEach(() => {
    cleanup();
  });

  it("keeps document.activeElement and aria-selected in sync across ArrowRight, ArrowLeft, Home, and End with wraparound", () => {
    const onApplyDraft = vi.fn(async () => ({ ok: true as const }));
    render(
      <AgentBrainPanel
        initialState={createDefaultAgentBrainState()}
        storage={createMemoryStorage()}
        onApplyDraft={onApplyDraft}
      />,
    );

    const firstTab = document.getElementById(`ab-tab-${TAB_META[0].id}`)!;
    firstTab.focus();
    assertSelectedAndFocused(0);

    // Traverse forward across every tab and wrap back to index 0
    for (let step = 1; step <= TAB_META.length; step++) {
      fireEvent.keyDown(document.activeElement!, { key: "ArrowRight" });
      assertSelectedAndFocused(step % TAB_META.length);
    }

    // Wrap backward from first to last, then traverse backward to index 0
    for (let step = TAB_META.length - 1; step >= 0; step--) {
      fireEvent.keyDown(document.activeElement!, { key: "ArrowLeft" });
      assertSelectedAndFocused(step);
    }

    // End jumps to the last tab, Home jumps back to the first tab
    fireEvent.keyDown(document.activeElement!, { key: "End" });
    assertSelectedAndFocused(TAB_META.length - 1);

    fireEvent.keyDown(document.activeElement!, { key: "Home" });
    assertSelectedAndFocused(0);

    expect(onApplyDraft).not.toHaveBeenCalled();
  });

  it("allows Tab to enter the selected panel without triggering host Apply calls", () => {
    const onApplyDraft = vi.fn(async () => ({ ok: true as const }));
    render(
      <AgentBrainPanel
        initialTab="agents"
        initialState={createDefaultAgentBrainState()}
        storage={createMemoryStorage()}
        onApplyDraft={onApplyDraft}
      />,
    );

    const agentsTab = document.getElementById("ab-tab-agents")!;
    agentsTab.focus();
    assertSelectedAndFocused(TAB_META.findIndex((t) => t.id === "agents"));

    const panel = screen.getByRole("tabpanel");
    expect(panel.tabIndex).toBe(0);

    // Simulate Tab from the active tab into the selected panel
    fireEvent.keyDown(agentsTab, { key: "Tab" });
    panel.focus();
    expect(document.activeElement).toBe(panel);
    expect(onApplyDraft).not.toHaveBeenCalled();

    // Explicit click on the Apply button still invokes the host callback
    fireEvent.click(screen.getByRole("button", { name: "Apply agent files" }));
    expect(onApplyDraft).toHaveBeenCalledTimes(1);
  });
});

describe("host agent files", () => {
  afterEach(cleanup);

  const files = createDefaultAgentBrainState().agentFiles;
  const renderPanel = (loadAgentFiles: LoadAgentFiles, onApplyDraft = vi.fn(async () => ({ ok: true as const }))) => {
    render(
      <AgentBrainPanel
        initialTab="agents"
        initialState={createDefaultAgentBrainState()}
        storage={createMemoryStorage()}
        loadAgentFiles={loadAgentFiles}
        onApplyDraft={onApplyDraft}
      />,
    );
    return onApplyDraft;
  };

  it("applies only after the live files have loaded", async () => {
    const baselines = new Map([[files[0].id, { sha256: "a".repeat(64), rendered: "live" }]]);
    let finish!: (loaded: Awaited<ReturnType<LoadAgentFiles>>) => void;
    const onApplyDraft = renderPanel(() => new Promise((resolve) => { finish = resolve; }));
    expect(screen.queryByRole("button", { name: "Apply agent files" })?.hasAttribute("disabled") ?? true).toBe(true);
    expect(screen.getByText("Reading daemon agent files...")).toBeTruthy();
    const live = files.map((file) => ({ ...file, instructions: "Live." }));
    await act(async () => finish({ files: live, baselines, conflicts: [] }));
    fireEvent.click(screen.getByRole("button", { name: "Apply agent files" }));
    expect(onApplyDraft).toHaveBeenCalledWith({ section: "agents", files: live, baselines });
  });

  it.each(["draft", "host"] as const)("keeps a divergent unsaved draft on mount until the user picks the %s version", async (keep) => {
    const storage = createMemoryStorage();
    const draft = { ...files[0], instructions: "My unsaved edit.", enabled: false };
    const host = { ...files[0], instructions: "Host." };
    saveAgentBrainState({ ...createDefaultAgentBrainState(), agentFiles: [draft] }, storage);
    const baselines = new Map([[draft.id, { sha256: "a".repeat(64), rendered: "host" }]]);
    const load: LoadAgentFiles = async (local) => ({ files: [...local], baselines, conflicts: [{ host, content: "raw host file" }] });
    const onApplyDraft = vi.fn(async () => ({ ok: true as const }));
    render(<AgentBrainPanel initialTab="agents" storage={storage} loadAgentFiles={load} onApplyDraft={onApplyDraft} />);

    expect(await screen.findByText("raw host file")).toBeTruthy();
    const apply = screen.getByRole("button", { name: "Apply agent files" });
    expect(apply.hasAttribute("disabled")).toBe(true);
    expect(loadAgentBrainState(storage).agentFiles).toEqual([draft]);

    fireEvent.click(screen.getByRole("button", { name: keep === "draft" ? "Keep my draft" : "Discard draft and load host file" }));
    expect(screen.queryByText("raw host file")).toBeNull();
    const kept = keep === "draft" ? draft : { ...host, enabled: false };
    expect(loadAgentBrainState(storage).agentFiles).toEqual([kept]);
    fireEvent.click(apply);
    expect(onApplyDraft).toHaveBeenCalledWith({ section: "agents", files: [kept], baselines });
    await act(async () => {});
  });

  it("stays blocked when the live files cannot be read", async () => {
    renderPanel(async () => { throw new Error("offline"); });
    expect(await screen.findByText("Agent files unavailable. Reopen the panel to retry.")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Apply agent files" })?.hasAttribute("disabled") ?? true).toBe(true);
  });
});
