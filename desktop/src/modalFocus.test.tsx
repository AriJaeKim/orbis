// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { App } from "./App";
import { ONBOARDING_STORAGE_KEY } from "./shellState";

const { project, settings } = vi.hoisted(() => ({
  project: vi.fn(() => { throw new Error("Project chunk unavailable"); }),
  settings: vi.fn(() => { throw new Error("Settings chunk unavailable"); }),
}));
vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => false, invoke: vi.fn() }));
vi.mock("./components/project-create/NewProjectModal", () => project());
vi.mock("./OnboardingModal", () => settings());

afterEach(() => {
  cleanup();
  localStorage.removeItem(ONBOARDING_STORAGE_KEY);
  vi.restoreAllMocks();
});

it.each([
  ["Timeline", "tab", "Create New Project", "New project", project],
  ["Timeline", "button", "Create New Project", "New project", project],
  ["Change Mode / Onboarding", "menuitem", "Open Settings & Onboarding", "Settings", settings],
] as const)("restores focus to the %s %s without reloading a failed palette command", async (label, role, command, name, load) => {
  vi.spyOn(console, "error").mockImplementation(() => {});
  localStorage.setItem(ONBOARDING_STORAGE_KEY, JSON.stringify({ completed: true }));
  render(<App />);
  if (role === "menuitem") fireEvent.click(screen.getByRole("button", { name: /^Mode:/ }));
  const opener = screen.getByRole(role, { name: label });
  load.mockClear();
  opener.focus();
  await act(async () => { await vi.dynamicImportSettled(); });
  expect(load).toHaveBeenCalledTimes(1);

  fireEvent.keyDown(opener, { key: "k", ctrlKey: true });
  const search = screen.getByRole("combobox", { name: "Command search" });
  fireEvent.change(search, { target: { value: command } });
  fireEvent.keyDown(search, { key: "Enter" });
  const close = await screen.findByRole("button", { name: `Close ${name}` });
  expect(load).toHaveBeenCalledTimes(2);

  if (role === "tab") fireEvent.keyDown(document.activeElement!, { key: "Escape" });
  else fireEvent.click(close);
  expect(document.activeElement).toBe(opener);
  await act(async () => { await vi.dynamicImportSettled(); });
  expect(load).toHaveBeenCalledTimes(2);
});
