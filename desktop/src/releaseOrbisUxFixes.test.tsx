// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: () => false,
  invoke: vi.fn(),
}));

import { App, Overview } from "./App";
import { GuideBanner } from "./CollapsibleCard";
import { QueueBookmarksPanel } from "./QueueBookmarksPanel";
import type { QueueItemView } from "./queueBookmarksModel";
import {
  AUTOMATIC_ORCHESTRATOR_ID,
  AUTOMATIC_ORCHESTRATOR_LABEL,
  HUMAN_PRIORITY_OPTIONS,
  PUBLIC_BRAND_TITLE,
  TECHNICAL_PRIORITY_OPTIONS,
  formatPriorityLabel,
  getPriorityOptionsForMode,
  isOrchestratorLockedAutomatic,
  resolveOrchestratorChoice,
} from "./releaseUx";
import { DesktopLayoutCanvas } from "./components/layout-canvas/DesktopLayoutCanvas";
import {
  LAYOUT_ELEMENT_DRAG_MIME,
  detachElementToGrid,
  encodeElementDragPayload,
  moveElementToContainer,
  resetDetachedElements,
  resetLayoutForPreset,
  returnElementToOrigin,
  validateLayoutCanvasState,
  type LayoutChildElement,
} from "./components/layout-canvas/layoutCanvasState";
import { DraggableDashboardGrid } from "./components/dashboard-grid/DraggableDashboardGrid";
import {
  GRID_ELEMENT_DRAG_MIME,
  createDefaultElementPlacements,
  detachGridElement,
  moveGridElementToCard,
  returnGridElementToOrigin,
  type GridCardItem,
} from "./components/dashboard-grid/draggableGridModel";
import { LiveChatComposerPanel } from "./components/live-chat/LiveChatComposerPanel";
import { OrchestratorPage } from "./components/orchestrator-page/OrchestratorPage";
import { NewProjectModal } from "./components/project-create";
import { DEMO_SNAPSHOT } from "./demo";

interface FsNodeMod {
  readFileSync: (path: string, encoding: "utf8") => string;
}

interface PathNodeMod {
  resolve: (...parts: string[]) => string;
}

afterEach(() => {
  cleanup();
});

describe("Release Blocker 1 — Public Orbis UI branding", () => {
  it("sets public UI title in index.html, Tauri window title, App nav, GuideBanner, and LiveChatComposer", async () => {
    const fsModName = "node:fs";
    const pathModName = "node:path";
    const fs = (await import(/* @vite-ignore */ fsModName)) as FsNodeMod;
    const path = (await import(/* @vite-ignore */ pathModName)) as PathNodeMod;

    const indexHtml = fs.readFileSync(path.resolve("index.html"), "utf8");
    expect(indexHtml).toContain(`<title>${PUBLIC_BRAND_TITLE}</title>`);

    const tauriConf = JSON.parse(
      fs.readFileSync(path.resolve("src-tauri", "tauri.conf.json"), "utf8"),
    ) as { identifier: string; productName: string; app: { windows: Array<{ title: string }> } };
    expect(tauriConf.app.windows[0]?.title).toBe(PUBLIC_BRAND_TITLE);
    // Internal identifier stays unchanged per scope rule.
    expect(tauriConf.identifier).toBe("app.fleetwatch.desktop");

    const appHtml = renderToStaticMarkup(<App />);
    expect(appHtml).toContain(`aria-label="${PUBLIC_BRAND_TITLE}"`);
    expect(appHtml).toContain(`>${PUBLIC_BRAND_TITLE}</div>`);

    const guideHtml = renderToStaticMarkup(
      <GuideBanner
        snap={null}
        mode="new"
        dismissed={false}
        minimized={false}
        onToggleMinimize={() => undefined}
        onDismiss={() => undefined}
        onRestore={() => undefined}
      />,
    );
    expect(guideHtml).toContain(`aria-label="${PUBLIC_BRAND_TITLE} Guide"`);
    expect(guideHtml).toContain(PUBLIC_BRAND_TITLE);

    const chatHtml = renderToStaticMarkup(<LiveChatComposerPanel threadId="t-brand" />);
    expect(chatHtml).toContain(`What should ${PUBLIC_BRAND_TITLE} build or check next?`);
  });
});

describe("Release Blocker 2(a) — Rearranging elements out of parent containers onto another container or main grid with clean reset/return", () => {
  it("supports detaching, moving across containers, returning to origin, and resetting in layoutCanvasState", () => {
    const base = resetLayoutForPreset("Default");
    const initialElements: LayoutChildElement[] = [
      { id: "el-quota-bar", label: "5h Quota Bar", originTileId: "quotas", parentTileId: "quotas" },
      { id: "el-prompt-tips", label: "Prompt Tips", originTileId: "composer", parentTileId: "composer" },
    ];

    const detached = detachElementToGrid(initialElements, "el-quota-bar");
    expect(detached[0]?.parentTileId).toBeNull();
    expect(detached[0]?.originTileId).toBe("quotas");

    const movedToComposer = moveElementToContainer(detached, base.tiles, "el-quota-bar", "composer");
    expect(movedToComposer[0]?.parentTileId).toBe("composer");
    expect(movedToComposer[0]?.originTileId).toBe("quotas");

    const validated = validateLayoutCanvasState({ ...base, elements: movedToComposer }, "Default");
    expect(validated.elements?.[0]?.parentTileId).toBe("composer");

    const returned = returnElementToOrigin(movedToComposer, base.tiles, "el-quota-bar");
    expect(returned[0]?.parentTileId).toBe("quotas");

    const detachedBoth = detachElementToGrid(detachElementToGrid(initialElements, "el-quota-bar"), "el-prompt-tips");
    const resetAll = resetDetachedElements(detachedBoth, base.tiles);
    expect(resetAll.every((el) => el.parentTileId === el.originTileId)).toBe(true);
  });

  it("allows taking elements out of tiles onto the main grid, moving across tiles, and returning/resetting in DesktopLayoutCanvas", () => {
    const initialElements: LayoutChildElement[] = [
      { id: "el-meter", label: "Weekly Meter", originTileId: "quotas", parentTileId: "quotas" },
    ];
    render(
      <DesktopLayoutCanvas
        storage={null}
        initialPreset="Default"
        initialEditMode={true}
        initialElements={initialElements}
      />,
    );

    // Starts inside quotas tile
    expect(document.querySelector('[data-tile-elements="quotas"] [data-child-element-id="el-meter"]')).toBeTruthy();

    // Detach element out of quotas onto the main grid
    fireEvent.click(document.querySelector('[data-detach-element="el-meter"]') as HTMLElement);
    expect(document.querySelector('[data-detached-element-id="el-meter"]')).toBeTruthy();
    expect(document.querySelector('[data-tile-elements="quotas"] [data-child-element-id="el-meter"]')).toBeNull();

    // Drag detached element into another container tile (composer)
    const composerTile = document.querySelector('[data-tile-id="composer"]') as HTMLElement;
    const transfer = {
      getData: (mime: string) =>
        mime === LAYOUT_ELEMENT_DRAG_MIME ? "el-meter" : encodeElementDragPayload("el-meter"),
    };
    fireEvent.drop(composerTile, { dataTransfer: transfer });
    expect(document.querySelector('[data-tile-elements="composer"] [data-child-element-id="el-meter"]')).toBeTruthy();

    // Cleanly return element back to its original parent (quotas)
    fireEvent.click(document.querySelector('[data-return-element="el-meter"]') as HTMLElement);
    expect(document.querySelector('[data-tile-elements="quotas"] [data-child-element-id="el-meter"]')).toBeTruthy();

    // Detach again, then Reset Preset returns it cleanly to quotas
    fireEvent.click(document.querySelector('[data-detach-element="el-meter"]') as HTMLElement);
    expect(document.querySelector('[data-detached-element-id="el-meter"]')).toBeTruthy();
    fireEvent.click(screen.getByTestId("reset-preset-btn"));
    expect(document.querySelector('[data-detached-element-id="el-meter"]')).toBeNull();
    expect(document.querySelector('[data-tile-elements="quotas"] [data-child-element-id="el-meter"]')).toBeTruthy();
  });

  it("allows detaching and cross-card moving of child elements with clean reset in DraggableDashboardGrid", () => {
    const cards: GridCardItem[] = [
      { id: "card-a", title: "Card A", elements: [{ id: "widget-1", title: "Widget One" }] },
      { id: "card-b", title: "Card B" },
    ];

    const defaults = createDefaultElementPlacements(cards);
    expect(defaults).toEqual({ "widget-1": "card-a" });
    const detached = detachGridElement(defaults, "widget-1");
    expect(detached["widget-1"]).toBeNull();
    const moved = moveGridElementToCard(detached, "widget-1", "card-b", cards);
    expect(moved["widget-1"]).toBe("card-b");
    expect(returnGridElementToOrigin(moved, "widget-1", cards)["widget-1"]).toBe("card-a");

    render(
      <DraggableDashboardGrid
        cards={cards}
        renderCard={(card) => <p>{card.title}</p>}
        storageKey="test-grid-order-orbis"
        elementStorageKey="test-grid-el-orbis"
      />,
    );

    expect(document.querySelector('[data-card-elements="card-a"] [data-grid-element-id="widget-1"]')).toBeTruthy();

    // Take element OUT of Card A onto main grid
    fireEvent.click(document.querySelector('[data-detach-grid-element="widget-1"]') as HTMLElement);
    expect(document.querySelector('[data-detached-grid-element-id="widget-1"]')).toBeTruthy();

    // Drop element into Card B
    const cardB = document.querySelector('[data-dashboard-card-id="card-b"]') as HTMLElement;
    fireEvent.drop(cardB, {
      dataTransfer: {
        types: [GRID_ELEMENT_DRAG_MIME],
        getData: () => "widget-1",
      },
    });
    expect(document.querySelector('[data-card-elements="card-b"] [data-grid-element-id="widget-1"]')).toBeTruthy();

    // Reset layout returns element cleanly to Card A
    fireEvent.click(screen.getByRole("button", { name: "Reset layout" }));
    expect(document.querySelector('[data-card-elements="card-a"] [data-grid-element-id="widget-1"]')).toBeTruthy();
  });
});

describe("Release Blocker 2(b) — Prominent '+ New Project' CTA & creation dialog in Default mode", () => {
  it("renders a prominently sized '+ New Project' button in Default mode and opens a prominent creation dialog", () => {
    const html = renderToStaticMarkup(
      <Overview
        snap={{ data: DEMO_SNAPSHOT, offline: null, error: null, errorCode: null }}
        providers={null}
        now={Date.parse("2026-12-10T12:00:00Z")}
        busy={false}
        mode="new"
        onRefresh={() => undefined}
        onNewProject={() => undefined}
      />,
    );
    expect(html).toContain('data-testid="new-project-btn"');
    expect(html).toContain('data-prominent="true"');
    expect(html).toContain("is-prominent");
    expect(html).toContain("+ New Project");

    const onCreate = vi.fn();
    render(<NewProjectModal open={true} mode="new" onClose={() => undefined} onCreate={onCreate} />);
    expect(screen.getByTestId("new-project-modal").getAttribute("data-prominent")).toBe("true");
    fireEvent.change(screen.getByLabelText("Project Name"), { target: { value: "Orbis Launch" } });
    fireEvent.click(screen.getByTestId("create-project-submit"));
    expect(onCreate).toHaveBeenCalledTimes(1);
    expect(onCreate.mock.calls[0]?.[0]).toMatchObject({
      name: "Orbis Launch",
      orchestrator: AUTOMATIC_ORCHESTRATOR_ID,
    });
  });
});

describe("Release Blocker 2(c) — Plain human priority labels in Default & Creative/Vibe modes, P1-P9 in Engineer/Complex", () => {
  it("maps priorities to plain human labels in Default/Vibe/Creative modes and preserves P1-P9 in Engineer/Complex/Pro", () => {
    expect(HUMAN_PRIORITY_OPTIONS.map((o) => o.label)).toEqual([
      "Top Priority",
      "High",
      "Normal",
      "Low",
      "Later",
    ]);
    expect(TECHNICAL_PRIORITY_OPTIONS.map((o) => o.label)).toEqual([
      "P1",
      "P2",
      "P3",
      "P4",
      "P5",
      "P6",
      "P7",
      "P8",
      "P9",
    ]);

    for (const simplifiedMode of ["new", "vibe", "Default", "Vibe", "creative"] as const) {
      expect(formatPriorityLabel("p1", simplifiedMode)).toBe("Top Priority");
      expect(formatPriorityLabel("p2", simplifiedMode)).toBe("High");
      expect(formatPriorityLabel("p4", simplifiedMode)).toBe("Normal");
      expect(formatPriorityLabel("p6", simplifiedMode)).toBe("Low");
      expect(formatPriorityLabel("p8", simplifiedMode)).toBe("Later");
      expect(getPriorityOptionsForMode(simplifiedMode)).toEqual(HUMAN_PRIORITY_OPTIONS);
    }

    for (const technicalMode of ["pro", "Engineer", "Complex"] as const) {
      expect(formatPriorityLabel("p1", technicalMode)).toBe("P1");
      expect(formatPriorityLabel("p2", technicalMode)).toBe("P2");
      expect(formatPriorityLabel("p9", technicalMode)).toBe("P9");
      expect(getPriorityOptionsForMode(technicalMode)).toEqual(TECHNICAL_PRIORITY_OPTIONS);
    }
  });

  it("hides P1-P9 jargon in NewProjectModal and QueueBookmarksPanel for Default/Vibe modes and keeps P1-P9 for Engineer/Pro", () => {
    const defaultModalHtml = renderToStaticMarkup(
      <NewProjectModal open={true} mode="vibe" onClose={() => undefined} onCreate={() => undefined} />,
    );
    expect(defaultModalHtml).toContain("Top Priority");
    expect(defaultModalHtml).toContain("High");
    expect(defaultModalHtml).toContain("Normal");
    expect(defaultModalHtml).toContain("Low");
    expect(defaultModalHtml).toContain("Later");
    expect(defaultModalHtml).not.toMatch(/>P[1-9]</);

    const engineerModalHtml = renderToStaticMarkup(
      <NewProjectModal open={true} mode="Engineer" onClose={() => undefined} onCreate={() => undefined} />,
    );
    expect(engineerModalHtml).toContain(">P1<");
    expect(engineerModalHtml).toContain(">P2<");
    expect(engineerModalHtml).toContain(">P9<");

    const sampleItems: QueueItemView[] = [
      { id: "q1", title: "Task One", track: "UI", status: "todo", priority: "p1" },
      { id: "q2", title: "Task Two", track: "UI", status: "todo", priority: "p2" },
      { id: "q3", title: "Task Three", track: "UI", status: "todo", priority: "p8" },
    ];
    const vibeQueueHtml = renderToStaticMarkup(
      <QueueBookmarksPanel queueItems={sampleItems} bookmarks={[]} mode="vibe" />,
    );
    expect(vibeQueueHtml).toContain("Top Priority");
    expect(vibeQueueHtml).toContain("High");
    expect(vibeQueueHtml).toContain("Later");
    expect(vibeQueueHtml).not.toMatch(/>P[0-9]</);

    const complexQueueHtml = renderToStaticMarkup(
      <QueueBookmarksPanel queueItems={sampleItems} bookmarks={[]} mode="Complex" />,
    );
    expect(complexQueueHtml).toContain(">P1<");
    expect(complexQueueHtml).toContain(">P2<");
    expect(complexQueueHtml).toContain(">P8<");
  });
});

describe("Release Blocker 2(d) — Orchestrator defaults and locks to Automatic in Default & Creative/Vibe modes", () => {
  it("enforces Automatic orchestrator policy for Default/Creative/Vibe and allows manual override in Engineer/Complex/Pro", () => {
    for (const simplifiedMode of ["new", "vibe", "Default", "Vibe", "creative"] as const) {
      expect(isOrchestratorLockedAutomatic(simplifiedMode)).toBe(true);
      expect(resolveOrchestratorChoice(simplifiedMode, "claude")).toBe(AUTOMATIC_ORCHESTRATOR_ID);
    }
    for (const technicalMode of ["pro", "Engineer", "Complex"] as const) {
      expect(isOrchestratorLockedAutomatic(technicalMode)).toBe(false);
      expect(resolveOrchestratorChoice(technicalMode)).toBe(AUTOMATIC_ORCHESTRATOR_ID);
      expect(resolveOrchestratorChoice(technicalMode, "claude")).toBe("claude");
    }
  });

  it("locks Orchestrator to Automatic without a manual picker in NewProjectModal, OrchestratorPage, and LiveChatComposerPanel", async () => {
    // 1. NewProjectModal
    const vibeModalHtml = renderToStaticMarkup(
      <NewProjectModal open={true} mode="vibe" onClose={() => undefined} onCreate={() => undefined} />,
    );
    expect(vibeModalHtml).toContain('data-testid="project-orchestrator-auto"');
    expect(vibeModalHtml).toContain('data-orchestrator-locked="true"');
    expect(vibeModalHtml).toContain(AUTOMATIC_ORCHESTRATOR_LABEL);
    expect(vibeModalHtml).not.toContain('data-testid="project-orchestrator-select"');

    const proModalHtml = renderToStaticMarkup(
      <NewProjectModal open={true} mode="pro" onClose={() => undefined} onCreate={() => undefined} />,
    );
    expect(proModalHtml).toContain('data-testid="project-orchestrator-select"');

    // 2. OrchestratorPage
    const onSendPrompt = vi.fn().mockResolvedValue({ accepted: true });
    render(
      <OrchestratorPage
        state={{ status: "idle", model: "auto" }}
        entries={[]}
        onSendPrompt={onSendPrompt}
        experienceMode="vibe"
        viewportWidthPx={1280}
      />,
    );
    expect(screen.getByTestId("orch-automatic-badge").textContent).toContain(`Orchestrator: ${AUTOMATIC_ORCHESTRATOR_LABEL}`);
    expect(screen.queryByRole("button", { name: /Auto-Delegate/i })).toBeNull();
    fireEvent.change(screen.getByLabelText("Prompt"), { target: { value: "Ship release" } });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    expect(onSendPrompt).toHaveBeenCalledTimes(1);
    expect(onSendPrompt).toHaveBeenCalledWith({
      text: "Ship release",
      clarify: false,
      delegate: { mode: "smart", streams: "auto" },
      onRequestId: expect.any(Function),
      onRecorded: expect.any(Function),
    });

    // 3. LiveChatComposerPanel
    const defaultChatHtml = renderToStaticMarkup(
      <LiveChatComposerPanel threadId="t-auto" experienceMode="new" />,
    );
    expect(defaultChatHtml).toContain('data-testid="lc-orchestrator-auto"');
    expect(defaultChatHtml).toContain(`Orchestrator: ${AUTOMATIC_ORCHESTRATOR_LABEL}`);
    expect(defaultChatHtml).not.toContain('data-testid="lc-model-picker"');

    const creativeChatHtml = renderToStaticMarkup(
      <LiveChatComposerPanel threadId="t-creative" experienceMode="vibe" />,
    );
    expect(creativeChatHtml).toContain('data-testid="lc-orchestrator-auto"');
    expect(creativeChatHtml).toContain('data-testid="lc-model-picker"');

    const proChatHtml = renderToStaticMarkup(
      <LiveChatComposerPanel threadId="t-pro" experienceMode="pro" />,
    );
    expect(proChatHtml).toContain('data-testid="lc-model-picker"');
  });
});
