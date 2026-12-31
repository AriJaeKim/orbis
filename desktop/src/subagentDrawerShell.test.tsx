// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

const tauriMocks = vi.hoisted(() => ({
  isTauri: vi.fn<() => boolean>(() => false),
  invoke: vi.fn<(cmd: string, args?: Record<string, unknown>) => Promise<unknown>>(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: tauriMocks.isTauri,
  invoke: tauriMocks.invoke,
}));

import { App } from "./App";
import type { DaemonDelegateRun, DaemonLiveView, DaemonThreadRecord } from "./daemonApi";
import { DEMO_PROVIDERS_PACING } from "./demo";
import { preloadPrompter, preloadSubagents } from "./lazyPanels";
import { ONBOARDING_STORAGE_KEY } from "./shellState";
import type { ProviderConfig } from "./types";

function makeLiveView(): DaemonLiveView {
  return {
    source: "live",
    fallback_reason: null,
    status: {
      pid: 4242,
      interval_s: 60,
      updated_at: new Date().toISOString(),
      snapshot_at: new Date().toISOString(),
      level: "OK",
      weekly_pct: 25,
      weekly_elapsed_pct: 30,
      session_pct: 15,
      meters: {},
    },
    pacing: null,
    providers: null,
    snapshot: null,
  };
}

function makeProviders(): ProviderConfig {
  return {
    config_found: true,
    meters: ["claude"],
    providers: [
      {
        id: "anthropic",
        name: "Anthropic",
        meter_source: "claude",
        metered: true,
        auth_mode: "subscription",
        key_env_names: [],
        burn_policy: "highest",
      },
    ],
  };
}

const SAMPLE_THREADS: DaemonThreadRecord[] = [
  {
    id: "thr-main-01",
    title: "Main Orchestrator",
    provider: "claude",
    model: "claude-opus-4-6",
    created_at: "2026-12-10T10:00:00Z",
    updated_at: "2026-12-10T10:05:00Z",
    messages: [
      { id: "m-1", role: "user", content: "Dispatch workers", created_at: "2026-12-10T10:00:00Z" },
    ],
  },
  {
    id: "thr-side-02",
    title: "Side Investigation Thread With Long Name",
    provider: "gemini",
    model: "gemini-4-neon",
    created_at: "2026-12-10T10:01:00Z",
    updated_at: "2026-12-10T10:06:00Z",
    messages: [],
  },
];

const SAMPLE_DELEGATES: DaemonDelegateRun[] = [
  {
    id: "del-a1b2c3d4",
    parent_thread_id: "thr-main-01",
    provider: "gemini",
    model: "gemini-4-neon",
    worktree: "C:/Users/example-user/worktrees/sub-1",
    state: "working",
    summary: "Implementing SideChatsStrip Bearer secret-token-999",
    updated_at: "2026-12-10T10:06:30Z",
  },
  {
    id: "del-invalid",
    parent_thread_id: "thr-main-01",
    title: "Invalid start",
    provider: "",
    model: "",
    state: "starting",
    started_at: "invalid",
    updated_at: "2026-12-10T10:06:30Z",
  },
  {
    id: "del-deadbeef",
    parent_thread_id: "thr-main-01",
    provider: "claude",
    model: "claude-sonnet-4-6",
    state: "completed",
    summary: "Verified vitest suite",
    updated_at: "2026-12-10T10:04:00Z",
  },
];

/// Upper bound for one UI wait on a loaded runner; a passing run never sleeps this long.
const UI_WAIT_MS = 15_000;
const TEST_TIMEOUT_MS = 60_000;

// The drawer and prompter are lazy chunks. Their first transform can outlast a findBy wait, so load them up front.
beforeAll(async () => {
  preloadSubagents();
  preloadPrompter();
  await vi.dynamicImportSettled();
}, TEST_TIMEOUT_MS);

beforeEach(() => {
  localStorage.setItem(ONBOARDING_STORAGE_KEY, JSON.stringify({ completed: true }));
  tauriMocks.isTauri.mockReset();
  tauriMocks.invoke.mockReset();
});

afterEach(() => {
  cleanup();
  localStorage.removeItem(ONBOARDING_STORAGE_KEY);
});

describe("App SubagentInspectorDrawer mount & toggle", () => {
  it("toggles SubagentInspectorDrawer open and closed via the Subagents chip and Escape key", async () => {
    tauriMocks.isTauri.mockReturnValue(false);
    render(<App initialView="chats" />);

    const toggle = screen.getByRole("button", { name: "Show subagent inspector" });
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByTestId("subagent-drawer-host")).toBeNull();

    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(await screen.findByRole("complementary", { name: "Agents" }, { timeout: UI_WAIT_MS })).toBeTruthy();
    expect(screen.getByText("No agent runs yet.")).toBeTruthy();

    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => {
      expect(screen.queryByTestId("subagent-drawer-host")).toBeNull();
    });
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
  });

  it("displays live & completed subagent tree, redacted logs, and SideChatsStrip in live mode", async () => {
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(true);
    let rejectStop!: () => void;
    tauriMocks.isTauri.mockReturnValue(true);
    tauriMocks.invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      switch (cmd) {
        case "get_daemon_live_view":
          return makeLiveView();
        case "get_providers":
          return makeProviders();
        case "get_providers_pacing":
          return DEMO_PROVIDERS_PACING;
        case "daemon_list_thread_summaries":
          return { schema_version: 1, has_more: false, next_cursor: null,
            threads: SAMPLE_THREADS.map(({ messages, ...thread }) => ({ ...thread, message_count: messages.length })) };
        case "daemon_cancel_delegate":
          return new Promise((_, reject) => { rejectStop = reject; });
        case "daemon_list_delegates":
          return SAMPLE_DELEGATES;
        case "daemon_get_thread_page": {
          const id = String(args?.id ?? "thr-main-01");
          const found = SAMPLE_THREADS.find((t) => t.id === id) ?? SAMPLE_THREADS[0];
          return { thread: found, older_cursor: null, has_more: false };
        }
        case "daemon_poll_events":
          // A long poll with nothing to report. A malformed reply would start backoff retries and resnapshots,
          // and an immediate empty one would spin the pump loop.
          return new Promise(() => {});
        default:
          return null;
      }
    });

    render(<App initialView="chats" />);

    const toggle = await screen.findByRole("button", { name: "Show subagent inspector" }, { timeout: UI_WAIT_MS });
    await waitFor(() => {
      expect(toggle.textContent).toContain("3");
      expect(toggle.textContent).toContain("2 live");
    }, { timeout: UI_WAIT_MS });

    // Open SubagentInspectorDrawer and verify live + completed nodes & secret redaction.
    fireEvent.click(toggle);
    const drawer = await screen.findByRole("complementary", { name: "Agents" }, { timeout: UI_WAIT_MS });
    expect(drawer).toBeTruthy();

    const workingNode = screen.getByRole("button", { name: /Inspect Sub · a1b2/ });
    const invalidStart = screen.getByRole("button", { name: "Inspect Invalid start" });
    for (const button of [workingNode, invalidStart]) {
      expect(button.querySelector(".fw-agent-time")?.textContent).toBe("—");
    }
    expect(within(invalidStart).getByText("Unknown provider · Unknown model · Unknown effort")).toBeTruthy();

    fireEvent.click(workingNode);
    expect(screen.getAllByRole("treeitem").length).toBeGreaterThanOrEqual(3);
    const logs = screen.getByLabelText("Redacted log stream");
    expect(logs.textContent).toContain("Bearer [REDACTED]");
    expect(logs.textContent).not.toContain("secret-token-999");

    const stop = () => screen.getByRole<HTMLButtonElement>("button", { name: /Stop Sub · a1b2/ });
    fireEvent.click(stop());
    fireEvent.click(toggle);
    fireEvent.click(toggle);
    expect(stop().disabled).toBe(true);
    fireEvent.click(stop());
    expect(tauriMocks.invoke.mock.calls.filter(([cmd]) => cmd === "daemon_cancel_delegate")).toHaveLength(1);
    fireEvent.click(toggle);
    await act(async () => rejectStop());
    fireEvent.click(toggle);
    expect(screen.getByText(/Could not stop Sub · a1b2/)).toBeTruthy();
    expect(stop().disabled).toBe(false);
    confirm.mockRestore();

    // Close drawer via close button.
    fireEvent.click(screen.getByRole("button", { name: "Close inspector" }));
    await waitFor(() => {
      expect(screen.queryByTestId("subagent-drawer-host")).toBeNull();
    });

    // Open Prompter and verify SideChatsStrip appears above the composer and clicking a subagent opens the inspector.
    fireEvent.click(screen.getByRole("tab", { name: "Chat" }));
    const strip = await screen.findByTestId("side-chats-strip", undefined, { timeout: UI_WAIT_MS });
    expect(strip).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: /Sub · a1b2/ }));
    expect(await screen.findByRole("complementary", { name: "Agents" }, { timeout: UI_WAIT_MS })).toBeTruthy();
  }, TEST_TIMEOUT_MS);
});
