// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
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
import { api } from "./api";
import { loadCachedSnapshot } from "./cachedSnapshot";
import { ROUTE_CUSTOM_PROVIDERS, ROUTE_PROJECTS } from "./daemonPersistence";
import { DEMO_PROVIDERS, DEMO_PROVIDERS_PACING } from "./demo";
import { ROUTE_PACING_MODE, ROUTE_STATUS } from "./pacingPersistence";
import { applyPacingLocal } from "./providersPacing";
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
    vi.useRealTimers();
    vi.restoreAllMocks();
    resetBrowserDaemonProbeCache();
    vi.unstubAllGlobals();
  });

  function serveDaemon(snapshotAgeS?: number) {
    const host = { reachable: true, probes: 0 };
    const nowIso = new Date().toISOString();
    fetchMock.mockImplementation(async (input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      if (url === ROUTE_HEALTH) {
        host.probes++;
        if (!host.reachable) throw new TypeError("Failed to fetch");
        return jsonResponse({ schema_version: 1, ok: true, service: "fw-daemon", version: "0.4.0" });
      }
      if (url === ROUTE_DASHBOARD_SNAPSHOT) {
        return jsonResponse({
          schema_version: 1,
          captured_at: nowIso,
          status: {
            pid: 4242,
            snapshot_age_s: snapshotAgeS,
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
      const metadata = {
        id: "thr-web-1", title: "Hosted Browser Thread", provider: "claude",
        model: "claude-sonnet-4-6", created_at: nowIso, updated_at: nowIso,
      };
      if (url === `${ROUTE_THREADS}?view=summary&include_children=1`) {
        return jsonResponse({ schema_version: 1, threads: [{ ...metadata, message_count: 64 }],
          next_cursor: "web2", has_more: true });
      }
      if (url === `${ROUTE_THREADS}?view=summary&include_children=1&cursor=web2`) {
        return jsonResponse({ schema_version: 1, threads: [{ ...metadata, id: "thr-web-2",
          title: "Second Browser Thread", message_count: null }], next_cursor: null, has_more: false });
      }
      if (url.startsWith(`${ROUTE_THREADS}/thr-web-1?max_bytes=`)) {
        return jsonResponse({ schema_version: 1, thread: { ...metadata, messages: [
          { id: "latest", role: "assistant", content: "Bounded browser history", created_at: nowIso },
        ] }, older_cursor: "abc1", has_more: true });
      }
      if (url === ROUTE_DELEGATES) {
        return jsonResponse({ schema_version: 1, delegates: [] });
      }
      if (url === ROUTE_PROJECTS || url === ROUTE_CUSTOM_PROVIDERS) {
        const key = url === ROUTE_PROJECTS ? "project" : "provider";
        if (init?.method === "POST") {
          return jsonResponse({ schema_version: 1, [key]: JSON.parse(String(init.body)) });
        }
        return jsonResponse({ schema_version: 1, [`${key}s`]: [] });
      }
      return jsonResponse({ error: { code: "not_found" } }, 404);
    });
    return host;
  }

  async function advance(ms = 0) {
    await act(async () => { await vi.advanceTimersByTimeAsync(ms); });
  }

  it("revokes writes on a failed health check and restores them on one bounded retry", async () => {
    vi.useFakeTimers();
    const host = serveDaemon();
    render(<App />);
    await advance();
    expect(screen.getByText("Live API")).toBeTruthy();
    host.reachable = false;
    fireEvent.click(screen.getByRole("button", { name: "Refresh usage data now" }));
    await advance();
    expect(screen.getByText("Reconnecting · Cached data")).toBeTruthy();
    expect(screen.queryByText(/Demo data\./i)).toBeNull();
    expect(screen.getByTestId("cached-snapshot-pill")).toBeTruthy();
    fireEvent.click(screen.getByRole("tab", { name: "Chat" }));
    await act(async () => { await vi.dynamicImportSettled(); });
    expect((screen.getByLabelText("Prompt") as HTMLTextAreaElement).readOnly).toBe(true);
    host.reachable = true;
    await advance(999);
    expect(host.probes).toBe(2);
    await advance(1_001);
    expect(host.probes).toBe(3);
    expect((screen.getByLabelText("Prompt") as HTMLTextAreaElement).readOnly).toBe(false);
  });

  it.each(["timer", "online", "focus", "visibilitychange"])("recovers a cold unavailable host on %s", async (event) => {
    vi.useFakeTimers();
    const host = serveDaemon();
    host.reachable = false;
    render(<App />);
    await advance();
    expect(screen.getAllByText(/Demo data\./i).length).toBeGreaterThan(0);
    host.reachable = true;
    if (event === "visibilitychange") {
      vi.spyOn(document, "visibilityState", "get").mockReturnValueOnce("hidden").mockReturnValue("visible");
      fireEvent(document, new Event(event));
      await advance();
      expect(host.probes).toBe(1);
      fireEvent(document, new Event(event));
    } else if (event !== "timer") {
      fireEvent(window, new Event(event));
    }
    await advance(event === "timer" ? 2_000 : 0);
    expect(screen.getByText("Live API")).toBeTruthy();
    await advance(3_000);
    expect(host.probes).toBe(2);
  });

  it.each(["Project", "Provider"])("retains the %s draft through failed health, save and recovery", async (kind) => {
    vi.useFakeTimers();
    const host = serveDaemon();
    const project = kind === "Project";
    const route = project ? ROUTE_PROJECTS : ROUTE_CUSTOM_PROVIDERS;
    const writes = () => fetchMock.mock.calls.filter(([url, init]) => url === route && init?.method === "POST");
    const field = project ? /Project Name/i : "Provider Name";
    const submit = () => fireEvent.click(project
      ? screen.getByTestId("create-project-submit")
      : screen.getByRole("button", { name: "Save Provider" }));

    render(<App initialView={project ? "work" : "providers"} />);
    await advance();
    fireEvent.click(screen.getByRole("button", { name: project ? "+ New Project" : "+ Add Provider" }));
    fireEvent.change(screen.getByLabelText(field), { target: { value: "Keep me" } });
    host.reachable = false;
    fireEvent(window, new Event("focus"));
    await advance();
    expect(host.probes).toBe(2);
    submit();
    await advance();
    expect(screen.getByText(new RegExp(`${kind} was not saved:.*disconnected`))).toBeTruthy();
    expect(screen.queryByText(/demo only/i)).toBeNull();
    expect(screen.getByDisplayValue("Keep me")).toBeTruthy();
    expect(writes()).toHaveLength(0);

    host.reachable = true;
    await advance(2_000);
    expect(host.probes).toBe(3);
    expect(screen.getByDisplayValue("Keep me")).toBeTruthy();
    expect(writes()).toHaveLength(0);
    submit();
    await advance();
    expect(writes()).toHaveLength(1);
    expect(JSON.parse(String(writes()[0][1]?.body))).toMatchObject({ [project ? "name" : "display_name"]: "Keep me" });
    expect(screen.queryByLabelText(field)).toBeNull();
  });

  it("ages the subtitle and reconnecting pill from the original receipt across failed polls", async () => {
    vi.useFakeTimers();
    const host = serveDaemon(60);
    render(<App />);
    await advance();
    expect(screen.getByText("Live daemon data · updated 1m ago")).toBeTruthy();
    host.reachable = false;
    fireEvent.click(screen.getByRole("button", { name: "Refresh usage data now" }));
    await advance();
    expect(screen.getByTestId("cached-snapshot-pill").textContent).toContain("snapshot 1m ago");
    await advance(120_000);
    expect(screen.getByText("Daemon data · updated 3m ago")).toBeTruthy();
    expect(screen.getByTestId("cached-snapshot-pill").textContent).toContain("snapshot 3m ago");
  });

  it("counts time spent waiting for providers against the age of the dashboard", async () => {
    vi.useFakeTimers();
    const receivedAtMs = Date.now();
    serveDaemon(299);
    vi.spyOn(api, "providers").mockImplementationOnce(() =>
      new Promise((resolve) => setTimeout(() => resolve(DEMO_PROVIDERS), 3_000)));
    render(<App />);
    await advance(3_000);
    expect(screen.getByText("Connected · Stale data")).toBeTruthy();
    expect(screen.queryByText("Live API")).toBeNull();
    expect(loadCachedSnapshot(window.localStorage)?.cachedAtMs).toBe(receivedAtMs);
  });

  it("bounds failed foreground probes and cancels recovery when unmounted", async () => {
    vi.useFakeTimers();
    const host = serveDaemon();
    host.reachable = false;
    const view = render(<App />);
    await advance();
    for (const event of ["online", "focus", "online"]) {
      fireEvent(window, new Event(event));
      await advance();
    }
    expect(host.probes).toBe(2);
    view.unmount();
    fireEvent(window, new Event("online"));
    await advance(60_000);
    expect(host.probes).toBe(2);
  });

  it.each([
    "write", "registry read", "status read", "lost reply", "malformed reply", "missing modes",
    "stale status", "missing provider", "missing status mode",
  ])("reports a pacing %s failure and refreshes without replaying the write", async (failure) => {
    vi.useFakeTimers();
    serveDaemon();
    const serve = fetchMock.getMockImplementation()!;
    let saved = false;
    let failRead = false;
    fetchMock.mockImplementation(async (input, init) => {
      if (input === ROUTE_PACING_MODE && init?.method === "POST") {
        if (failure === "write") return jsonResponse({ error: { code: "config_write_failed" } }, 500);
        saved = true;
        failRead = true;
        if (failure === "lost reply") throw new TypeError("Network unavailable");
        if (failure === "malformed reply") return new Response("invalid JSON");
        if (failure === "missing modes") return jsonResponse({});
        return jsonResponse({ provider_pacing_modes: { anthropic: "hold" } });
      }
      if (failRead && input === ROUTE_PROVIDERS) {
        if (failure === "registry read") return jsonResponse({ error: { code: "unavailable" } }, 503);
        if (failure === "missing provider") return jsonResponse({ schema_version: 1, providers: {} });
      }
      if (input === ROUTE_STATUS) {
        if (failRead && failure === "status read") return jsonResponse({ error: { code: "unavailable" } }, 503);
        if (failRead && failure === "stale status") {
          return jsonResponse({ schema_version: 1, status: { provider_pacing_modes: { anthropic: "normal" } } });
        }
        if (failRead && failure === "missing status mode") return jsonResponse({ schema_version: 1, status: {} });
        return jsonResponse({ schema_version: 1, status: { provider_pacing_modes: saved ? { anthropic: "hold" } : {} } });
      }
      return serve(input, init);
    });
    render(<App initialView="providers" />);
    await advance();
    const group = screen.getByRole("radiogroup", { name: "Pacing for Anthropic Live" });
    const hold = within(group).getByRole("radio", { name: "Hold" });
    fireEvent.click(hold);
    await advance();
    expect(hold.getAttribute("aria-checked")).toBe("false");
    if (failure === "write") {
      expect(screen.getByText(/config_write_failed/).closest('[role="alert"]')?.textContent).toContain("Pacing not changed.");
    } else {
      expect(screen.queryByText(/Pacing not changed/)).toBeNull();
      expect(screen.getByText(/The pacing change is unconfirmed/i).closest('[role="alert"]')?.textContent)
        .toBe("The pacing change is unconfirmed. Refresh to check the active mode.");
    }
    failRead = false;
    fireEvent.click(within(group.closest("section")!).getByRole("button", { name: "Refresh" }));
    await advance();
    expect(hold.getAttribute("aria-checked")).toBe(String(saved));
    expect(screen.queryByText(/The pacing change is unconfirmed|Pacing not changed/i)).toBeNull();
    expect(fetchMock.mock.calls.filter(([input]) => input === ROUTE_PACING_MODE)).toHaveLength(1);
  });

  it("keeps the confirmed mode when a refresh started during the save finishes last", async () => {
    vi.useFakeTimers();
    serveDaemon();
    const original = { ...DEMO_PROVIDERS_PACING, overrides_persisted: true };
    const saved = applyPacingLocal(original, "anthropic", "hold");
    const reads = vi.spyOn(api, "providersPacing").mockResolvedValue(original).mockResolvedValueOnce(original)
      .mockImplementationOnce(() => new Promise((resolve) => setTimeout(() => resolve(original), 500)));
    const save = vi.spyOn(api, "setPacingMode").mockImplementationOnce(() =>
      new Promise((resolve) => setTimeout(() => resolve(saved), 100)));
    render(<App initialView="providers" />);
    await advance();
    const group = screen.getByRole("radiogroup", { name: "Pacing for Anthropic Subscription" });
    const hold = within(group).getByRole("radio", { name: "Hold" });
    fireEvent.click(hold);
    expect(save).toHaveBeenCalledWith("anthropic", "hold");
    fireEvent(window, new Event("focus"));
    await advance(100);
    expect(reads).toHaveBeenCalledTimes(2);
    expect(hold.getAttribute("aria-checked")).toBe("true");
    await advance(400);
    expect(hold.getAttribute("aria-checked")).toBe("true");
    fireEvent(window, new Event("focus"));
    await advance();
    expect(hold.getAttribute("aria-checked")).toBe("false");
  });

  it("transitions to live writable mode in a non-Tauri browser when /v1/health and /v1/dashboard/snapshot succeed", async () => {
    serveDaemon();

    render(<App />);

    await waitFor(() => {
      expect(screen.getByText("Live API")).toBeTruthy();
    });
    expect(screen.queryByText(/Demo data\./i)).toBeNull();

    await waitFor(() => {
      const urls = fetchMock.mock.calls.map(([u]) => String(u));
      expect(urls).toContain(`${ROUTE_THREADS}?view=summary&include_children=1&cursor=web2`);
      expect(urls).not.toContain(ROUTE_THREADS);
      expect(urls.filter(url => url.startsWith(`${ROUTE_THREADS}/`))).toEqual([]);
      expect(urls).toContain(ROUTE_DELEGATES);
      expect(urls).toContain(ROUTE_PROVIDERS);
    });

    fireEvent.click(screen.getByRole("tab", { name: "Chat" }));
    await waitFor(() => {
      const urls = fetchMock.mock.calls.map(([u]) => String(u));
      expect(urls.filter(url => url.startsWith(`${ROUTE_THREADS}/`))).toEqual([
        expect.stringMatching(/^\/v1\/threads\/thr-web-1\?max_bytes=\d+$/),
      ]);
    });
    fireEvent.click(screen.getByRole("button", { name: /Threads/i }));
    await waitFor(() => {
      expect(screen.getByText("Hosted Browser Thread", { selector: ".threads-row-title" })).toBeTruthy();
      expect(screen.getByText("Second Browser Thread")).toBeTruthy();
    });
    expect(screen.queryByText("Daemon offline (read-only)")).toBeNull();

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

    fireEvent.click(screen.getByRole("tab", { name: "Chat" }));
    fireEvent.click(screen.getByRole("button", { name: /Threads/i }));
    await waitFor(() => {
      expect(screen.getByText("Daemon offline (read-only)")).toBeTruthy();
    });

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
