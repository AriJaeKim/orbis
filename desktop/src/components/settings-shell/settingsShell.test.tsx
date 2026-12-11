import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";

import { PendingChangesBar, WideSettingsShellView } from "./WideSettingsShell";
import {
  DEFAULT_VIEW,
  SAMPLE_MODES,
  SAMPLE_SETTINGS,
  SAMPLE_VALUES,
  THREE_COLUMN_MIN_WIDTH,
  TWO_COLUMN_MIN_WIDTH,
  columnCountForWidth,
  createInitialState,
  groupSettings,
  isDirty,
  maxColumnsFor,
  pendingChanges,
  pendingLabel,
  settingsShellReducer as reduce,
  visibleModes,
  type SettingsShellAction,
  type SettingsShellState,
} from "./settingsShellModel";

const fresh = () => createInitialState(SAMPLE_VALUES, SAMPLE_MODES);
const run = (s: SettingsShellState, ...a: SettingsShellAction[]) => a.reduce(reduce, s);
const html = (s: SettingsShellState) =>
  renderToStaticMarkup(<WideSettingsShellView state={s} dispatch={() => {}} modes={SAMPLE_MODES} settings={SAMPLE_SETTINGS} onApply={() => {}} />);

describe("defaults", () => {
  it("opens in Mode Comparison with every mode as a column", () => {
    const s = fresh();
    expect(DEFAULT_VIEW).toBe("comparison");
    expect(s.view).toBe("comparison");
    expect(visibleModes(s, SAMPLE_MODES).map((m) => m.id)).toEqual(["lite", "standard", "pro"]);
  });
  it("renders no redundant tier button row by default", () => {
    const out = html(fresh());
    expect(out).toContain("Mode Comparison");
    expect(out).not.toContain('class="ws-focus"');
    for (const m of SAMPLE_MODES) expect(out).not.toContain(`>${m.label}</button>`);
    expect((out.match(/<th scope="col"[^>]*>Pro<\/th>/g) ?? []).length).toBe(3);
  });
  it("focus view shows one mode and a mode select", () => {
    const s = run(fresh(), { type: "setView", view: "focus" }, { type: "setFocusMode", mode: "pro" });
    expect(visibleModes(s, SAMPLE_MODES).map((m) => m.id)).toEqual(["pro"]);
    const out = html(s);
    expect(out).toContain('class="ws-focus"');
    expect(out).not.toMatch(/<th scope="col"[^>]*>Lite<\/th>/);
  });
});

describe("wide grid", () => {
  it("groups settings in first-seen order", () => {
    expect(groupSettings(SAMPLE_SETTINGS).map((g) => g.group)).toEqual(["Alerts", "Data", "Panels"]);
  });
  it("clamps columns to 2-3 and never exceeds the group count cap", () => {
    expect(maxColumnsFor(1)).toBe(2);
    expect(maxColumnsFor(3)).toBe(3);
    expect(maxColumnsFor(9)).toBe(3);
  });
  it("steps 1 -> 2 -> 3 columns at the desktop breakpoints", () => {
    expect(columnCountForWidth(TWO_COLUMN_MIN_WIDTH - 1, 3)).toBe(1);
    expect(columnCountForWidth(TWO_COLUMN_MIN_WIDTH, 3)).toBe(2);
    expect(columnCountForWidth(THREE_COLUMN_MIN_WIDTH, 3)).toBe(3);
    expect(columnCountForWidth(THREE_COLUMN_MIN_WIDTH, 2)).toBe(2);
  });
  it("renders one card per group inside the grid", () => {
    const out = html(fresh());
    expect(out).toContain('class="ws-grid" data-max-columns="3"');
    expect((out.match(/class="ws-card"/g) ?? []).length).toBe(3);
  });
});

describe("pending changes bar", () => {
  it("is completely absent while clean", () => {
    const s = fresh();
    expect(isDirty(s)).toBe(false);
    expect(html(s)).not.toContain("ws-bar");
    expect(html(s)).not.toContain("Pending");
    expect(renderToStaticMarkup(<PendingChangesBar dirty={false} count={0} onApply={() => {}} onDiscard={() => {}} />)).toBe("");
    expect(PendingChangesBar({ dirty: false, count: 0, onApply: () => {}, onDiscard: () => {} })).toBeNull();
  });
  it("appears with count, Apply and Discard once dirty", () => {
    const s = run(fresh(), { type: "set", mode: "lite", setting: "notifications", value: true }, { type: "set", mode: "pro", setting: "refresh", value: "5 min" });
    expect(isDirty(s)).toBe(true);
    expect(pendingChanges(s)).toEqual([
      { mode: "lite", setting: "notifications", from: false, to: true },
      { mode: "pro", setting: "refresh", from: "1 min", to: "5 min" },
    ]);
    const out = html(s);
    expect(out).toContain("2 pending changes");
    expect(out).toContain(">Apply</button>");
    expect(out).toContain(">Discard</button>");
    expect(out).toContain("ws-cell ws-cell-changed");
  });
  it("hides again when an edit is reverted by hand", () => {
    const s = run(fresh(), { type: "set", mode: "lite", setting: "graph", value: true }, { type: "set", mode: "lite", setting: "graph", value: false });
    expect(isDirty(s)).toBe(false);
    expect(html(s)).not.toContain("ws-bar");
  });
  it("labels singular and plural", () => {
    expect(pendingLabel(1)).toBe("1 pending change");
    expect(pendingLabel(3)).toBe("3 pending changes");
  });
  it("wires Apply and Discard callbacks", () => {
    const onApply = vi.fn();
    const onDiscard = vi.fn();
    const el = PendingChangesBar({ dirty: true, count: 1, onApply, onDiscard })!;
    const buttons = (el.props.children as { props: { onClick?: () => void; children?: string } }[]).filter((c) => c && typeof c === "object" && "props" in c && c.props.onClick);
    buttons.find((b) => b.props.children === "Apply")!.props.onClick!();
    buttons.find((b) => b.props.children === "Discard")!.props.onClick!();
    expect(onApply).toHaveBeenCalledTimes(1);
    expect(onDiscard).toHaveBeenCalledTimes(1);
  });
});

describe("reducer", () => {
  it("apply commits the draft as the new baseline and clears dirty", () => {
    let s = run(fresh(), { type: "set", mode: "standard", setting: "threads", value: true });
    expect(isDirty(s)).toBe(true);
    s = run(s, { type: "apply" });
    expect(isDirty(s)).toBe(false);
    expect(s.baseline.standard.threads).toBe(true);
  });
  it("discard restores the baseline", () => {
    const s = run(fresh(), { type: "set", mode: "standard", setting: "threads", value: true }, { type: "discard" });
    expect(isDirty(s)).toBe(false);
    expect(s.draft.standard.threads).toBe(false);
  });
  it("never mutates the initial values", () => {
    const before = JSON.stringify(SAMPLE_VALUES);
    run(fresh(), { type: "set", mode: "lite", setting: "history", value: true }, { type: "apply" });
    expect(JSON.stringify(SAMPLE_VALUES)).toBe(before);
  });
  it("keeps the view when edits are made", () => {
    const s = run(fresh(), { type: "setView", view: "focus" }, { type: "set", mode: "lite", setting: "graph", value: true });
    expect(s.view).toBe("focus");
  });
});

describe("markup safety", () => {
  it("contains no raw HTML injection or external URLs", () => {
    const out = html(run(fresh(), { type: "set", mode: "lite", setting: "graph", value: true }));
    expect(out).not.toMatch(/https?:\/\//);
    expect(out).not.toContain("<script");
  });
});
