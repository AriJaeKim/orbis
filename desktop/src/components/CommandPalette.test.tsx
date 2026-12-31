// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: () => false,
  invoke: vi.fn(),
}));

import { App } from "../App";
import { ONBOARDING_STORAGE_KEY } from "../shellState";
import { CommandPalette, fuzzyMatchScore, type CommandPaletteAction } from "./CommandPalette";

afterEach(() => {
  cleanup();
  localStorage.removeItem(ONBOARDING_STORAGE_KEY);
});

function buildActions(): { actions: CommandPaletteAction[]; spies: Record<string, ReturnType<typeof vi.fn>> } {
  const spies = {
    overview: vi.fn(),
    refresh: vi.fn(),
    mesh: vi.fn(),
    diagnostics: vi.fn(),
  };
  const actions: CommandPaletteAction[] = [
    {
      id: "view-overview",
      category: "View",
      label: "Switch to Overview",
      keywords: ["home", "dashboard"],
      shortcut: "1",
      onSelect: spies.overview,
    },
    {
      id: "action-refresh",
      category: "Action",
      label: "Refresh Status & Meters",
      keywords: ["sync", "reload"],
      shortcut: "R",
      onSelect: spies.refresh,
    },
    {
      id: "action-mesh",
      category: "Fleet",
      label: "Open Fleet Mesh Sharing",
      keywords: ["tailscale", "fms"],
      onSelect: spies.mesh,
    },
    {
      id: "action-diagnostics",
      category: "Safety",
      label: "Open Diagnostics",
      keywords: ["license", "audit"],
      onSelect: spies.diagnostics,
    },
  ];
  return { actions, spies };
}

describe("fuzzyMatchScore", () => {
  it("matches substrings and ordered subsequences deterministically", () => {
    expect(fuzzyMatchScore("ovw", "Switch to Overview")).not.toBeNull();
    expect(fuzzyMatchScore("xyz", "Switch to Overview")).toBeNull();
    expect(fuzzyMatchScore("Overview", "Switch to Overview")!).toBeGreaterThan(
      fuzzyMatchScore("ovw", "Switch to Overview")!,
    );
  });
});

describe("CommandPalette", () => {
  it.each(["ctrlKey", "metaKey"])("opens on %s+K after onboarding and closes on Esc", (modifier) => {
    localStorage.setItem(ONBOARDING_STORAGE_KEY, JSON.stringify({ completed: true }));
    render(<App />);
    expect(screen.queryByRole("dialog", { name: "Command palette" })).toBeNull();

    expect(fireEvent.keyDown(window, { key: "k" })).toBe(true);
    expect(fireEvent.keyDown(window, { key: "K", shiftKey: true })).toBe(true);
    expect(screen.queryByRole("dialog", { name: "Command palette" })).toBeNull();

    fireEvent.keyDown(window, { key: "k", [modifier]: true });
    expect(screen.getByRole("dialog", { name: "Command palette" })).toBeTruthy();

    const search = screen.getByRole("combobox", { name: "Command search" });
    expect(fireEvent.keyDown(search, { key: "1" })).toBe(true);
    expect(screen.getByRole("dialog", { name: "Command palette" })).toBeTruthy();
    fireEvent.keyDown(search, { key: "Escape" });
    expect(screen.queryByRole("dialog", { name: "Command palette" })).toBeNull();
  });

  it("filters actions fuzzily and renders shortcut hints in .fw-mono-meta", () => {
    const { actions } = buildActions();
    const onClose = vi.fn();
    const { container } = render(<CommandPalette open={true} onClose={onClose} actions={actions} />);

    const metaHints = container.querySelectorAll(".fw-mono-meta");
    expect(metaHints.length).toBeGreaterThanOrEqual(4);
    expect(Array.from(metaHints).some((el) => el.textContent?.includes("⌘K"))).toBe(true);

    const input = screen.getByRole("combobox", { name: "Command search" });
    fireEvent.change(input, { target: { value: "fmsh" } });

    const options = screen.getAllByRole("option");
    expect(options).toHaveLength(1);
    expect(options[0].textContent).toContain("Open Fleet Mesh Sharing");

    fireEvent.change(input, { target: { value: "zzzz-no-match" } });
    expect(screen.queryAllByRole("option")).toHaveLength(0);
    expect(screen.getByRole("status").textContent).toContain("No matching commands");
  });

  it("navigates with ArrowDown/ArrowUp, executes on Enter, and closes on Esc", () => {
    const { actions, spies } = buildActions();
    const onClose = vi.fn();
    render(<CommandPalette open={true} onClose={onClose} actions={actions} />);

    const input = screen.getByRole("combobox", { name: "Command search" });
    const options = screen.getAllByRole("option");
    expect(options[0].getAttribute("aria-selected")).toBe("true");

    fireEvent.keyDown(input, { key: "ArrowDown" });
    expect(options[1].getAttribute("aria-selected")).toBe("true");

    fireEvent.keyDown(input, { key: "ArrowDown" });
    expect(options[2].getAttribute("aria-selected")).toBe("true");

    fireEvent.keyDown(input, { key: "ArrowUp" });
    expect(options[1].getAttribute("aria-selected")).toBe("true");

    fireEvent.keyDown(input, { key: "Enter" });
    expect(spies.refresh).toHaveBeenCalledTimes(1);
    expect(spies.overview).not.toHaveBeenCalled();
    expect(onClose).toHaveBeenCalledTimes(1);

    onClose.mockClear();
    fireEvent.keyDown(input, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
  });
});
