// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { App } from "./App";
import { ONBOARDING_STORAGE_KEY } from "./shellState";

const { graphLoaded, timelineLoaded } = vi.hoisted(() => ({
  graphLoaded: vi.fn(),
  timelineLoaded: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => false, invoke: vi.fn() }));
vi.mock("./FleetGraphPanel", async (importOriginal) => {
  graphLoaded();
  return importOriginal();
});
vi.mock("./components/timeline/TimelinePanel", async (importOriginal) => {
  timelineLoaded();
  return importOriginal();
});

beforeEach(() => {
  localStorage.setItem(ONBOARDING_STORAGE_KEY, JSON.stringify({ completed: true }));
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  localStorage.removeItem(ONBOARDING_STORAGE_KEY);
});

describe("lazy desktop panels", () => {
  it("preloads on mobile hover and desktop focus without selecting either tab", async () => {
    render(<App />);
    expect(graphLoaded).not.toHaveBeenCalled();
    expect(timelineLoaded).not.toHaveBeenCalled();

    const mobileNav = screen.getByRole("navigation", { name: "Mobile navigation" });
    fireEvent.mouseEnter(within(mobileNav).getByRole("button", { name: "Orbit" }));
    fireEvent.focus(screen.getByRole("tab", { name: "Timeline" }));

    await vi.waitFor(() => {
      expect(graphLoaded).toHaveBeenCalledTimes(1);
      expect(timelineLoaded).toHaveBeenCalledTimes(1);
    });
    expect(screen.getByRole("tabpanel").id).toBe("panel-overview");
  });

  it("restores focus to the mode trigger after closing the lazy onboarding modal", async () => {
    render(<App />);
    const trigger = screen.getByRole("button", { name: /^Mode:/ });
    trigger.focus();
    fireEvent.click(trigger);
    fireEvent.click(screen.getByRole("menuitem", { name: "Change Mode / Onboarding" }));

    const dialog = await screen.findByRole("dialog");
    await waitFor(() => expect(dialog.contains(document.activeElement)).toBe(true));
    fireEvent.keyDown(document.activeElement!, { key: "Escape" });

    expect(screen.queryByRole("dialog")).toBeNull();
    expect(document.activeElement).toBe(trigger);
  });
});

describe("Flowchart view", () => {
  it("renders read-only Snapshot unavailable with no feed, and the Overview is not shown", async () => {
    render(<App initialView="flowchart" />);
    expect(await screen.findByText("Snapshot unavailable", {}, { timeout: 3000 })).toBeTruthy();
    expect(screen.getByRole("tabpanel").id).toBe("panel-flowchart");
    expect(screen.queryByTestId("token-economics-card")).toBeNull();
    expect(screen.queryByText("Demo data")).toBeNull();
  });

  it("renders the graph when a snapshot is fed", async () => {
    vi.stubGlobal("ResizeObserver", class {
      observe() {}
      disconnect() {}
    });
    vi.stubGlobal("matchMedia", () => ({
      matches: false,
      addEventListener() {},
      removeEventListener() {},
    }));
    render(<App initialView="flowchart" releasePanels={{ orbisSnapshot: { generated_at: "2026-12-07T12:00:00Z" } }} />);
    expect(await screen.findByLabelText("Flowchart canvas", {}, { timeout: 3000 })).toBeTruthy();
    expect(screen.queryByText("Snapshot unavailable")).toBeNull();
  });
});
