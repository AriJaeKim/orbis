// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, renderHook, screen, within } from "@testing-library/react";
import { useState } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useCommandPaletteShortcut } from "../components/CommandPalette";
import { OrchestratorPage } from "../components/orchestrator-page/OrchestratorPage";
import type { ThreadChange } from "../daemonApi";
import { LONG_PRESS_MS, LONG_PRESS_MOVE_THRESHOLD_PX } from "../ThreadActionScope";
import { ThreadsWorkspaceDrawer } from "../ThreadsWorkspace";
import { fromDaemonThreads, type ThreadFilter } from "../threadsWorkspaceModel";

const older = {
  id: "older-thread", title: "Older", provider: "codex", model: "test",
  updated_at: "2026-12-01T00:00:00Z",
};
const newer = { ...older, id: "newer-thread", title: "Newer", updated_at: "2026-12-02T00:00:00Z" };

function pointer(target: Window | Element, name: string, x = 0, y = 0) {
  const event = new MouseEvent(name, { button: 0, clientX: x, clientY: y, bubbles: true });
  Object.defineProperties(event, {
    pointerId: { value: 1 }, pointerType: { value: "touch" }, isPrimary: { value: true },
  });
  fireEvent(target, event);
}

function setup(change = vi.fn()) {
  const select = vi.fn();
  function TestDrawer() {
    const [records, setRecords] = useState([newer, older]);
    const [filter, setFilter] = useState<ThreadFilter>("all");
    return <ThreadsWorkspaceDrawer
      threads={fromDaemonThreads(records)} selectedThreadId={null} nowEpochS={1_799_000_000}
      onSelectThread={select} onCreateThread={() => undefined} filter={filter} onFilterChange={setFilter}
      onChangeThread={async (id: string, action: ThreadChange) => {
        await change(id, action);
        setRecords((previous) => action.type === "delete"
          ? previous.filter((item) => item.id !== id)
          : previous.map((item) => item.id === id ? { ...item, ...action.patch } : item));
      }}
    />;
  }
  const view = render(<TestDrawer />);
  const row = (id = older.id) => view.container.querySelector<HTMLButtonElement>(`[data-thread-id="${id}"]`)!;
  return {
    change, select, row,
    order: () => Array.from(view.container.querySelectorAll<HTMLElement>("[data-thread-id]"), (el) => el.dataset.threadId),
    open: () => fireEvent.contextMenu(row(), { button: 2 }),
  };
}

function setupWithShortcuts(change = vi.fn()) {
  const back = vi.fn();
  const toggle = vi.fn();
  render(<OrchestratorPage state={{ status: "running", model: "auto" }} entries={[]} onBack={back} />);
  renderHook(() => useCommandPaletteShortcut(toggle));
  const { open, row } = setup(change);
  open();
  return { back, toggle, row, dialog: screen.getByRole("dialog", { name: "Thread actions" }) };
}

describe("thread context actions", () => {
  beforeEach(() => {
    // JSDOM omits the native dialog methods. Production uses the browser's top layer.
    vi.stubGlobal("TextEncoder", TextEncoder);
    Object.defineProperties(HTMLDialogElement.prototype, {
      showModal: { configurable: true, value(this: HTMLDialogElement) { this.open = true; } },
      close: { configurable: true, value(this: HTMLDialogElement) { this.open = false; } },
    });
  });

  afterEach(() => {
    cleanup();
    vi.useRealTimers();
    vi.unstubAllGlobals();
    Reflect.deleteProperty(HTMLDialogElement.prototype, "showModal");
    Reflect.deleteProperty(HTMLDialogElement.prototype, "close");
  });

  it("opens after the hold threshold and ignores the resulting row click", () => {
    vi.useFakeTimers();
    const { row, select } = setup();
    pointer(row(), "pointerdown");
    act(() => vi.advanceTimersByTime(LONG_PRESS_MS - 1));
    expect(screen.queryByRole("dialog")).toBeNull();
    act(() => vi.advanceTimersByTime(1));
    expect(screen.getByRole("dialog", { name: "Thread actions" })).toBeTruthy();
    pointer(window, "pointerup");
    fireEvent.click(row(), { detail: 1 });
    expect(select).not.toHaveBeenCalled();
  });

  it.each(["scroll", "pointermove", "pointerup", "pointercancel"])("cancels the hold on %s", (eventName) => {
    vi.useFakeTimers();
    const { row, select } = setup();
    pointer(row(), "pointerdown");
    if (eventName === "scroll") fireEvent.scroll(row().parentElement!);
    else pointer(window, eventName, LONG_PRESS_MOVE_THRESHOLD_PX + 1);
    act(() => vi.advanceTimersByTime(LONG_PRESS_MS));
    expect(screen.queryByRole("dialog")).toBeNull();
    fireEvent.click(row());
    expect(select).toHaveBeenCalledWith(older.id);
  });

  it("leaves Escape to native dialog cancellation and keeps global shortcuts out of Rename", () => {
    const { back, toggle, row, dialog } = setupWithShortcuts();
    const opener = row();
    fireEvent.click(within(dialog).getByText("Rename"));
    const input = within(dialog).getByLabelText("Thread title");
    fireEvent.keyDown(input, { key: "k", ctrlKey: true });
    fireEvent.keyDown(input, { key: "K", metaKey: true });
    expect.soft(toggle).not.toHaveBeenCalled();
    expect(fireEvent.keyDown(input, { key: "Escape" })).toBe(true);
    expect(back).not.toHaveBeenCalled();
    // JSDOM does not dispatch the native cancel event after an unprevented Escape.
    fireEvent(dialog, new Event("cancel", { cancelable: true }));
    expect(dialog.isConnected).toBe(false);
    expect(document.activeElement).toBe(opener);
    fireEvent.keyDown(opener, { key: "Escape" });
    fireEvent.keyDown(opener, { key: "k", ctrlKey: true });
    expect(back).toHaveBeenCalledOnce();
    expect(toggle).toHaveBeenCalledOnce();
  });

  it("ignores stale close events and releases app shortcuts before native close is delivered", () => {
    const { back, toggle, dialog } = setupWithShortcuts();
    const sheet = dialog as HTMLDialogElement;
    expect(sheet.open).toBe(true);
    fireEvent(sheet, new Event("close"));
    expect(sheet.isConnected).toBe(true);

    // The browser clears open before dispatching the queued close event.
    sheet.open = false;
    fireEvent.keyDown(document.body, { key: "Escape" });
    fireEvent.keyDown(document.body, { key: "k", ctrlKey: true });
    fireEvent.keyDown(document.body, { key: "K", metaKey: true });
    expect(back).toHaveBeenCalledOnce();
    expect(toggle).toHaveBeenCalledTimes(2);
    fireEvent(sheet, new Event("close"));
    expect(sheet.isConnected).toBe(false);
  });

  it("returns focus to Rename on cancel and keeps shortcuts inside the actions dialog", () => {
    const { back, toggle, dialog } = setupWithShortcuts();
    fireEvent.click(within(dialog).getByText("Rename"));
    fireEvent.click(within(dialog).getByText("Cancel"));
    const rename = within(dialog).getByText("Rename");
    expect(document.activeElement).toBe(rename);
    fireEvent.keyDown(rename, { key: "k", ctrlKey: true });
    expect(fireEvent.keyDown(rename, { key: "Escape" })).toBe(true);
    expect(toggle).not.toHaveBeenCalled();
    expect(back).not.toHaveBeenCalled();
  });

  it("guards body key events while the focused action is disabled and releases them after save", async () => {
    let finish!: () => void;
    const save = vi.fn(() => new Promise<void>(resolve => { finish = resolve; }));
    const { back, toggle, row, dialog } = setupWithShortcuts(save);
    const pin = within(dialog).getByRole("button", { name: "Pin" }) as HTMLButtonElement;
    pin.focus();
    fireEvent.click(pin);
    expect(pin.disabled).toBe(true);
    // JSDOM leaves focus on the disabled button. Dispatch at the browser's fallback target.
    expect(fireEvent.keyDown(document.body, { key: "Escape" })).toBe(true);
    fireEvent(dialog, new Event("cancel", { cancelable: true }));
    expect(dialog.isConnected).toBe(true);
    fireEvent.keyDown(document.body, { key: "k", ctrlKey: true });
    fireEvent.keyDown(document.body, { key: "K", metaKey: true });
    expect.soft(back).not.toHaveBeenCalled();
    expect(toggle).not.toHaveBeenCalled();
    await act(async () => { finish(); });
    expect(dialog.isConnected).toBe(false);
    expect(document.activeElement).toBe(row());
    fireEvent.keyDown(document.body, { key: "Escape" });
    fireEvent.keyDown(document.body, { key: "k", ctrlKey: true });
    expect(back).toHaveBeenCalledOnce();
    expect(toggle).toHaveBeenCalledOnce();
  });

  it("restores title focus and keeps the draft after a rejected Rename save", async () => {
    let refuse!: () => void;
    const save = vi.fn(() => new Promise<void>((_, reject) => {
      refuse = () => reject(new Error("Rename failed"));
    }));
    const { open } = setup(save);
    open();
    const dialog = screen.getByRole("dialog", { name: "Thread actions" });
    fireEvent.click(within(dialog).getByText("Rename"));
    const input = within(dialog).getByLabelText("Thread title") as HTMLInputElement;
    expect(document.activeElement).toBe(input);
    fireEvent.change(input, { target: { value: "Revised title" } });
    // JSDOM does not blur a disabled input, so model focus falling back to the body.
    input.blur();
    fireEvent.click(within(dialog).getByText("Save"));
    expect(input.disabled).toBe(true);
    expect(document.activeElement).toBe(document.body);
    await act(async () => { refuse(); });
    expect(within(dialog).getByRole("alert").textContent).toBe("Rename failed");
    expect(input.value).toBe("Revised title");
    expect(input.disabled).toBe(false);
    expect(document.activeElement).toBe(input);
  });

  it("opens immediately on desktop right-click and edits the title inline", async () => {
    const { open, change, row } = setup();
    open();
    fireEvent.click(within(screen.getByRole("dialog")).getByText("Rename"));
    fireEvent.change(screen.getByRole("textbox", { name: "Thread title" }), { target: { value: " New name " } });
    await act(async () => { fireEvent.click(screen.getByText("Save")); });
    expect(change).toHaveBeenCalledWith(older.id, { type: "update", patch: { title: "New name" } });
    expect(row().textContent).toContain("New name");
  });

  it("pins the older thread to the top and restores recency order after unpinning", async () => {
    const { open, change, order } = setup();
    expect(order()).toEqual([newer.id, older.id]);
    open();
    await act(async () => { fireEvent.click(screen.getByText("Pin")); });
    expect(change).toHaveBeenLastCalledWith(older.id, { type: "update", patch: { pinned: true } });
    expect(order()).toEqual([older.id, newer.id]);
    open();
    await act(async () => { fireEvent.click(screen.getByText("Unpin")); });
    expect(change).toHaveBeenLastCalledWith(older.id, { type: "update", patch: { pinned: false } });
    expect(order()).toEqual([newer.id, older.id]);
  });

  it("marks and clears a favorite", async () => {
    const { open, change, row } = setup();
    open();
    await act(async () => { fireEvent.click(screen.getByText("Star")); });
    expect(change).toHaveBeenLastCalledWith(older.id, { type: "update", patch: { starred: true } });
    expect(row().textContent).toContain("Starred");
    open();
    await act(async () => { fireEvent.click(screen.getByText("Unstar")); });
    expect(change).toHaveBeenLastCalledWith(older.id, { type: "update", patch: { starred: false } });
    expect(row().textContent).not.toContain("Starred");
  });

  it("moves a thread to Archived and unarchives it", async () => {
    const { open, change, order } = setup();
    open();
    await act(async () => { fireEvent.click(screen.getByText("Archive")); });
    expect(change).toHaveBeenLastCalledWith(older.id, { type: "update", patch: { archived: true } });
    expect(order()).toEqual([newer.id]);
    fireEvent.click(screen.getByText("Archived"));
    expect(order()).toEqual([older.id]);
    open();
    await act(async () => { fireEvent.click(screen.getByText("Unarchive")); });
    expect(change).toHaveBeenLastCalledWith(older.id, { type: "update", patch: { archived: false } });
    expect(order()).toEqual([]);
  });

  it("copies the exact thread ID and displays a toast", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
    try {
      const { open, change } = setup();
      open();
      await act(async () => { fireEvent.click(screen.getByText("Copy Thread ID")); });
      expect(writeText).toHaveBeenCalledWith(older.id);
      expect(screen.getByText("Thread ID copied")).toBeTruthy();
      expect(change).not.toHaveBeenCalled();
    } finally {
      Reflect.deleteProperty(navigator, "clipboard");
    }
  });

  it("requires explicit confirmation before permanent deletion", async () => {
    const { open, change, order } = setup();
    open();
    fireEvent.click(screen.getByText("Delete"));
    expect(change).not.toHaveBeenCalled();
    fireEvent.click(screen.getByText("Cancel"));
    expect(change).not.toHaveBeenCalled();
    fireEvent.click(screen.getByText("Delete"));
    await act(async () => { fireEvent.click(screen.getByText("Delete permanently")); });
    expect(change).toHaveBeenCalledExactlyOnceWith(older.id, { type: "delete" });
    expect(order()).toEqual([newer.id]);
  });
});
