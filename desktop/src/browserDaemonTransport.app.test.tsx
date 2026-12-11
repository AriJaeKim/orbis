// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const tauriMocks = vi.hoisted(() => ({
  isTauri: vi.fn<() => boolean>(() => false),
  invoke: vi.fn<(cmd: string, args?: Record<string, unknown>) => Promise<unknown>>(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: tauriMocks.isTauri,
  invoke: tauriMocks.invoke,
}));

import { App } from "./App";
import {
  resetBrowserDaemonProbeCache,
  ROUTE_COOKIE_REFRESH,
  ROUTE_DASHBOARD_SNAPSHOT,
  ROUTE_DELEGATES,
  ROUTE_HEALTH,
  ROUTE_PROVIDERS,
  ROUTE_THREADS,
} from "./browserDaemonTransport";

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

describe("App browser hosted daemon mode", () => {
  const fetchMock = vi.fn<typeof fetch>();

  beforeEach(() => {
    resetBrowserDaemonProbeCache();
    window.localStorage.clear();
    window.localStorage.setItem(
      "fw_desktop_onboarding_v1",
      JSON.stringify({ completed: true, skipped: false, mode: "vibe" }),
    );
    tauriMocks.isTauri.mockReset();
    tauriMocks.isTauri.mockReturnValue(false);
    tauriMocks.invoke.mockReset();
    fetchMock.mockReset();
    vi.stubGlobal("fetch", fetchMock);
  });

  afterEach(() => {
    cleanup();
    resetBrowserDaemonProbeCache();
    vi.unstubAllGlobals();
  });

  it("transitions to live writable mode in a non-Tauri browser when /v1/health and /v1/dashboard/snapshot succeed", async () => {
    const nowIso = new Date().toISOString();
    fetchMock.mockImplementation(async (input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      if (url === ROUTE_HEALTH) {
        return jsonResponse({ schema_version: 1, ok: true, service: "fw-daemon", version: "0.4.0" });
      }
      if (url === ROUTE_DASHBOARD_SNAPSHOT) {
        return jsonResponse({
          schema_version: 1,
          captured_at: nowIso,
          status: {
            pid: 4242,
            interval_s: 60,
            updated_at: nowIso,
            snapshot_at: nowIso,
            level: "OK",
            weekly_pct: 33,
            weekly_elapsed_pct: 40,
            session_pct: 12,
            meters: {},
          },
          pacing: { weekly_pct: 33, session_pct: 12 },
          providers: {},
        });
      }
      if (url === ROUTE_PROVIDERS) {
        return jsonResponse({
          schema_version: 1,
          providers: {
            anthropic: {
              id: "anthropic",
              schema_version: 1,
              enabled: true,
              display_name: "Anthropic Live",
              auth_mode: "subscription",
              protocol: "anthropic",
              base_url: null,
              api_key_env: null,
              api_key_present: false,
              unmetered: false,
              models: ["claude-sonnet-4-6"],
              burn_mode: false,
              burn_model_policy: "task_aligned",
              caps: { weekly_pct: null, five_hour_pct: null, monthly_usd: null },
            },
          },
        });
      }
      if (url === ROUTE_THREADS) {
        return jsonResponse({
          schema_version: 1,
          threads: [
            {
              id: "thr-web-1",
              title: "Hosted Browser Thread",
              provider: "claude",
              model: "claude-sonnet-4-6",
              created_at: nowIso,
              updated_at: nowIso,
              messages: [],
            },
          ],
        });
      }
      if (url === ROUTE_DELEGATES) {
        return jsonResponse({ schema_version: 1, delegates: [] });
      }
      return jsonResponse({ error: { code: "not_found" } }, 404);
    });

    render(<App />);

    await waitFor(() => {
      expect(screen.getByText("Live API")).toBeTruthy();
    });
    expect(screen.queryByText(/Demo data\./i)).toBeNull();

    await waitFor(() => {
      const urls = fetchMock.mock.calls.map(([u]) => String(u));
      expect(urls).toContain(ROUTE_THREADS);
      expect(urls).toContain(ROUTE_DELEGATES);
      expect(urls).toContain(ROUTE_PROVIDERS);
    });

    fireEvent.click(screen.getByRole("button", { name: /Threads/i }));
    await waitFor(() => {
      expect(screen.getByText("Hosted Browser Thread")).toBeTruthy();
    });
    expect(screen.queryByText("Daemon offline (read-only)")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: /Prompter/i }));
    await waitFor(() => {
      const textarea = screen.getByLabelText("Prompt") as HTMLTextAreaElement;
      expect(textarea.readOnly).toBe(false);
      expect(textarea.placeholder).toBe("Message the orchestrator");
    });
    expect(screen.queryByText("Daemon offline (read-only)")).toBeNull();
    expect(tauriMocks.invoke).not.toHaveBeenCalled();
  });

  it("falls back cleanly to Demo mode when /v1/health is unreachable", async () => {
    fetchMock.mockRejectedValue(new TypeError("Failed to fetch"));

    render(<App />);

    await waitFor(() => {
      expect(screen.getAllByText(/Demo data\./i).length).toBeGreaterThan(0);
    });

    fireEvent.click(screen.getByRole("button", { name: /Threads/i }));
    await waitFor(() => {
      expect(screen.getByText("Daemon offline (read-only)")).toBeTruthy();
    });

    fireEvent.click(screen.getByRole("button", { name: /Prompter/i }));
    await waitFor(() => {
      const textarea = screen.getByLabelText("Prompt") as HTMLTextAreaElement;
      expect(textarea.readOnly).toBe(true);
      expect(textarea.placeholder).toBe("Read-only");
    });
    expect(tauriMocks.invoke).not.toHaveBeenCalled();
  });

  it("surfaces daemon 401 unauthorized error instead of silently dropping into Demo mode", async () => {
    fetchMock.mockImplementation(async (input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      if (url === ROUTE_HEALTH) {
        return jsonResponse({ schema_version: 1, ok: true, service: "fw-daemon" });
      }
      if (url === ROUTE_COOKIE_REFRESH) {
        return new Response("<html>ok</html>", { status: 200 });
      }
      return jsonResponse({ error: { code: "unauthorized" } }, 401);
    });

    render(<App />);

    await waitFor(() => {
      expect(screen.getByText(/The Fleet Watch daemon refused this session\./i)).toBeTruthy();
    });
    expect(screen.queryByText(/Demo data\./i)).toBeNull();
    expect(tauriMocks.invoke).not.toHaveBeenCalled();
  });
});
