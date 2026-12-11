import { isValidElement, type ReactElement, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import {
  PrioritizationMvpBoard,
  PrioritizationMvpBoardView,
  computePrioritizationPlan,
} from "../PrioritizationMvpBoard";
import type { PrioritizationItem } from "../types";

const SAMPLE_ITEMS: PrioritizationItem[] = [
  {
    id: "item-auth",
    title: "Auth & Secret Guard",
    category: "Auth/Safety",
    coreEssential: true,
    viabilityWeight: 25,
    effort: 20,
    impact: 92,
    cost: 6,
    summary: "Keychain encryption and token redaction.",
  },
  {
    id: "item-failover",
    title: "Zero-Crash Failover",
    category: "Reliability",
    coreEssential: true,
    viabilityWeight: 25,
    effort: 35,
    impact: 95,
    cost: 8,
    summary: "Quota-aware retries and Unknown != 0% telemetry guard.",
  },
  {
    id: "item-core-ux",
    title: "Core Console UX",
    category: "Core UX",
    coreEssential: true,
    viabilityWeight: 25,
    effort: 55,
    impact: 88,
    cost: 10,
    summary: "Live meters and timeline views.",
  },
  {
    id: "item-spillover",
    title: "Local Spillover",
    category: "Routing",
    coreEssential: false,
    viabilityWeight: 15,
    effort: 45,
    impact: 70,
    cost: 8,
    summary: "Automatic overflow to local GPU.",
  },
  {
    id: "item-themes",
    title: "Custom Themes",
    category: "Polish",
    coreEssential: false,
    viabilityWeight: 10,
    effort: 80,
    impact: 42,
    cost: 12,
    summary: "Extra color palettes.",
  },
];

const FIXED_NOW_MS = Date.UTC(2026, 11, 6, 12, 0, 0);

function expand(node: ReactNode): ReactElement[] {
  if (Array.isArray(node)) return node.flatMap(expand);
  if (!isValidElement(node)) return [];
  const el = node as ReactElement<Record<string, unknown>>;
  if (typeof el.type === "function") {
    return expand((el.type as (props: unknown) => ReactNode)(el.props));
  }
  return [el, ...expand(el.props.children as ReactNode)];
}

const byProp = (tree: ReactElement[], prop: string, value: string) =>
  tree.find((el) => (el.props as Record<string, unknown>)[prop] === value) as
    | ReactElement<Record<string, unknown>>
    | undefined;

describe("computePrioritizationPlan", () => {
  it("recomputes In MVP vs Deferred when days/agents capacity cut-line changes", () => {
    const tight = computePrioritizationPlan(SAMPLE_ITEMS, {
      targetDays: 3,
      parallelAgents: 2,
      pinnedIds: [],
      nowMs: FIXED_NOW_MS,
    });
    expect(tight.capacity).toBe(6);
    expect(tight.inMvp.map((i) => i.id)).toEqual(["item-auth"]);
    expect(tight.deferred.map((i) => i.id)).toEqual([
      "item-failover",
      "item-core-ux",
      "item-spillover",
      "item-themes",
    ]);
    expect(tight.viability).toBe(25);
    expect(tight.cutCoreItems.map((i) => i.id)).toEqual(["item-failover", "item-core-ux"]);

    const generous = computePrioritizationPlan(SAMPLE_ITEMS, {
      targetDays: 10,
      parallelAgents: 5,
      pinnedIds: [],
      nowMs: FIXED_NOW_MS,
    });
    expect(generous.capacity).toBe(50);
    expect(generous.inMvp).toHaveLength(5);
    expect(generous.deferred).toHaveLength(0);
    expect(generous.viability).toBe(100);
    expect(generous.cutCoreItems).toHaveLength(0);
  });

  it("forces a pinned item into In MVP even when outside capacity and flags overload", () => {
    const plan = computePrioritizationPlan(SAMPLE_ITEMS, {
      targetDays: 3,
      parallelAgents: 3,
      pinnedIds: ["item-themes"],
      nowMs: FIXED_NOW_MS,
    });
    expect(plan.capacity).toBe(9);
    expect(plan.inMvpIds["item-themes"]).toBe(true);
    expect(plan.inMvp[0].id).toBe("item-themes");
    expect(plan.used).toBe(12);
    expect(plan.quotaText).toContain("Overloaded (+3 agent-days pinned over budget)");
  });
});

describe("PrioritizationMvpBoard layout and bidirectional sync", () => {
  it("assigns unique slider IDs and matching labels across boards", () => {
    const html = renderToStaticMarkup(
      <>
        <PrioritizationMvpBoard items={SAMPLE_ITEMS} />
        <PrioritizationMvpBoard items={SAMPLE_ITEMS} />
      </>,
    );
    const sliderIds = [...html.matchAll(/<input[^>]+id="([^"]+)"[^>]+type="range"/g)].map(
      (match) => match[1],
    );
    expect(sliderIds).toHaveLength(4);
    expect(new Set(sliderIds).size).toBe(4);
    expect([...html.matchAll(/<label[^>]+for="([^"]+)"/g)].map((match) => match[1])).toEqual(
      sliderIds,
    );
  });

  it("places the selected item inspector inside the lower list column and NOT inside the chart box", () => {
    const plan = computePrioritizationPlan(SAMPLE_ITEMS, {
      targetDays: 8,
      parallelAgents: 4,
      pinnedIds: [],
      nowMs: FIXED_NOW_MS,
    });
    const tree = expand(
      <PrioritizationMvpBoardView
        items={SAMPLE_ITEMS}
        plan={plan}
        sliderIdPrefix="inspector"
        selectedId="item-core-ux"
        minimized={false}
        onChangeDays={vi.fn()}
        onChangeAgents={vi.fn()}
        onSelectItem={vi.fn()}
        onTogglePin={vi.fn()}
        onReset={vi.fn()}
        onToggleMinimize={vi.fn()}
      />,
    );

    const chartBox = byProp(tree, "data-testid", "prio-chart-box");
    const listsCol = byProp(tree, "data-testid", "prio-lists-col");
    expect(chartBox).toBeDefined();
    expect(listsCol).toBeDefined();

    const chartMarkup = renderToStaticMarkup(chartBox!);
    const listsMarkup = renderToStaticMarkup(listsCol!);

    expect(chartMarkup).not.toContain('data-testid="prio-inspector"');
    expect(listsMarkup).toContain('data-testid="prio-inspector"');
    expect(listsMarkup).toContain("Core Console UX");
    expect(listsMarkup).toContain("Live meters and timeline views.");
  });

  it("syncs selection bidirectionally when clicking a chart node or a list row, and toggles pin", () => {
    const plan = computePrioritizationPlan(SAMPLE_ITEMS, {
      targetDays: 8,
      parallelAgents: 4,
      pinnedIds: [],
      nowMs: FIXED_NOW_MS,
    });
    const onSelectItem = vi.fn();
    const onTogglePin = vi.fn();
    const onChangeDays = vi.fn();
    const onChangeAgents = vi.fn();
    const onReset = vi.fn();

    const tree = expand(
      <PrioritizationMvpBoardView
        items={SAMPLE_ITEMS}
        plan={plan}
        sliderIdPrefix="controls"
        selectedId="item-themes"
        minimized={false}
        onChangeDays={onChangeDays}
        onChangeAgents={onChangeAgents}
        onSelectItem={onSelectItem}
        onTogglePin={onTogglePin}
        onReset={onReset}
        onToggleMinimize={vi.fn()}
      />,
    );

    // Click chart node -> selects item-spillover
    const chartNode = byProp(tree, "data-prio-node", "item-spillover");
    expect(chartNode).toBeDefined();
    (chartNode!.props.onClick as () => void)();
    expect(onSelectItem).toHaveBeenCalledWith("item-spillover");

    // Keyboard Enter on chart node -> selects item-failover
    const failNode = byProp(tree, "data-prio-node", "item-failover");
    const preventDefault = vi.fn();
    (failNode!.props.onKeyDown as (e: { key: string; preventDefault: () => void }) => void)({
      key: "Enter",
      preventDefault,
    });
    expect(preventDefault).toHaveBeenCalled();
    expect(onSelectItem).toHaveBeenCalledWith("item-failover");

    // Click list row -> selects item-auth
    const listRow = byProp(tree, "data-prio-list-item", "item-auth");
    expect(listRow).toBeDefined();
    (listRow!.props.onClick as () => void)();
    expect(onSelectItem).toHaveBeenCalledWith("item-auth");

    // Click Pin in MVP on currently selected deferred item (item-themes)
    const pinBtn = byProp(tree, "data-prio-pin", "item-themes");
    expect(pinBtn).toBeDefined();
    (pinBtn!.props.onClick as () => void)();
    expect(onTogglePin).toHaveBeenCalledWith("item-themes");

    // Adjust days and agents sliders
    const daysSlider = byProp(tree, "id", "controls-days");
    const agentsSlider = byProp(tree, "id", "controls-agents");
    (daysSlider!.props.onChange as (e: { target: { value: string } }) => void)({
      target: { value: "14" },
    });
    (agentsSlider!.props.onChange as (e: { target: { value: string } }) => void)({
      target: { value: "6" },
    });
    expect(onChangeDays).toHaveBeenCalledWith(14);
    expect(onChangeAgents).toHaveBeenCalledWith(6);

    // Reset button
    const resetBtn = byProp(tree, "data-prio-action", "reset");
    (resetBtn!.props.onClick as () => void)();
    expect(onReset).toHaveBeenCalledTimes(1);
  });

  it("renders critical alert when viability drops below 60% and supports minimized header toggle", () => {
    const lowHtml = renderToStaticMarkup(
      <PrioritizationMvpBoard
        items={SAMPLE_ITEMS}
        initialTargetDays={3}
        initialParallelAgents={2}
        nowMs={FIXED_NOW_MS}
      />,
    );
    expect(lowHtml).toContain("MVP AT RISK");
    expect(lowHtml).toContain("Critical Gap · 25%");
    expect(lowHtml).toContain("In MVP (1)");
    expect(lowHtml).toContain("Deferred to v1.1 (4)");

    const minHtml = renderToStaticMarkup(
      <PrioritizationMvpBoard items={SAMPLE_ITEMS} minimized={true} nowMs={FIXED_NOW_MS} />,
    );
    expect(minHtml).toContain('aria-expanded="false"');
    expect(minHtml).toContain("is-minimized");
    expect(minHtml).not.toContain('data-testid="prio-chart-box"');
  });
});
