// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { Suspense, type ComponentProps, type JSX } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const tauriMocks = vi.hoisted(() => ({
  isTauri: vi.fn<() => boolean>(() => true),
  invoke: vi.fn<(cmd: string, args?: Record<string, unknown>) => Promise<unknown>>(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  Channel: class { onmessage: ((msg: unknown) => void) | null = null; },
  isTauri: tauriMocks.isTauri,
  invoke: tauriMocks.invoke,
}));

/// Stands in for a modal chunk that cannot load: it fails whether the modal is open or closed.
const broken = vi.hoisted(() => ({
  modals: false,
  loadProject: vi.fn(() => Promise.reject(new Error("project chunk missing"))),
  loadSettings: vi.fn<() => Promise<{ default: typeof import("./OnboardingModal").OnboardingModal }>>(),
}));

vi.mock("./lazyPanels", async (importOriginal) => {
  const real = await importOriginal<typeof import("./lazyPanels")>();
  const settings = real.lazyPanel(broken.loadSettings);
  const project = real.lazyPanel(broken.loadProject);
  return {
    ...real, OnboardingModal: settings.Panel, preloadOnboarding: settings.preload,
    NewProjectModal: project.Panel, preloadNewProject: project.preload,
  };
});

vi.mock("./components/add-provider/AddProviderModal", async (importOriginal) => {
  const real = await importOriginal<typeof import("./components/add-provider/AddProviderModal")>();
  return { ...real, AddProviderModal: (props: ComponentProps<typeof real.AddProviderModal>) => {
    if (broken.modals) throw new Error("chunk missing");
    return <real.AddProviderModal {...props} />;
  } };
});

import { App } from "./App";
import { PanelErrorBoundary } from "./components/PanelErrorBoundary";
import {
  applyThemeVarsToElement,
  BUILT_IN_THEMES,
  contrastRatio,
  createDefaultThemeStudioState,
  reduceThemeStudioState,
  WCAG_AA_MIN_CONTRAST,
} from "./components/theme-studio/themeStudioState";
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

function serveDaemon(overrides: Record<string, (args?: Record<string, unknown>) => Promise<unknown>> = {}) {
  tauriMocks.invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
    if (overrides[cmd]) return overrides[cmd](args);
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
      case "daemon_stream_events":
        return undefined;
      default:
        return null;
    }
  });
}

const unreachable = () => Promise.reject({ code: "unreachable", message: "down" });
/// A failed live view falls back to the snapshot command, so a down daemon has to fail both.
const DAEMON_DOWN = { get_daemon_live_view: unreachable, get_dashboard_snapshot: unreachable };

const THREAD = {
  id: "thr-1", title: "Reply thread", provider: "codex", model: "gpt-6.3-astra",
  created_at: "2026-12-07T18:00:00Z", updated_at: "2026-12-07T18:01:00Z", messages: [],
};
const ONE_THREAD = {
  daemon_list_thread_summaries: async () => {
    const { messages, ...row } = THREAD;
    return { schema_version: 1, has_more: false, next_cursor: null, threads: [{ ...row, message_count: messages.length }] };
  },
  daemon_get_thread_page: async () => ({ thread: THREAD, older_cursor: null, has_more: false }),
  daemon_get_toggles: async () => ({ toggles: {} }),
};

async function openThread() {
  fireEvent.click(screen.getByRole("tab", { name: "Chat" }));
  fireEvent.click(await screen.findByRole("button", { name: /Threads/i }));
  fireEvent.click(await screen.findByText(THREAD.title, { selector: ".threads-row-title" }));
  await screen.findByLabelText("Prompt");
}

const nextTask = () => act(() => new Promise<void>((resolve) => setTimeout(resolve, 20)));

const POLL_MS = 5;

beforeEach(() => {
  hidden = false;
  broken.modals = false;
  broken.loadProject.mockClear();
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
    expect(calls("daemon_stream_events")).toBe(0);

    setHidden(false);
    await settle();
    expect(calls("get_daemon_live_view")).toBeGreaterThan(initial);
    expect(calls("daemon_stream_events")).toBeGreaterThan(0);

    setHidden(true);
    await settle();
    const paused = tauriMocks.invoke.mock.calls.length;
    await advance(TEN_MINUTES_MS);
    expect(tauriMocks.invoke.mock.calls.length).toBe(paused);
  });

  it("keeps the stream open until a queued follow-up has been sent and answered", async () => {
    const replies: (() => void)[] = [];
    serveDaemon({
      ...ONE_THREAD,
      daemon_web_prompt: () => new Promise((resolve) => { replies.push(() => resolve({ ok: true })); }),
    });
    render(<App />);
    await openThread();
    const send = (text: string, button = "Send") => {
      fireEvent.change(screen.getByLabelText("Prompt"), { target: { value: text } });
      fireEvent.click(screen.getByRole("button", { name: button }));
    };
    send("First task");
    await waitFor(() => expect(replies).toHaveLength(1));
    send("Second task", "Queue");
    expect(screen.getByText(/1 queued locally/)).toBeTruthy();

    setHidden(true);
    await nextTask();
    expect(calls("daemon_close_events")).toBe(0);

    await act(async () => { replies[0](); });
    await waitFor(() => expect(replies).toHaveLength(2));
    expect(calls("daemon_close_events")).toBe(0);

    await act(async () => { replies[1](); });
    await waitFor(() => expect(calls("daemon_close_events")).toBe(1));
  });

  it("keeps the stream open while the selected thread is still streaming", async () => {
    let channel: { onmessage: ((msg: unknown) => void) | null } | null = null;
    const data = JSON.stringify({ type: "thread_message_delta", thread_id: THREAD.id, message_id: "m1", delta: "Partial reply" });
    serveDaemon({
      ...ONE_THREAD,
      daemon_stream_events: async (args) => {
        channel = args?.onEvent as { onmessage: ((msg: unknown) => void) | null };
        setTimeout(() => channel?.onmessage?.({
          type: "batch",
          frames: [{ event: "message", id: "1", data }],
          last_event_id: "1",
          eof: false,
        }), POLL_MS);
        return undefined;
      },
    });
    render(<App />);
    await openThread();
    expect(await screen.findByText("Partial reply")).toBeTruthy();

    setHidden(true);
    await nextTask();
    expect(calls("daemon_close_events")).toBe(0);
    expect(calls("daemon_stream_events")).toBe(1);
    await nextTask();
    expect(calls("daemon_close_events")).toBe(0);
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
    expect(screen.getByRole("tab", { name: "System" }).getAttribute("aria-selected")).toBe("true");
  });
});

describe("cold lazy load", () => {
  it.each([
    ["Add provider", "+ Add Provider", "providers"],
    ["New project", "+ New Project", "work"],
  ] as const)("dismisses the %s alert from %s in %s without reloading the failed chunk", async (name, opener, initialView) => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    broken.modals = true;
    serveDaemon();
    render(<App initialView={initialView} />);
    const trigger = await screen.findByRole("button", { name: opener });
    trigger.focus();
    if (name === "New project") expect(broken.loadProject).toHaveBeenCalledTimes(1);
    const close = () => screen.queryByRole("button", { name: `Close ${name}` });

    fireEvent.click(trigger);
    const dialog = await screen.findByRole("dialog", { name });
    expect(dialog.classList.contains("onboarding-backdrop")).toBe(true);
    expect(dialog.closest(".shell-main")).toBeNull();
    expect(dialog.getAttribute("aria-modal")).toBe("true");
    const retry = within(dialog).getByRole("button", { name: `Retry ${name}` });
    expect(document.activeElement).toBe(retry);
    fireEvent.keyDown(retry, { key: "Tab", shiftKey: true });
    expect(document.activeElement).toBe(close());
    fireEvent.keyDown(document.activeElement!, { key: "Escape" });
    expect(close()).toBeNull();
    expect(document.activeElement).toBe(trigger);
    if (name === "New project") expect(broken.loadProject).toHaveBeenCalledTimes(1);

    fireEvent.click(trigger);
    fireEvent.click(await screen.findByRole("button", { name: `Close ${name}` }));
    await nextTask();
    expect(close()).toBeNull();
    expect(document.activeElement).toBe(trigger);
    if (name === "New project") expect(broken.loadProject).toHaveBeenCalledTimes(2);
  });

  it("keeps the palette closed through a pending Settings import and only retries on demand", async () => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    let rejectLoad!: (error: Error) => void;
    broken.loadSettings.mockImplementationOnce(() => new Promise((_, reject) => { rejectLoad = reject; }))
      .mockRejectedValueOnce(new Error("still missing"))
      .mockImplementationOnce(async () => ({ default: (await import("./OnboardingModal")).OnboardingModal }));
    serveDaemon();
    render(<App initialView="diagnostics" />);
    const trigger = await screen.findByRole("button", { name: "Edit Safety Profile" });
    const shell = trigger.closest<HTMLElement>(".shell-main")!;
    trigger.focus();
    fireEvent.click(trigger);
    expect(broken.loadSettings).toHaveBeenCalledTimes(1);
    for (const modifier of ["ctrlKey", "metaKey"]) {
      fireEvent.keyDown(window, { key: "k", [modifier]: true });
      expect(screen.queryByRole("dialog", { name: "Command palette" })).toBeNull();
    }
    await act(async () => { rejectLoad(new Error("chunk missing")); });
    const retry = await screen.findByRole("button", { name: "Retry Settings" });
    expect(shell.inert).toBe(true);
    expect(document.activeElement).toBe(retry);
    fireEvent.keyDown(retry, { key: "k", ctrlKey: true });
    expect(screen.queryByRole("dialog", { name: "Command palette" })).toBeNull();
    fireEvent.click(retry);
    const close = await screen.findByRole("button", { name: "Close Settings" });
    expect(broken.loadSettings).toHaveBeenCalledTimes(2);
    fireEvent.click(close);
    await nextTask();
    expect(broken.loadSettings).toHaveBeenCalledTimes(2);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(shell.inert).toBe(false);
    expect(shell.hasAttribute("aria-hidden")).toBe(false);
    expect(document.activeElement).toBe(trigger);

    fireEvent.click(trigger);
    await act(async () => { await vi.dynamicImportSettled(); });
    const dialog = screen.getByRole("dialog");
    expect(broken.loadSettings).toHaveBeenCalledTimes(3);
    expect(within(dialog).queryByRole("button", { name: "Retry Settings" })).toBeNull();
    fireEvent.keyDown(window, { key: "k", metaKey: true });
    expect(screen.queryByRole("dialog", { name: "Command palette" })).toBeNull();
    fireEvent.keyDown(document.activeElement!, { key: "Escape" });
    expect(document.activeElement).toBe(trigger);
  });

  it("keeps the panel error readable on each theme's raised surface", async ({ onTestFinished }) => {
    vi.spyOn(console, "error").mockImplementation(() => {});
    const frame = document.body.appendChild(document.createElement("iframe"));
    onTestFinished(() => frame.remove());
    const doc = frame.contentDocument!;
    const fsModule = "node:fs";
    const fs = await import(/* @vite-ignore */ fsModule);
    doc.head.appendChild(doc.createElement("style")).textContent = fs.readFileSync("src/styles.css", "utf8");
    const Crash = (): never => { throw new Error("chunk missing"); };
    const view = render(<PanelErrorBoundary name="Demo"><Crash /></PanelErrorBoundary>, {
      container: doc.body.appendChild(doc.createElement("div")),
    });
    const alert = view.getByRole("alert");
    const base = createDefaultThemeStudioState();
    for (const { id } of BUILT_IN_THEMES) {
      const theme = reduceThemeStudioState(base, { type: "select_preset", presetId: id });
      applyThemeVarsToElement(theme, doc.documentElement);
      const palette = frame.contentWindow!.getComputedStyle(doc.documentElement);
      const style = frame.contentWindow!.getComputedStyle(alert);
      // jsdom preserves var() references instead of resolving them.
      const resolve = (value: string) => value.replace(/var\((--[\w-]+)\)/g, (_, key) => palette.getPropertyValue(key));
      expect(contrastRatio(resolve(style.color), resolve(style.background)), id).toBeGreaterThanOrEqual(WCAG_AA_MIN_CONTRAST);
    }
  });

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
