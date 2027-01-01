// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
const { readFileSync } = await vi.importActual<{ readFileSync(path: string, encoding: string): string }>("node:fs");
import { DESTINATIONS, LEGACY_VIEWS, ProjectScope, ScopedProject, projectDetails, destinationOf, rememberRoute, resolveRoute, restoreRoute, sectionOf } from "./routeRegistry";
import { App } from "./App";

vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => false, invoke: vi.fn() }));
afterEach(() => { cleanup(); localStorage.clear(); });

describe("destination compatibility", () => {
  it("matches the native allowlist and keeps all eight legacy views reachable", () => {
    const native = readFileSync("src-tauri/src/deep_link.rs", "utf8").split("pub const VIEWS:")[1].split("];")[0];
    const accepted = [...native.matchAll(/"([a-z]+)"/g)].map(m => m[1]);
    expect(accepted).toEqual(["home", "chats", "work", "fleet", "usage", "settings", ...LEGACY_VIEWS.map(view => view.id), "system"]);
    expect(LEGACY_VIEWS).toHaveLength(8);
    for (const name of accepted) expect(resolveRoute(name)).toBe(name);
    expect(destinationOf(sectionOf("overview"))).toBe("home");
    expect(sectionOf("settings")).toBe("panels");
    expect(sectionOf("panels")).toBe("panels");
    expect(resolveRoute("work/extra")).toBeUndefined();
  });
  it("restores only a known destination and defaults to Home", () => {
    expect(restoreRoute()).toBe("home");
    for (const { id } of DESTINATIONS) {
      rememberRoute(id);
      expect(restoreRoute()).toBe(id);
    }
    localStorage.setItem("orbis.desktop.destination", "constructor");
    expect(restoreRoute()).toBe("home");
  });
  it("selects the real project by id and returns to all projects", () => {
    const onChange = vi.fn();
    render(<ProjectScope projects={["a", "b"].map(id => ({
      id, name: "Same", priority: "p1", goal: "Review", orchestrator: "auto",
    }))} value="a" onChange={onChange} />);
    const scope = screen.getByRole("combobox", { name: "Project" });
    expect(screen.getByRole("option", { name: "All projects" })).toBeTruthy();
    fireEvent.change(scope, { target: { value: "b" } });
    fireEvent.change(scope, { target: { value: "" } });
    expect(onChange.mock.calls).toEqual([["b"], [""]]);
  });
  it("keeps milestones, doc references, disabled rules and lanes in the selected project", () => {
    expect(projectDetails({ timeline: [{ title: "Launch", status: "planned" }], docs: [{ title: "Map", ref: "map.md" }],
      rules: [{ text: "Hold", enabled: false }] })).toEqual({
      Milestones: ["Launch · planned"], Docs: ["Map · map.md"], Rules: ["Hold · Disabled"],
    });
    const onOpen = vi.fn();
    render(<ScopedProject id="a" live={false} onOpen={onOpen} threads={[
      { id: "one", project_id: "a", title: "First" }, { id: "two", project_id: "b", title: "Second" },
      { id: "gone", project_id: "a", title: "Archived", archived: true },
    ]} />);
    expect(screen.getAllByRole("button")).toHaveLength(1);
    fireEvent.click(screen.getByRole("button", { name: "First" }));
    expect(onOpen).toHaveBeenCalledWith("one");
  });
  it("navigates from Home to Work and restores Work after remount", () => {
    const first = render(<App />);
    expect(screen.getByRole("tab", { name: "Now", hidden: true }).getAttribute("aria-selected")).toBe("true");
    fireEvent.click(screen.getByRole("tab", { name: "Work", hidden: true }));
    expect(screen.getByRole("combobox", { name: "Project", hidden: true })).toBeTruthy();
    first.unmount();
    render(<App />);
    expect(screen.getByRole("tab", { name: "Work", hidden: true }).getAttribute("aria-selected")).toBe("true");
  });
});
