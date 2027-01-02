// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const tauriMocks = vi.hoisted(() => ({
  isTauri: vi.fn<() => boolean>(() => true),
  invoke: vi.fn<(cmd: string, args?: Record<string, unknown>) => Promise<unknown>>(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  Channel: class {
    onmessage: ((msg: unknown) => void) | null = null;
  },
  isTauri: tauriMocks.isTauri,
  invoke: tauriMocks.invoke,
}));

import { App } from "./App";
import { api } from "./api";
import { resetBrowserDaemonProbeCache } from "./browserDaemonTransport";
import { refreshLocalEstop, useLocalEstop } from "./components/settings-shell/LocalEstop";
import { processSseBatch, startDaemonEventChannelStream } from "./daemonEventChannel";
import {
  isMonotonicSequencedCursor,
  parseDaemonSseFrame,
  type DaemonStreamMessage,
} from "./daemonEvents";
import { DEMO_PROVIDERS_PACING, demoSnapshot } from "./demo";
import { V1_ROUTES } from "./generated/v1-client";
import { browserPersistedModes } from "./pacingPersistence";
import { LiveFeed } from "./panelWorkbench/LiveFeed";
import { apiJson } from "./panelWorkbench/panelFeeds";
import {
  applyDaemonLiveEvent,
  INITIAL_DAEMON_WORKSPACE,
  prompterStateFromThread,
} from "./prompterShell";
import { ONBOARDING_STORAGE_KEY } from "./shellState";

let hidden = false;

function setHidden(next: boolean) {
  hidden = next;
  act(() => {
    fireEvent(document, new Event("visibilitychange"));
  });
}

async function advance(ms: number) {
  await act(async () => {
    await vi.advanceTimersByTimeAsync(ms);
  });
}

beforeEach(() => {
  hidden = false;
  tauriMocks.isTauri.mockReturnValue(true);
  tauriMocks.invoke.mockReset();
  resetBrowserDaemonProbeCache();
  localStorage.clear();
  localStorage.setItem(ONBOARDING_STORAGE_KEY, JSON.stringify({ completed: true }));
  vi.spyOn(document, "hidden", "get").mockImplementation(() => hidden);
  vi.spyOn(document, "visibilityState", "get").mockImplementation(() =>
    hidden ? "hidden" : "visible",
  );
  vi.spyOn(Math, "random").mockReturnValue(1);
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  localStorage.clear();
});

describe("D-03: SSE cursor advancement on unrecognized sequenced frames", () => {
  it("advances Last-Event-ID across unknown sequenced daemon events without firing onEvent", async () => {
    vi.useFakeTimers();
    const requested: Array<string | null | undefined> = [];
    const handlers: Array<(msg: DaemonStreamMessage) => void> = [];
    const subscribe = vi.fn(
      async (
        onMessage: (msg: DaemonStreamMessage) => void,
        opts?: { lastEventId?: string | null },
      ) => {
        requested.push(opts?.lastEventId);
        handlers.push(onMessage);
        return async () => {};
      },
    );
    const onEvent = vi.fn();
    const observedCursors: Array<string | null> = [];

    const handle = startDaemonEventChannelStream({
      lastEventId: "ep1-10",
      subscribe,
      onEvent,
      onCursor: (next) => observedCursors.push(next),
    });
    await Promise.resolve();
    expect(requested).toEqual(["ep1-10"]);

    const unknownFrames = [
      {
        id: "ep1-11",
        event: "blackboard_posted",
        data: JSON.stringify({ type: "blackboard_posted", topic: "ops", id: 1 }),
      },
      {
        id: "ep1-12",
        event: "ui_theme_changed",
        data: JSON.stringify({ type: "ui_theme_changed", revision: 2 }),
      },
      {
        id: "ep1-13",
        event: "model_catalog_drift",
        data: JSON.stringify({
          type: "model_catalog_drift",
          provider: "claude",
          model_id: "claude-4-6",
          kind: "new_model",
          detected_at: "2027-01-02T00:00:00Z",
        }),
      },
      {
        id: "ep1-14",
        event: "daemon_draining",
        data: JSON.stringify({ type: "daemon_draining", reason: "shutdown", peers: [] }),
      },
    ];

    for (const frame of unknownFrames) {
      expect(parseDaemonSseFrame(frame)).toBeNull();
    }

    handlers[0]({
      type: "batch",
      last_event_id: "ep1-14",
      eof: true,
      frames: unknownFrames,
    });

    expect(onEvent).not.toHaveBeenCalled();
    expect(handle.lastEventId()).toBe("ep1-14");
    expect(observedCursors).toEqual(["ep1-11", "ep1-12", "ep1-13", "ep1-14"]);

    await vi.advanceTimersByTimeAsync(2_000);
    expect(requested).toEqual(["ep1-10", "ep1-14"]);
    handle.stop();
  });

  it("rejects non-monotonic, unsequenced, or malformed IDs on unknown frames", () => {
    expect(isMonotonicSequencedCursor("ep1-5", "ep1-6")).toBe(true);
    expect(isMonotonicSequencedCursor("ep1-5", "ep1-5")).toBe(false);
    expect(isMonotonicSequencedCursor("ep1-5", "ep1-4")).toBe(false);
    expect(isMonotonicSequencedCursor("ep1-5", "6")).toBe(false);
    expect(isMonotonicSequencedCursor("ep1-5", null)).toBe(false);
    expect(isMonotonicSequencedCursor("ep1-5", "bad-id")).toBe(false);
    expect(isMonotonicSequencedCursor("5", "6")).toBe(true);
    expect(isMonotonicSequencedCursor("5", "5")).toBe(false);

    const outcome = processSseBatch(
      {
        last_event_id: "ep1-5",
        eof: false,
        frames: [
          { id: null, event: "open_requests", data: JSON.stringify({ type: "open_requests" }) },
          { id: "ep1-3", event: "blackboard_posted", data: JSON.stringify({ type: "blackboard_posted" }) },
          { id: "not-valid", event: "ui_theme_changed", data: JSON.stringify({ type: "ui_theme_changed" }) },
        ],
      },
      "ep1-5",
      "ep1-5",
      () => true,
      { onEvent: vi.fn() },
      true,
    );
    expect(outcome.cursor).toBe("ep1-5");
  });

  it("validates each frame when polling, even if the batch advertises a later or malformed last id", () => {
    const unknown = (id: string) => ({
      id, event: "blackboard_posted", data: JSON.stringify({ type: "blackboard_posted" }),
    });
    const poll = (ids: string[]) => {
      const observed: Array<string | null> = [];
      const onEvent = vi.fn();
      const outcome = processSseBatch(
        { last_event_id: ids[ids.length - 1], eof: false, frames: ids.map(unknown) },
        "ep1-5",
        "ep1-5",
        () => true,
        { onEvent, onCursor: (next) => observed.push(next) },
        false,
      );
      expect(onEvent).not.toHaveBeenCalled();
      return { cursor: outcome.cursor, delivered: outcome.delivered, observed };
    };

    expect(poll(["ep1-6", "ep1-7"])).toEqual({ cursor: "ep1-7", delivered: true, observed: ["ep1-6", "ep1-7"] });
    for (const rejected of ["ep1-3", "ep1-5", "6", "not-valid"]) {
      expect(poll([rejected])).toEqual({ cursor: "ep1-5", delivered: false, observed: [] });
    }
    expect(poll(["ep1-6", "not-valid"])).toEqual({ cursor: "ep1-6", delivered: true, observed: ["ep1-6"] });
  });
});

describe("D-03: local_reading_updated state and live shell refresh", () => {
  it("updates workspace localReading state and blocks prompter status on ESTOP markers", () => {
    const quotaReading = applyDaemonLiveEvent(
      INITIAL_DAEMON_WORKSPACE,
      {
        type: "local_reading_updated",
        snapshot: {
          weekly_pct: 42,
          weekly_elapsed_pct: 50,
          session_pct: 18,
          level: "OK",
          estop: { active: false },
          meters: {},
        },
        updated_at: "2027-01-02T01:00:00Z",
      },
      "ep1-20",
    );

    expect(quotaReading.lastEventId).toBe("ep1-20");
    expect(quotaReading.localReading).toMatchObject({
      seq: 1,
      updatedAt: "2027-01-02T01:00:00Z",
      estopActive: false,
    });
    expect(quotaReading.localReading?.snapshot?.weekly_pct).toBe(42);
    expect(
      prompterStateFromThread(null, true, null, false, quotaReading.localReading).status,
    ).toBe("running");

    const estopMarker = applyDaemonLiveEvent(
      quotaReading,
      {
        type: "local_reading_updated",
        snapshot: {
          truncated: true,
          reason: "estop_changed",
          estop: { active: true },
        },
      },
      "ep1-21",
    );

    expect(estopMarker.lastEventId).toBe("ep1-21");
    expect(estopMarker.localReading).toMatchObject({
      seq: 2,
      updatedAt: "2027-01-02T01:00:00Z",
      estopActive: true,
    });
    expect(estopMarker.localReading?.snapshot?.weekly_pct).toBe(42);
    expect(
      prompterStateFromThread(null, true, null, true, estopMarker.localReading).status,
    ).toBe("blocked");
  });

  it("drops streamed readings on replay loss and lets a newer poll replace an older one", () => {
    const streamed = applyDaemonLiveEvent(INITIAL_DAEMON_WORKSPACE, {
      type: "local_reading_updated",
      snapshot: { updated_at: "2027-01-02T01:00:00Z", level: "HOLD" },
    }, "ep1-30");
    const marked = applyDaemonLiveEvent(streamed, {
      type: "local_reading_updated",
      snapshot: { truncated: true, reason: "oversized" },
    }, "ep1-31");
    const polled = (now: string) => ({ ...demoSnapshot(), now, level: "OK" });
    const status = (now: string) =>
      prompterStateFromThread(polled(now), true, null, false, marked.localReading).status;

    expect(status("2027-01-02T00:59:00Z")).toBe("blocked");
    expect(status("2027-01-02T01:00:00Z")).toBe("running");
    expect(status("2027-01-02T01:01:00Z")).toBe("running");

    for (const type of ["stream_reset", "lagged"] as const) {
      const reset = applyDaemonLiveEvent(marked, { type, reason: "gap" }, "ep2-1");
      expect(reset.localReading).toBeUndefined();
    }
  });

  it("refreshes dashboard quota readings and ESTOP banner when local_reading_updated streams in", async () => {
    vi.useFakeTimers();
    let weeklyPct = 20;
    let estopActive = false;
    let channel: { onmessage: ((msg: DaemonStreamMessage) => void) | null } | null = null;

    tauriMocks.invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      switch (cmd) {
        case "get_daemon_live_view": {
          const nowIso = new Date().toISOString();
          return {
            source: "live",
            fallback_reason: null,
            status: {
              pid: 4242,
              interval_s: 60,
              updated_at: nowIso,
              snapshot_at: nowIso,
              level: "OK",
              weekly_pct: weeklyPct,
              weekly_elapsed_pct: 30,
              session_pct: 10,
              meters: {},
            },
            pacing: null,
            providers: null,
            snapshot: null,
          };
        }
        case "get_providers_pacing":
          return DEMO_PROVIDERS_PACING;
        case "daemon_list_thread_summaries":
          return { schema_version: 1, has_more: false, next_cursor: null, threads: [] };
        case "daemon_list_delegates":
          return [];
        case "daemon_stream_events":
          channel = args?.onEvent as { onmessage: ((msg: DaemonStreamMessage) => void) | null };
          return undefined;
        case "daemon_panel_request": {
          const req = args?.request as { route?: string } | undefined;
          if (req?.route === V1_ROUTES.getEstop) {
            return estopActive
              ? {
                  active: true,
                  reason: "quota guard",
                  activated_by: "operator",
                  activated_at: "2027-01-02T01:05:00Z",
                }
              : { active: false };
          }
          return {};
        }
        default:
          return null;
      }
    });

    render(<App />);
    await advance(50);

    const liveReadsBefore = tauriMocks.invoke.mock.calls.filter(
      ([cmd]) => cmd === "get_daemon_live_view",
    ).length;
    expect(liveReadsBefore).toBe(1);
    expect(screen.queryByTestId("local-estop-banner")).toBeNull();
    expect(channel).not.toBeNull();

    weeklyPct = 67;
    estopActive = true;
    await act(async () => {
      channel?.onmessage?.({
        type: "batch",
        last_event_id: "ep1-1",
        eof: false,
        frames: [
          {
            id: "ep1-1",
            event: "local_reading_updated",
            data: JSON.stringify({
              type: "local_reading_updated",
              snapshot: {
                truncated: true,
                reason: "estop_changed",
                estop: { active: true },
              },
            }),
          },
        ],
      });
    });
    await advance(50);

    const liveReadsAfter = tauriMocks.invoke.mock.calls.filter(
      ([cmd]) => cmd === "get_daemon_live_view",
    ).length;
    expect(liveReadsAfter).toBe(2);
    const banner = screen.getByTestId("local-estop-banner");
    expect(banner.textContent).toContain("Emergency stop active on this computer");
    expect(banner.textContent).toContain("quota guard");
  });
});

describe("D-03: background emergency-stop refresh", () => {
  const identity = { activated_at: "2027-01-02T01:05:00Z", activated_by: "operator" };

  function Controls({ visible = true }: { visible?: boolean }) {
    return useLocalEstop(true, visible);
  }

  async function backgroundRefresh() {
    await act(async () => refreshLocalEstop());
  }

  function daemon() {
    const state = { active: false, reads: 0, writes: [] as string[] };
    tauriMocks.invoke.mockImplementation(async (_cmd, args) => {
      const { method } = (args as { request: { method: string } }).request;
      if (method === "GET") state.reads += 1;
      else state.writes.push(method);
      return { active: state.active, ...identity };
    });
    return state;
  }

  it.each([
    { active: false, confirmLabel: "Confirm stop", method: "POST" },
    { active: true, confirmLabel: "Confirm resume", method: "DELETE" },
  ])("keeps the open $confirmLabel dialog while the reading refreshes", async ({ active, confirmLabel, method }) => {
    const state = daemon();
    state.active = active;
    render(<Controls />);
    await act(async () => {});
    fireEvent.click(screen.getByRole("button", { name: /new work on this computer/ }));

    await backgroundRefresh();
    expect(state.reads).toBe(2);
    expect(screen.queryByText(/Checking local daemon/)).toBeNull();

    await act(async () => {
      fireEvent.click(screen.getByText(confirmLabel));
    });
    expect(state.writes).toEqual([method]);
  });

  it("keeps the confirmation wording when the stop changes underneath it", async () => {
    const state = daemon();
    render(<Controls />);
    await act(async () => {});
    fireEvent.click(screen.getByText("Stop new work on this computer"));

    state.active = true;
    await backgroundRefresh();

    expect(screen.getByRole("status").textContent).toBe("New work stopped on this computer");
    expect(screen.getByText("Confirm stop")).toBeTruthy();
    expect(screen.queryByText("Confirm resume")).toBeNull();
  });

  it("does not poll while its view is not visible", async () => {
    const state = daemon();
    const view = render(<Controls />);
    await act(async () => {});
    view.rerender(<Controls visible={false} />);

    await backgroundRefresh();
    expect(state.reads).toBe(1);

    await act(async () => view.rerender(<Controls />));
    expect(state.reads).toBe(2);
  });
});

describe("D-05: hidden-document LiveFeed pauses polling and resumes on visibility change", () => {
  it("pauses active polling when document.hidden becomes true and refreshes on resume", async () => {
    vi.useFakeTimers();
    let seq = 0;
    const load = vi.fn(async () => `reading-${++seq}`);

    render(
      <LiveFeed
        source="Fleet graph"
        load={load}
        pollMs={1_000}
        render={(data) => <span data-testid="feed-val">{data ?? "none"}</span>}
      />,
    );

    await advance(0);
    expect(load).toHaveBeenCalledTimes(1);
    expect(screen.getByTestId("feed-val").textContent).toBe("reading-1");

    await advance(1_000);
    expect(load).toHaveBeenCalledTimes(2);
    expect(screen.getByTestId("feed-val").textContent).toBe("reading-2");

    setHidden(true);
    await advance(10_000);
    expect(load).toHaveBeenCalledTimes(2);

    setHidden(false);
    await advance(0);
    expect(load).toHaveBeenCalledTimes(3);
    expect(screen.getByTestId("feed-val").textContent).toBe("reading-3");

    await advance(1_000);
    expect(load).toHaveBeenCalledTimes(4);
    expect(screen.getByTestId("feed-val").textContent).toBe("reading-4");
  });

  it("defers background polling when mounted while hidden until visible", async () => {
    vi.useFakeTimers();
    hidden = true;
    const load = vi.fn(async () => "awake");

    render(
      <LiveFeed
        source="Glasses HUD"
        load={load}
        pollMs={2_000}
        render={(data) => <span data-testid="hud-val">{data ?? "sleeping"}</span>}
      />,
    );

    await advance(10_000);
    expect(load).not.toHaveBeenCalled();

    setHidden(false);
    await advance(0);
    expect(load).toHaveBeenCalledTimes(1);
    expect(screen.getByTestId("hud-val").textContent).toBe("awake");
  });
});

describe("D-06: cold-start status deduplication", () => {
  it("reuses get_daemon_live_view status on cold start instead of calling get_orbis_snapshot", async () => {
    vi.useFakeTimers();
    const nowIso = new Date().toISOString();
    tauriMocks.invoke.mockImplementation(async (cmd: string) => {
      switch (cmd) {
        case "get_daemon_live_view":
          return {
            source: "live",
            fallback_reason: null,
            status: {
              pid: 4242,
              generated_at: nowIso,
              interval_s: 60,
              updated_at: nowIso,
              snapshot_at: nowIso,
              level: "OK",
              open_prs: { ok: true, count: 3 },
              meters: {},
            },
            pacing: null,
            providers: null,
            snapshot: null,
          };
        case "get_providers_pacing":
          return DEMO_PROVIDERS_PACING;
        case "daemon_list_thread_summaries":
          return { schema_version: 1, has_more: false, next_cursor: null, threads: [] };
        case "daemon_list_delegates":
          return [];
        case "daemon_stream_events":
          return undefined;
        default:
          return null;
      }
    });

    render(<App />);
    await advance(100);

    const countCmd = (name: string) =>
      tauriMocks.invoke.mock.calls.filter(([cmd]) => cmd === name).length;
    expect(countCmd("get_daemon_live_view")).toBe(1);
    expect(countCmd("get_orbis_snapshot")).toBe(0);
    expect(countCmd("get_token_economics")).toBe(1);
    expect(countCmd("get_daemon_license_status")).toBe(1);
  });

  it("coalesces concurrent TypeScript status reads across api, panelFeeds, and pacingPersistence", async () => {
    tauriMocks.invoke.mockImplementation(
      () =>
        new Promise((resolve) => {
          setTimeout(() => resolve({ schema_version: 1, status: { generated_at: "now" } }), 10);
        }),
    );

    const [s1, s2] = await Promise.all([api.orbisSnapshot(), api.orbisSnapshot()]);
    expect(s1).toEqual(s2);
    expect(
      tauriMocks.invoke.mock.calls.filter(([cmd]) => cmd === "get_orbis_snapshot"),
    ).toHaveLength(1);

    const [p1, p2] = await Promise.all([
      apiJson("GET", V1_ROUTES.getStatus),
      apiJson("GET", V1_ROUTES.getStatus),
    ]);
    expect(p1).toEqual(p2);
    expect(
      tauriMocks.invoke.mock.calls.filter(([cmd]) => cmd === "daemon_panel_request"),
    ).toHaveLength(1);

    tauriMocks.isTauri.mockReturnValue(false);
    const fetchMock = vi.fn<typeof fetch>().mockImplementation(
      () =>
        new Promise((resolve) => {
          setTimeout(
            () =>
              resolve(
                new Response(
                  JSON.stringify({
                    schema_version: 1,
                    status: { provider_pacing_modes: { anthropic: "hold" } },
                  }),
                  { status: 200, headers: { "Content-Type": "application/json" } },
                ),
              ),
            10,
          );
        }),
    );
    vi.stubGlobal("fetch", fetchMock);

    const [m1, m2] = await Promise.all([browserPersistedModes(), browserPersistedModes()]);
    expect(m1).toEqual({ anthropic: "hold" });
    expect(m2).toEqual({ anthropic: "hold" });
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });
});
