// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { Suspense, type JSX } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const tauriMocks = vi.hoisted(() => ({
  isTauri: vi.fn<() => boolean>(() => true),
  invoke: vi.fn<(cmd: string) => Promise<unknown>>(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: tauriMocks.isTauri,
  invoke: tauriMocks.invoke,
}));

import { App } from "./App";
import { PanelErrorBoundary } from "./components/PanelErrorBoundary";
import { DEMO_PROVIDERS_PACING } from "./demo";
import { lazyPanel } from "./lazyPanels";
import { ONBOARDING_STORAGE_KEY } from "./shellState";
import { startVisibleInterval } from "./useIdlePreload";

const TEN_MINUTES_MS = 10 * 60_000;
/// Long enough for mount-time promises and short debounces, far shorter than any poll interval.
const SETTLE_MS = 5_000;

let hidden = false;

function setHidden(next: boolean) {
  hidden = next;
  act(() => { fireEvent(document, new Event("visibilitychange")); });
}

async function advance(ms: number) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms); });
}

async function settle() {
  await advance(0);
  await act(async () => { await vi.dynamicImportSettled(); });
  await advance(SETTLE_MS);
}

const calls = (cmd: string) => tauriMocks.invoke.mock.calls.filter(([name]) => name === cmd).length;

function serveDaemon(overrides: Record<string, () => Promise<unknown>> = {}) {
  tauriMocks.invoke.mockImplementation(async (cmd: string) => {
    if (overrides[cmd]) return overrides[cmd]();
    switch (cmd) {
      case "get_daemon_live_view":
        return {
          source: "live",
          fallback_reason: null,
          status: {
            pid: 4242, interval_s: 60, updated_at: new Date().toISOString(), snapshot_at: new Date().toISOString(),
            level: "OK", weekly_pct: 25, weekly_elapsed_pct: 30, session_pct: 15, meters: {},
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
      case "daemon_poll_events":
        return new Promise(() => {});
      default:
        return null;
    }
  });
}

const unreachable = () => Promise.reject({ code: "unreachable", message: "down" });
/// A failed live view falls back to the snapshot command, so a down daemon has to fail both.
const DAEMON_DOWN = { get_daemon_live_view: unreachable, get_dashboard_snapshot: unreachable };

beforeEach(() => {
  hidden = false;
  localStorage.setItem(ONBOARDING_STORAGE_KEY, JSON.stringify({ completed: true }));
  tauriMocks.invoke.mockReset();
  vi.spyOn(document, "hidden", "get").mockImplementation(() => hidden);
  vi.spyOn(document, "visibilityState", "get").mockImplementation(() => (hidden ? "hidden" : "visible"));
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  localStorage.clear();
});

describe("hidden window", () => {
  it("runs no interval tick while hidden and ticks once on return", () => {
    vi.useFakeTimers();
    hidden = true;
    const tick = vi.fn();
    const stop = startVisibleInterval(tick, 1_000);
    vi.advanceTimersByTime(10_000);
    expect(tick).toHaveBeenCalledTimes(0);

    setHidden(false);
    expect(tick).toHaveBeenCalledTimes(1);
    vi.advanceTimersByTime(2_000);
    expect(tick).toHaveBeenCalledTimes(3);

    setHidden(true);
    vi.advanceTimersByTime(10_000);
    expect(tick).toHaveBeenCalledTimes(3);
    stop();
    setHidden(false);
    expect(tick).toHaveBeenCalledTimes(3);
  });

  it("makes no SSE or interval poll while hidden", async () => {
    vi.useFakeTimers();
    hidden = true;
    serveDaemon();
    render(<App />);
    await settle();
    const initial = calls("get_daemon_live_view");
    expect(initial).toBeGreaterThan(0);

    const idle = tauriMocks.invoke.mock.calls.length;
    await advance(TEN_MINUTES_MS);
    expect(tauriMocks.invoke.mock.calls.length).toBe(idle);
    expect(calls("daemon_poll_events")).toBe(0);

    setHidden(false);
    await settle();
    expect(calls("get_daemon_live_view")).toBeGreaterThan(initial);
    expect(calls("daemon_poll_events")).toBeGreaterThan(0);

    setHidden(true);
    await settle();
    const paused = tauriMocks.invoke.mock.calls.length;
    await advance(TEN_MINUTES_MS);
    expect(tauriMocks.invoke.mock.calls.length).toBe(paused);
  });

  it("arms no reconnect retry while hidden", async () => {
    vi.useFakeTimers();
    hidden = true;
    serveDaemon(DAEMON_DOWN);
    render(<App />);
    await settle();
    const attempts = calls("get_daemon_live_view");
    expect(attempts).toBeGreaterThan(0);
    await advance(TEN_MINUTES_MS);
    expect(calls("get_daemon_live_view")).toBe(attempts);
  });
});

describe("desktop shell wiring", () => {
  it("offers to start the daemon while disconnected and sends one start per click burst", async () => {
    vi.useFakeTimers();
    serveDaemon({ ...DAEMON_DOWN, start_local_daemon: () => new Promise(() => {}) });
    render(<App />);
    await settle();

    const start = screen.getByRole("button", { name: "Start local daemon" });
    fireEvent.click(start);
    fireEvent.click(start);
    await advance(0);
    expect(calls("start_local_daemon")).toBe(1);
  });

  it("opens the view named by an allowlisted deep link", async () => {
    vi.useFakeTimers();
    serveDaemon({ take_deep_link: async () => "diagnostics" });
    render(<App />);
    await settle();
    expect(screen.getByRole("tab", { name: "Safety" }).getAttribute("aria-selected")).toBe("true");
  });
});

describe("cold lazy load", () => {
  it("shows the fallback, survives a failed chunk and loads on retry", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    const load = vi.fn<() => Promise<{ default: () => JSX.Element }>>()
      .mockRejectedValueOnce(new Error("chunk missing"))
      .mockResolvedValue({ default: () => <p>panel body</p> });
    const { Panel } = lazyPanel(load);
    render(
      <PanelErrorBoundary name="Demo">
        <Suspense fallback={<p>loading</p>}><Panel /></Suspense>
      </PanelErrorBoundary>,
    );
    expect(screen.getByText("loading")).toBeTruthy();
    expect(await screen.findByRole("alert")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Retry Demo" }));
    expect(await screen.findByText("panel body")).toBeTruthy();
    expect(load).toHaveBeenCalledTimes(2);
  });
});
