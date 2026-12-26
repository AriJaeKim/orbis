// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { CommandPalette } from "./CommandPalette";

afterEach(cleanup);

function openPalette() {
  const onSelect = vi.fn();
  const onClose = vi.fn();
  const actions = ["First", "Second"].map(label => ({ id: label, label, onSelect }));
  render(<>
    <button>Dismiss warning</button>
    <CommandPalette open actions={actions} onClose={onClose} />
  </>);
  return { input: screen.getByRole("combobox"), onSelect, onClose };
}

it.each(["composing", "229", "handled"])("ignores %s events without moving, executing or closing", (mode) => {
  const { input, onSelect, onClose } = openPalette();
  const active = input.getAttribute("aria-activedescendant");
  for (const key of ["ArrowDown", "ArrowUp", "Enter", "Escape"]) {
    const event = new KeyboardEvent("keydown", {
      key, bubbles: true, cancelable: true, isComposing: mode === "composing", keyCode: mode === "229" ? 229 : 0,
    });
    if (mode === "handled") event.preventDefault();
    fireEvent(input, event);
    expect(input.getAttribute("aria-activedescendant")).toBe(active);
    expect(event.defaultPrevented).toBe(mode === "handled");
  }
  expect(onClose).not.toHaveBeenCalled();
  expect(onSelect).not.toHaveBeenCalled();
});

it("keeps Tab and Shift+Tab on the search field even with no matches", () => {
  const { input } = openPalette();
  for (const value of ["", "no matches"]) {
    fireEvent.change(input, { target: { value } });
    for (const shiftKey of [false, true]) {
      expect(fireEvent.keyDown(input, { key: "Tab", shiftKey })).toBe(false);
      expect(document.activeElement).toBe(input);
    }
  }
});

it("recovers Tab focus after blur and releases it when the palette closes", () => {
  const { input } = openPalette();
  input.blur();
  expect(fireEvent.keyDown(document.body, { key: "Tab" })).toBe(false);
  expect(document.activeElement).toBe(input);
  const outside = screen.getByRole("button", { name: "Dismiss warning" });
  outside.focus();
  expect(fireEvent.keyDown(outside, { key: "Tab", shiftKey: true })).toBe(false);
  expect(document.activeElement).toBe(input);
  cleanup();
  expect(fireEvent.keyDown(document.body, { key: "Tab" })).toBe(true);
});
