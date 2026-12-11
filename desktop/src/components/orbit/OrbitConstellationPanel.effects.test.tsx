import type { ReactElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { expect, it, vi } from "vitest";
import { OrbitConstellationPanel } from "./OrbitConstellationPanel";
import type { OrbitNode, OrbitSseEvent } from "./types";

type Cleanup = void | (() => void);
type Effect = () => Cleanup;
type StateSetter<T> = (update: T | ((previous: T) => T)) => void;

const hooks = vi.hoisted(() => ({
  state: [] as unknown[],
  effects: [] as { deps?: readonly unknown[]; cleanup?: Cleanup }[],
  afterCommit: [] as (() => void)[],
  stateIndex: 0,
  effectIndex: 0,
  dirty: false,
}));

// The desktop suite runs in Node. Render real markup, then flush the panel's
// effects and state updates to exercise behavior that a server snapshot skips.
vi.mock("react", async (importOriginal) => ({
  ...await importOriginal<typeof import("react")>(),
  useState<T>(initial?: T | (() => T)): [T, StateSetter<T>] {
    const slot = hooks.stateIndex++;
    if (!(slot in hooks.state)) {
      hooks.state[slot] = typeof initial === "function" ? (initial as () => T)() : initial;
    }
    const setState: StateSetter<T> = (update) => {
      const previous = hooks.state[slot] as T;
      const next = typeof update === "function" ? (update as (value: T) => T)(previous) : update;
      if (Object.is(previous, next)) return;
      hooks.state[slot] = next;
      hooks.dirty = true;
    };
    return [hooks.state[slot] as T, setState];
  },
  useEffect(effect: Effect, deps?: readonly unknown[]) {
    const slot = hooks.effectIndex++;
    const previous = hooks.effects[slot];
    if (deps && previous?.deps?.length === deps.length &&
      deps.every((dep, index) => Object.is(dep, previous.deps?.[index]))) return;
    hooks.afterCommit.push(() => {
      previous?.cleanup?.();
      hooks.effects[slot] = { deps, cleanup: effect() };
    });
  },
}));

function renderUntilSettled(panel: ReactElement): string {
  for (let render = 0; render < 10; render++) {
    hooks.stateIndex = 0;
    hooks.effectIndex = 0;
    hooks.dirty = false;
    const markup = renderToStaticMarkup(panel);
    for (const effect of hooks.afterCommit.splice(0)) effect();
    if (!hooks.dirty) return markup;
  }
  throw new Error("Orbit panel did not settle after flushing effects");
}

it("settles after mounting with no recentEvents prop", () => {
  expect(renderUntilSettled(<OrbitConstellationPanel />)).toContain("No fleet nodes available.");
});

it("merges refreshed history and subscribed events without duplicating or dropping live activity", () => {
  hooks.state.length = 0;
  hooks.effects.length = 0;
  const nodes: OrbitNode[] = [{ id: "hub", label: "Hub", role: "hub", status: "active" }];
  let listener: ((event: OrbitSseEvent) => void) | undefined;
  const subscribeEvents = (receive: (event: OrbitSseEvent) => void) => {
    listener = receive;
  };
  const initial: OrbitSseEvent = { id: "initial", type: "heartbeat", nodeId: "hub", summary: "Initial history" };
  const live: OrbitSseEvent = { id: "live", type: "heartbeat", nodeId: "hub", summary: "Delivered live" };
  const newer: OrbitSseEvent = { id: "new", type: "heartbeat", nodeId: "hub", summary: "Refreshed history" };
  const render = (history: OrbitSseEvent[]) => renderUntilSettled(
    <OrbitConstellationPanel
      nodes={nodes}
      initialSelectedNodeId="hub"
      recentEvents={history}
      subscribeEvents={subscribeEvents}
    />,
  );

  expect(render([initial])).toContain("Initial history");
  expect(listener).toBeDefined();
  listener?.(live);
  const refreshed = render([{ ...live }, newer]);
  expect(refreshed.match(/Delivered live/g)).toHaveLength(1);
  expect(refreshed).toContain("Refreshed history");
  expect(refreshed).not.toContain("Initial history");
  expect(render([newer])).toContain("Delivered live");
});

it("merges >20 live events with newer refreshed history by recency before capping and deduplicates ID-less events", () => {
  hooks.state.length = 0;
  hooks.effects.length = 0;
  const nodes: OrbitNode[] = [{ id: "hub", label: "Hub", role: "hub", status: "active" }];
  let listener: ((event: OrbitSseEvent) => void) | undefined;
  const subscribeEvents = (receive: (event: OrbitSseEvent) => void) => {
    listener = receive;
  };
  const render = (history: OrbitSseEvent[]) => renderUntilSettled(
    <OrbitConstellationPanel
      nodes={nodes}
      initialSelectedNodeId="hub"
      recentEvents={history}
      subscribeEvents={subscribeEvents}
    />,
  );

  render([]);
  expect(listener).toBeDefined();

  // Emit 22 live events (mix of ID-less and ID-ed) so the live buffer hits its 20-event cap.
  for (let i = 1; i <= 22; i++) {
    const sec = String(i).padStart(2, "0");
    const isIdLess = i % 2 === 0;
    listener?.({
      ...(isIdLess ? {} : { id: `live-${i}` }),
      type: "heartbeat",
      nodeId: "hub",
      summary: `Live event ${sec}`,
      timestamp: `2026-12-06T16:00:${sec}Z`,
    });
  }

  // Refresh history with:
  // - Two newer events (seconds 23 and 24) that must survive above the 20-item cap
  // - Fresh-object duplicates of ID-less live events (seconds 22 and 16) that must collapse cleanly
  // - One stale event (second 00) that must be evicted by recency
  const refreshedHistory: OrbitSseEvent[] = [
    {
      type: "heartbeat",
      nodeId: "hub",
      summary: "Refreshed newer 24",
      timestamp: "2026-12-06T16:00:24Z",
    },
    {
      id: "hist-23",
      type: "heartbeat",
      nodeId: "hub",
      summary: "Refreshed newer 23",
      timestamp: "2026-12-06T16:00:23Z",
    },
    {
      type: "heartbeat",
      nodeId: "hub",
      summary: "Live event 22",
      timestamp: "2026-12-06T16:00:22Z",
    },
    {
      type: "heartbeat",
      nodeId: "hub",
      summary: "Live event 16",
      timestamp: "2026-12-06T16:00:16Z",
    },
    {
      id: "hist-00",
      type: "heartbeat",
      nodeId: "hub",
      summary: "Stale history 00",
      timestamp: "2026-12-06T16:00:00Z",
    },
  ];

  const html = render(refreshedHistory);

  // Exactly 20 events rendered (2 newer refreshed + 18 newest live: 22..05).
  expect(html.match(/data-activity-event="heartbeat"/g)).toHaveLength(20);
  expect(html).toContain("Refreshed newer 24");
  expect(html).toContain("Refreshed newer 23");
  expect(html.indexOf("Refreshed newer 24")).toBeLessThan(html.indexOf("Refreshed newer 23"));
  expect(html.indexOf("Refreshed newer 23")).toBeLessThan(html.indexOf("Live event 22"));

  // ID-less fresh-object duplicates are collapsed to a single entry each.
  expect(html.match(/Live event 22/g)).toHaveLength(1);
  expect(html.match(/Live event 16/g)).toHaveLength(1);

  // Event 05 is the 20th newest item; older events (04, 03, 02, 01, 00) are capped out.
  expect(html).toContain("Live event 05");
  expect(html).not.toContain("Live event 04");
  expect(html).not.toContain("Live event 01");
  expect(html).not.toContain("Stale history 00");
});
