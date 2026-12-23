import { isValidElement, type ReactElement, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import {
  MAX_USAGE_STORAGE_KEY,
  MaximizeUsageControl,
  MaximizeUsageControlView,
  computeMaximizeUsageProjection,
  createDefaultMaximizeUsageState,
  hasOnlyUnmeteredProviders,
  loadMaximizeUsageState,
  saveMaximizeUsageState,
} from "../MaximizeUsageControl";
import type { ProviderQuotaPill, StorageLike } from "../types";

function createMemoryStorage(initial: Record<string, string> = {}): StorageLike & {
  dump: () => Record<string, string>;
} {
  const map = new Map<string, string>(Object.entries(initial));
  return {
    getItem: (k) => (map.has(k) ? map.get(k)! : null),
    setItem: (k, v) => {
      map.set(k, v);
    },
    dump: () => Object.fromEntries(map.entries()),
  };
}

function expand(node: ReactNode): ReactElement[] {
  if (Array.isArray(node)) return node.flatMap(expand);
  if (!isValidElement(node)) return [];
  const el = node as ReactElement<Record<string, unknown>>;
  if (typeof el.type === "function") {
    return expand((el.type as (props: unknown) => ReactNode)(el.props));
  }
  return [el, ...expand(el.props.children as ReactNode)];
}

const LIVE_PROVIDERS: ProviderQuotaPill[] = [
  { id: "claude", name: "Claude", windowLabel: "5h", usedPct: 62, metered: true, live: true },
  { id: "codex", name: "Codex", windowLabel: "7d", usedPct: 34, metered: true, live: true },
];

const UNMETERED_PROVIDERS: ProviderQuotaPill[] = [
  { id: "qwen", name: "Qwen", usedPct: null, metered: false, live: true },
  { id: "bonsai", name: "Bonsai", usedPct: 0, metered: false, live: true },
];

describe("MaximizeUsageControl projection & persistence", () => {
  it("persists and restores state via localStorage key fw_desktop_maximize_usage_v1 and handles corrupt JSON", () => {
    expect(MAX_USAGE_STORAGE_KEY).toBe("fw_desktop_maximize_usage_v1");

    const store = createMemoryStorage();
    const state = createDefaultMaximizeUsageState({
      enabled: false,
      modules: {
        kickoff: true,
        glidePath: false,
        endBurn: true,
        cacheBatch: true,
        spillover: false,
      },
    });
    saveMaximizeUsageState(state, MAX_USAGE_STORAGE_KEY, store);

    const restored = loadMaximizeUsageState(MAX_USAGE_STORAGE_KEY, store);
    expect(restored.enabled).toBe(false);
    expect(restored.modules.glidePath).toBe(false);
    expect(restored.modules.spillover).toBe(false);
    expect(restored.modules.cacheBatch).toBe(true);

    const corruptStore = createMemoryStorage({ [MAX_USAGE_STORAGE_KEY]: "{not-valid-json" });
    const fallback = loadMaximizeUsageState(MAX_USAGE_STORAGE_KEY, corruptStore);
    expect(fallback.enabled).toBe(true);
    expect(fallback.telemetryUnknown).toBe(false);
  });

  it("computes ON, OFF, and fail-closed HOLD projections cleanly", () => {
    const onState = createDefaultMaximizeUsageState();
    const onProj = computeMaximizeUsageProjection(onState, false);
    expect(onProj.mode).toBe("ON");
    expect(onProj.projected).toBe(96);
    expect(onProj.gain).toBe(56);

    const offProj = computeMaximizeUsageProjection({ ...onState, enabled: false }, false);
    expect(offProj.mode).toBe("OFF");
    expect(offProj.projected).toBe(40);
    expect(offProj.gain).toBe(0);

    const holdProj = computeMaximizeUsageProjection(onState, true);
    expect(holdProj.mode).toBe("HOLD");
    expect(holdProj.telemetryUnknown).toBe(true);
    expect(holdProj.projected).toBeNull();
    expect(holdProj.holdReason).toBe("telemetry_unknown");
    expect(onProj.holdReason).toBeNull();
  });

  it("holds without a burn projection when every provider is unmetered", () => {
    const state = createDefaultMaximizeUsageState();
    for (const enabled of [true, false]) {
      const proj = computeMaximizeUsageProjection({ ...state, enabled }, false, true);
      expect(proj).toMatchObject({
        mode: "HOLD", holdReason: "unmetered_only", telemetryUnknown: false, gain: 0, projected: null,
      });
    }
    // An unknown reading is the more urgent reason.
    expect(computeMaximizeUsageProjection(state, true, true).holdReason).toBe("telemetry_unknown");

    expect(hasOnlyUnmeteredProviders(UNMETERED_PROVIDERS)).toBe(true);
    expect(hasOnlyUnmeteredProviders([...UNMETERED_PROVIDERS, LIVE_PROVIDERS[0]])).toBe(false);
    // Unspecified metering is treated as metered; no providers at all is unknown, not unmetered.
    expect(hasOnlyUnmeteredProviders([{ id: "x", name: "X", usedPct: 5 }])).toBe(false);
    expect(hasOnlyUnmeteredProviders([])).toBe(false);
    expect(hasOnlyUnmeteredProviders(undefined)).toBe(false);
  });
});

describe("MaximizeUsageControl rendering and fail-closed unknown behavior", () => {
  it("labels the utilization projection as illustrative alongside live provider quotas", () => {
    const html = renderToStaticMarkup(
      <MaximizeUsageControl
        providers={LIVE_PROVIDERS}
        storage={createMemoryStorage()}
        spilloverRouteLabel="Claude → Codex / Local"
      />,
    );

    expect(html).toContain("<details");
    expect(html).toContain("<summary");
    expect(html).toContain("Quota &amp; Maximize Usage Details");
    expect(html).toContain("Maximize Usage: ON");
    expect(html).toContain("Illustrative preview: Warm-cache batching + spillover (Claude → Codex / Local)");
    expect(html).toContain("Claude 5h 62% · Codex 7d 34% · Preview ~96%");
    expect(html).toContain("Preview ~40% → ~96%");
  });

  it("renders Maximize Usage: OFF when disabled", () => {
    const store = createMemoryStorage({
      [MAX_USAGE_STORAGE_KEY]: JSON.stringify({ enabled: false, telemetryUnknown: false }),
    });
    const html = renderToStaticMarkup(
      <MaximizeUsageControl providers={LIVE_PROVIDERS} storage={store} />,
    );
    expect(html).toContain("Maximize Usage: OFF");
    expect(html).toContain("Illustrative baseline (~40%)");
    expect(html).toContain("Baseline · Unoptimized");
  });

  it.each([null, 62])("shows HOLD for non-live provider quota with reading %s", (usedPct) => {
    const unknownProviders: ProviderQuotaPill[] = [
      { ...LIVE_PROVIDERS[0], usedPct, live: false },
      { id: "codex", name: "Codex", windowLabel: "7d", usedPct: 34, metered: true, live: true },
    ];
    const html = renderToStaticMarkup(
      <MaximizeUsageControl providers={unknownProviders} storage={createMemoryStorage()} />,
    );

    expect(html).toContain("Maximize Usage: HOLD");
    expect(html).toContain("UNKNOWN (≠ 0%)");
    expect(html).toContain("Claude Unknown · Codex 7d 34% · Unknown ≠ 0%");
    expect(html).toContain("HOLD · Quota Readings Unavailable");
    expect(html).not.toContain("Claude 0%");
    expect(html).not.toMatch(/>0%?</);
  });

  it("shows HOLD with an unmetered reason when only local providers are present", () => {
    const html = renderToStaticMarkup(
      <MaximizeUsageControl providers={UNMETERED_PROVIDERS} storage={createMemoryStorage()} />,
    );
    expect(html).toContain("Maximize Usage: HOLD · Only unmetered providers, no pacing window to fill");
    expect(html).toContain("HOLD · No Metered Provider");
    expect(html).toContain("Qwen Unmetered · Bonsai Unmetered · No pacing window");
    expect(html).not.toContain("Preview ~");
    expect(html).not.toContain("Maximize Usage: ON");
    expect(html).not.toContain("Bonsai 0%");
  });

  it("stays ON when a metered provider has a window alongside unmetered ones", () => {
    const html = renderToStaticMarkup(
      <MaximizeUsageControl
        providers={[LIVE_PROVIDERS[0], ...UNMETERED_PROVIDERS]}
        storage={createMemoryStorage()}
      />,
    );
    expect(html).toContain("Maximize Usage: ON");
    expect(html).toContain("Claude 5h 62% · Qwen Unmetered · Preview ~96%");
  });

  it("wires master toggle, lever toggles, and telemetry-unknown toggle handlers cleanly", () => {
    const state = createDefaultMaximizeUsageState();
    const projection = computeMaximizeUsageProjection(state, false);
    const onToggleEnabled = vi.fn();
    const onToggleLever = vi.fn();
    const onToggleTelemetryUnknown = vi.fn();

    const tree = expand(
      <MaximizeUsageControlView
        state={state}
        projection={projection}
        providers={LIVE_PROVIDERS}
        onToggleEnabled={onToggleEnabled}
        onToggleLever={onToggleLever}
        onToggleTelemetryUnknown={onToggleTelemetryUnknown}
      />,
    );

    const masterSwitch = tree.find(
      (el) => (el.props as Record<string, unknown>)["data-maxu-master"] === "true",
    );
    const cacheSwitch = tree.find(
      (el) => (el.props as Record<string, unknown>)["data-maxu-mod"] === "cacheBatch",
    );
    const telBtn = tree.find(
      (el) => (el.props as Record<string, unknown>)["data-maxu-telemetry-toggle"] === "true",
    );

    (masterSwitch!.props.onClick as () => void)();
    (cacheSwitch!.props.onClick as () => void)();
    (telBtn!.props.onClick as () => void)();

    expect(onToggleEnabled).toHaveBeenCalledTimes(1);
    expect(onToggleLever).toHaveBeenCalledWith("cacheBatch");
    expect(onToggleTelemetryUnknown).toHaveBeenCalledTimes(1);
  });
});
