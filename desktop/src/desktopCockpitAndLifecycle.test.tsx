// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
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
import { resetBrowserDaemonProbeCache } from "./browserDaemonTransport";
import { OwnerRequests } from "./components/approval-inbox/ApprovalInboxPanel";
import {
  BACKOFF_MS,
  InteractionStore,
  interactionStore,
  ownerPendingLabel,
} from "./components/approval-inbox/useInteractions";
import { loadHomeCockpitSignals } from "./components/home/homeCockpitModel";
import type { DaemonStreamMessage } from "./daemonEvents";
import { DEMO_PROVIDERS_PACING } from "./demo";
import type { ApprovalCard, ApprovalSecretMetadata, ApprovalSection } from "./generated/v1-approvals";
import { V1_ROUTES } from "./generated/v1-client";
import { OwnerApiError, ownerApi, type OwnerApi } from "./humanApprovals";
import { LiveFeed } from "./panelWorkbench/LiveFeed";
import { apiJson } from "./panelWorkbench/panelFeeds";
import { ScopedProject } from "./routeRegistry";
import { ONBOARDING_STORAGE_KEY } from "./shellState";

const T3_ID = `t3r-${"d".repeat(48)}`;
const SECRET_ID = `sec_${"e".repeat(32)}`;

let hidden = false;

function setHidden(next: boolean) {
  hidden = next;
  act(() => {
    fireEvent(document, new Event("visibilitychange"));
  });
}

function makeCard(patch: Partial<ApprovalCard> = {}): ApprovalCard {
  return {
    id: T3_ID,
    revision: "1".repeat(64),
    action_sha256: "2".repeat(64),
    thread_id: "thread-1",
    run_id: "run-1",
    project_id: "proj-alpha",
    requested_by: "codex",
    requested_at: "2027-01-02T00:00:00Z",
    state: "pending",
    body: {
      kind: "approval",
      title: "Run check",
      action: "npm test",
      target: "desktop",
      scope: "Once",
      effect: "Reads files",
      allowed: ["accept", "decline"],
    },
    ...patch,
  };
}

const SAMPLE_SECRET: ApprovalSecretMetadata = {
  request_id: SECRET_ID,
  label: "API secret",
  hint: "Vault token",
  delivery: "token",
  created_at: "2027-01-02T00:00:00Z",
  expires_at: "2027-01-02T01:00:00Z",
};

function makeFakeOwnerApi(cards: ApprovalCard[] = [makeCard()], secrets: ApprovalSecretMetadata[] = [SAMPLE_SECRET]): OwnerApi {
  return {
    signIn: vi.fn<OwnerApi["signIn"]>(async () => {}),
    signOut: vi.fn<OwnerApi["signOut"]>(async () => {}),
    t3Requests: vi.fn<OwnerApi["t3Requests"]>(async (): Promise<ApprovalSection> => ({
      status: "ok",
      truncated: true,
      items: cards,
    })),
    respond: vi.fn<OwnerApi["respond"]>(async (id, input) => ({
      schema_version: 1,
      ok: false,
      id,
      revision: input.revision,
      action_sha256: input.action_sha256,
      attemptId: input.attemptId,
      status: "unconfirmed",
    })),
    check: vi.fn<OwnerApi["check"]>(async (id, input) => ({
      schema_version: 1,
      ok: true,
      id,
      revision: input.revision,
      action_sha256: input.action_sha256,
      attemptId: input.attemptId,
      status: "recorded",
    })),
    secrets: vi.fn<OwnerApi["secrets"]>(async () => secrets),
    submitSecret: vi.fn<OwnerApi["submitSecret"]>(async (id) => ({
      schema_version: 1,
      ok: true,
      request_id: id,
      status: "submitted",
    })),
    cancelSecret: vi.fn<OwnerApi["cancelSecret"]>(async (id) => ({
      schema_version: 1,
      ok: true,
      request_id: id,
      status: "cancelled",
    })),
  };
}

beforeEach(() => {
  hidden = false;
  tauriMocks.isTauri.mockReturnValue(true);
  tauriMocks.invoke.mockReset();
  resetBrowserDaemonProbeCache();
  localStorage.clear();
  localStorage.setItem(ONBOARDING_STORAGE_KEY, JSON.stringify({ completed: true }));
  vi.spyOn(document, "hidden", "get").mockImplementation(() => hidden);
  vi.spyOn(document, "visibilityState", "get").mockImplementation(() => (hidden ? "hidden" : "visible"));
});

afterEach(() => {
  cleanup();
  interactionStore.clearSession("owner_session_required");
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  localStorage.clear();
});

describe("D-02: Tauri Home Cockpit and ScopedProject memory IPC wiring", () => {
  it("routes Home Cockpit live, Colab, and local LLM signals through daemon_panel_request in live Tauri", async () => {
    const fetchSpy = vi.spyOn(globalThis, "fetch");
    tauriMocks.invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "daemon_get_fleet_peers") {
        return { ok: true, peers: [{ host: "self", online: true, local_llms: [] }] };
      }
      if (cmd === "daemon_panel_request") {
        const req = args?.request as { method: string; route: string };
        if (req.route === V1_ROUTES.getDoctor) return { schema_version: 1, memory: { used_percent: 64 } };
        if (req.route === V1_ROUTES.getRuntimeRequests) return { schema_version: 1, ok: true, requests: [] };
        if (req.route === V1_ROUTES.getLive) {
          return {
            schema_version: 1,
            hardware: { cpu: { used_pct: 29, cores: 16 }, ram: { used_pct: 65 } },
            open_prs: { ok: true, count: 4 },
            gate_queue: { available: true, counts: { running: 1, queued: 0, failed: 0 } },
          };
        }
        if (req.route === V1_ROUTES.getColabStatus) {
          return { schema_version: 1, status: "running", gpu_tier: "a100", model: "qwen4-27b" };
        }
        if (req.route === V1_ROUTES.getLocalLlmStatus) {
          return { status: "ready", model_name: "bonsai-8b", port: 8081 };
        }
      }
      return null;
    });

    const signals = await loadHomeCockpitSignals({ live: true, isTauri: true, isBrowserDaemon: false });
    expect(fetchSpy).not.toHaveBeenCalled();
    expect(signals.liveSupplement).toMatchObject({ cpuPct: 29, cpuCores: 16, openPrCount: 4, gateRunning: 1 });
    expect(signals.colab).toMatchObject({ status: "running", gpu_tier: "a100", model: "qwen4-27b" });
    expect(signals.localLlm).toMatchObject({ state: "ready", modelName: "bonsai-8b", port: 8081 });
  });

  it("allows unstamped local LLM and project memory replies in browser transport via apiJson", async () => {
    tauriMocks.isTauri.mockReturnValue(false);
    const fetchMock = vi.fn<typeof fetch>(async (input) => {
      const url = String(input);
      if (url === V1_ROUTES.getLocalLlmStatus) {
        return new Response(JSON.stringify({ status: "healthy", model_name: "local-qwen" }), { status: 200 });
      }
      return new Response(JSON.stringify({ memories: [] }), { status: 200 });
    });
    vi.stubGlobal("fetch", fetchMock);

    const llm = await apiJson("GET", V1_ROUTES.getLocalLlmStatus);
    const mem = await apiJson("GET", V1_ROUTES.getProjectsProjectIdMemory.replace("{project_id}", "proj-1"));
    expect(llm).toMatchObject({ status: "healthy" });
    expect(mem).toEqual({ memories: [] });
  });

  it("wires ScopedProject memory GET, POST, and DELETE through Tauri daemon_panel_request without Web-only fallback", async () => {
    const projectRoute = V1_ROUTES.getProjectsProjectIdMemory.replace("{project_id}", "proj-1");
    const panelCalls: Array<{ method: string; route: string; body?: unknown }> = [];
    let stored = [
      {
        id: "mem_existing",
        project_id: "proj-1",
        key: "test-cmd",
        category: "build",
        content: "npm test",
        pinned: false,
      },
    ];

    tauriMocks.invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "daemon_list_projects") {
        return {
          projects: [
            { id: "proj-1", name: "Orbis", priority: "p1", goal: "Ship", orchestrator: "auto" },
          ],
        };
      }
      if (cmd === "daemon_panel_request") {
        const req = args?.request as { method: string; route: string; body?: Record<string, unknown> };
        panelCalls.push(req);
        if (req.method === "GET" && req.route === projectRoute) {
          return { memories: stored };
        }
        if (req.method === "POST" && req.route === projectRoute) {
          const created = {
            id: "mem_created",
            project_id: "proj-1",
            key: String(req.body?.key),
            category: String(req.body?.category),
            content: String(req.body?.content),
            pinned: Boolean(req.body?.pinned),
          };
          stored = [created, ...stored];
          return { memory: created };
        }
        if (req.method === "DELETE" && req.route === `${projectRoute}/mem_existing`) {
          stored = stored.filter((item) => item.id !== "mem_existing");
          return { ok: true };
        }
      }
      throw new Error(`Unexpected command ${cmd}`);
    });

    render(<ScopedProject id="proj-1" live onOpen={vi.fn()} threads={[]} />);

    expect(screen.queryByText("Available in Web Work")).toBeNull();
    expect(await screen.findByText("npm test")).toBeTruthy();

    // Reject blank key client-side without invoking POST
    fireEvent.click(screen.getByRole("button", { name: "Save memory" }));
    expect(await screen.findByRole("alert")).toBeTruthy();
    expect(panelCalls.filter((c) => c.method === "POST")).toHaveLength(0);

    // Create a new pinned project memory entry
    fireEvent.change(screen.getByLabelText("Memory key"), { target: { value: "rust-gate" } });
    fireEvent.change(screen.getByLabelText("Memory category"), { target: { value: "lesson" } });
    fireEvent.click(screen.getByLabelText("Pin memory"));
    fireEvent.change(screen.getByLabelText("Memory content"), { target: { value: "Run file_size check" } });
    fireEvent.click(screen.getByRole("button", { name: "Save memory" }));

    expect(await screen.findByText("Run file_size check")).toBeTruthy();
    expect(panelCalls).toContainEqual({
      method: "POST",
      route: projectRoute,
      body: { key: "rust-gate", category: "lesson", content: "Run file_size check", pinned: true },
    });

    // Delete the older entry via bodyless DELETE
    fireEvent.click(screen.getByRole("button", { name: "Delete memory test-cmd" }));
    await waitFor(() => expect(screen.queryByText("npm test")).toBeNull());
    expect(panelCalls).toContainEqual({
      method: "DELETE",
      route: `${projectRoute}/mem_existing`,
    });
  });

  it("guards delayed initial memory GET against an intervening POST, keeps failed list loads Unknown, and resets savingMemory on project switch", async () => {
    const proj1Route = V1_ROUTES.getProjectsProjectIdMemory.replace("{project_id}", "proj-1");
    const proj2Route = V1_ROUTES.getProjectsProjectIdMemory.replace("{project_id}", "proj-2");
    let storedProj1 = [
      {
        id: "mem_old",
        project_id: "proj-1",
        key: "existing-key",
        category: "build",
        content: "Existing entry",
        pinned: false,
      },
    ];
    let resolveInitialGet!: (val: unknown) => void;
    let resolveSlowPost!: (val: unknown) => void;
    let proj1GetCalls = 0;
    let proj1PostCalls = 0;
    let failProj2Gets = false;

    tauriMocks.invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "daemon_list_projects") {
        return {
          projects: [
            { id: "proj-1", name: "Alpha", priority: "p1", goal: "One", orchestrator: "auto" },
            { id: "proj-2", name: "Beta", priority: "p2", goal: "Two", orchestrator: "auto" },
          ],
        };
      }
      if (cmd === "daemon_panel_request") {
        const req = args?.request as { method: string; route: string; body?: Record<string, unknown> };
        if (req.method === "GET" && req.route === proj1Route) {
          proj1GetCalls += 1;
          if (proj1GetCalls === 1) {
            return new Promise((resolve) => { resolveInitialGet = resolve; });
          }
          return { memories: storedProj1 };
        }
        if (req.method === "POST" && req.route === proj1Route) {
          proj1PostCalls += 1;
          if (proj1PostCalls === 2) {
            return new Promise((resolve) => { resolveSlowPost = resolve; });
          }
          const created = {
            id: `mem_new_${proj1PostCalls}`,
            project_id: "proj-1",
            key: String(req.body?.key),
            category: String(req.body?.category),
            content: String(req.body?.content),
            pinned: Boolean(req.body?.pinned),
          };
          storedProj1 = [created, ...storedProj1];
          return { memory: created };
        }
        if (req.method === "GET" && req.route === proj2Route) {
          if (failProj2Gets) throw new Error("read failed");
          return { memories: [] };
        }
        if (req.method === "POST" && req.route === proj2Route) {
          return {
            memory: {
              id: "mem_proj2",
              project_id: "proj-2",
              key: String(req.body?.key),
              category: String(req.body?.category),
              content: String(req.body?.content),
              pinned: false,
            },
          };
        }
      }
      return null;
    });

    const view = render(<ScopedProject id="proj-1" live onOpen={vi.fn()} threads={[]} />);
    expect(screen.getByTestId("scoped-project-memory").textContent).toContain("Unknown");

    // Save a new memory BEFORE the delayed initial GET finishes
    fireEvent.change(screen.getByLabelText("Memory key"), { target: { value: "race-key" } });
    fireEvent.change(screen.getByLabelText("Memory content"), { target: { value: "Saved before initial GET" } });
    fireEvent.click(screen.getByRole("button", { name: "Save memory" }));

    expect(await screen.findByText("Saved before initial GET")).toBeTruthy();
    expect(screen.getByText("Existing entry")).toBeTruthy();

    // Now resolve the delayed initial GET with a stale snapshot missing the newly saved entry
    await act(async () => {
      resolveInitialGet({ memories: [storedProj1[1]] });
    });
    expect(screen.getByText("Saved before initial GET")).toBeTruthy();

    // Start a slow POST on proj-1, then switch to proj-2 while savingMemory is true
    fireEvent.change(screen.getByLabelText("Memory key"), { target: { value: "slow-key" } });
    fireEvent.change(screen.getByLabelText("Memory content"), { target: { value: "In-flight save" } });
    fireEvent.click(screen.getByRole("button", { name: "Save memory" }));
    expect((screen.getByRole("button", { name: "Saving…" }) as HTMLButtonElement).disabled).toBe(true);

    failProj2Gets = true;
    view.rerender(<ScopedProject id="proj-2" live onOpen={vi.fn()} threads={[]} />);
    const saveBtn = screen.getByRole("button", { name: "Save memory" }) as HTMLButtonElement;
    expect(saveBtn.disabled).toBe(false);

    // Saving on proj-2 while GET fails keeps list state Unknown instead of showing a partial 1-row list
    fireEvent.change(screen.getByLabelText("Memory key"), { target: { value: "blind-save" } });
    fireEvent.change(screen.getByLabelText("Memory content"), { target: { value: "Do not render partial list" } });
    fireEvent.click(saveBtn);
    await waitFor(() => expect((screen.getByLabelText("Memory key") as HTMLInputElement).value).toBe(""));
    expect(screen.queryByText("Do not render partial list")).toBeNull();
    expect(screen.getByTestId("scoped-project-memory").textContent).toContain("Unknown");

    // Cleanly settle the orphaned proj-1 POST without affecting proj-2
    await act(async () => {
      resolveSlowPost({
        memory: {
          id: "mem_late",
          project_id: "proj-1",
          key: "slow-key",
          category: "convention",
          content: "In-flight save",
          pinned: false,
        },
      });
    });
    expect(screen.queryByText("In-flight save")).toBeNull();
  });
});

describe("D-04: InteractionStore logout, tray-hide, and offline transition sync", () => {
  it("clears cards, secrets, states, and flags on signOut even when daemon is offline", async () => {
    vi.useFakeTimers();
    const api = makeFakeOwnerApi();
    vi.mocked(api.signOut).mockRejectedValueOnce(new OwnerApiError("daemon_offline", null, false));
    const store = new InteractionStore(api);

    await act(async () => {
      render(<OwnerRequests store={store} />);
    });
    expect(store.getSnapshot().cards).toHaveLength(1);
    expect(store.getSnapshot().secrets).toHaveLength(1);
    expect(store.getSnapshot().truncated).toBe(true);

    // Record an interaction state entry, then sign out while daemon is offline
    await act(async () => {
      await store.submitSecret(SECRET_ID, "top-secret");
    });
    expect(store.getSnapshot().states.size).toBe(1);

    await act(async () => {
      await store.signOut();
    });
    const afterLogout = store.getSnapshot();
    expect(afterLogout.cards).toBeNull();
    expect(afterLogout.secrets).toBeNull();
    expect(afterLogout.truncated).toBe(false);
    expect(afterLogout.stopped).toBe(false);
    expect(afterLogout.loading).toBe(false);
    expect(afterLogout.states.size).toBe(0);
    expect(afterLogout.t3Problem).toBe("daemon_offline");
    expect(ownerPendingLabel(afterLogout)).toBe("Unknown");
  });

  it("syncs the shared interactionStore when ownerApi.signOut invokes owner_logout directly", async () => {
    tauriMocks.invoke.mockImplementation(async (cmd: string) => {
      if (cmd === "owner_list_approvals") {
        return { schema_version: 1, ok: true, t3: { status: "ok", truncated: false, items: [makeCard()] } };
      }
      if (cmd === "owner_list_secrets") {
        return { schema_version: 1, ok: true, pending: [SAMPLE_SECRET] };
      }
      if (cmd === "owner_logout") {
        return { authenticated: false };
      }
      return null;
    });

    await act(async () => {
      await interactionStore.read();
    });
    expect(interactionStore.getSnapshot().cards).toHaveLength(1);
    expect(interactionStore.getSnapshot().secrets).toHaveLength(1);

    await act(async () => {
      await ownerApi.signOut();
    });
    expect(tauriMocks.invoke).toHaveBeenCalledWith("owner_logout", {});
    expect(interactionStore.getSnapshot()).toMatchObject({
      cards: null,
      secrets: null,
      signInNeeded: true,
      t3Problem: "owner_session_required",
      secretsProblem: "owner_session_required",
    });
  });

  it("clears Tauri session state on tray hide and preserves only unconfirmed attempts across offline transitions", async () => {
    vi.useFakeTimers();
    const api = makeFakeOwnerApi();
    const store = new InteractionStore(api);

    await act(async () => {
      render(<OwnerRequests store={store} />);
    });
    expect(store.getSnapshot().cards).toHaveLength(1);

    // Trigger an unconfirmed respond attempt, then simulate daemon offline transition
    fireEvent.click(screen.getByRole("button", { name: "Approve once" }));
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Confirm: Approve once" }));
    });
    expect(store.stateOf(T3_ID).phase).toBe("unconfirmed");

    act(() => {
      store.syncOnline(false);
    });
    expect(store.getSnapshot().cards).toBeNull();
    expect(store.getSnapshot().t3Problem).toBe("daemon_offline");
    expect(store.getSnapshot().states.get(T3_ID)?.phase).toBe("unconfirmed");

    // Reconnect triggers immediate poll without waiting for BACKOFF_MS
    const readsBefore = vi.mocked(api.t3Requests).mock.calls.length;
    await act(async () => {
      store.syncOnline(true);
    });
    expect(vi.mocked(api.t3Requests).mock.calls.length).toBe(readsBefore + 1);
    expect(store.getSnapshot().cards).toHaveLength(1);

    // Hide window to tray in live Tauri -> clears cards/secrets and stops timer polls while retaining unconfirmed attempt metadata
    setHidden(true);
    expect(store.getSnapshot()).toMatchObject({
      cards: null,
      secrets: null,
      signInNeeded: true,
      t3Problem: "owner_session_required",
    });
    expect(store.getSnapshot().states.size).toBe(1);
    expect(store.getSnapshot().states.get(T3_ID)).toEqual({
      phase: "unconfirmed",
      attempt: expect.objectContaining({
        revision: "1".repeat(64),
        action_sha256: "2".repeat(64),
      }),
      notice: "unconfirmed",
    });
    const readsAtHide = vi.mocked(api.t3Requests).mock.calls.length;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(BACKOFF_MS * 2);
    });
    expect(vi.mocked(api.t3Requests).mock.calls.length).toBe(readsAtHide);
  });

  it("converts in-flight sending/checking attempts to unconfirmed across offline, tray hide, and logout without retaining cards or secrets", async () => {
    const api = makeFakeOwnerApi();
    let resolveRespond!: (value: Awaited<ReturnType<OwnerApi["respond"]>>) => void;
    let capturedAttemptId = "";
    vi.mocked(api.respond).mockImplementationOnce((id, input) => {
      capturedAttemptId = input.attemptId;
      return new Promise((resolve) => {
        resolveRespond = () =>
          resolve({
            schema_version: 1,
            ok: true,
            id,
            revision: input.revision,
            action_sha256: input.action_sha256,
            attemptId: input.attemptId,
            status: "recorded",
          });
      });
    });
    let resolveSecret!: () => void;
    vi.mocked(api.submitSecret).mockImplementationOnce(
      (id) =>
        new Promise((resolve) => {
          resolveSecret = () => resolve({ schema_version: 1, ok: true, request_id: id, status: "submitted" });
        }),
    );

    const store = new InteractionStore(api);
    await act(async () => {
      render(<OwnerRequests store={store} />);
    });

    // Start both a T3 reply (`sending`) and a secret submission (`sending`)
    fireEvent.click(screen.getByRole("button", { name: "Approve once" }));
    act(() => {
      fireEvent.click(screen.getByRole("button", { name: "Confirm: Approve once" }));
    });
    act(() => {
      void store.submitSecret(SECRET_ID, "super-secret-value");
    });
    expect(store.stateOf(T3_ID).phase).toBe("sending");
    expect(store.stateOf(SECRET_ID).phase).toBe("sending");

    // Transition offline while both are in flight
    act(() => {
      store.syncOnline(false);
    });
    const offlineSnap = store.getSnapshot();
    expect(offlineSnap.cards).toBeNull();
    expect(offlineSnap.secrets).toBeNull();
    expect(offlineSnap.states.has(SECRET_ID)).toBe(false);
    expect(offlineSnap.states.size).toBe(1);
    const savedState = offlineSnap.states.get(T3_ID);
    expect(savedState).toEqual({
      phase: "unconfirmed",
      attempt: {
        revision: "1".repeat(64),
        action_sha256: "2".repeat(64),
        attemptId: capturedAttemptId,
      },
      notice: "unconfirmed",
    });
    expect(JSON.stringify(savedState)).not.toContain("super-secret-value");
    expect(JSON.stringify(savedState)).not.toContain("npm test");

    // Late receipts settle after session change; card stays locked in unconfirmed on reconnect
    await act(async () => {
      resolveRespond({} as never);
      resolveSecret();
    });
    await act(async () => {
      store.syncOnline(true);
    });
    expect((screen.getByRole("button", { name: "Approve once" }) as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByRole("button", { name: "Check status" })).toBeTruthy();

    // Start an in-flight check, then hide to tray and sign out -> remains unconfirmed with Check status after sign-in
    let resolveBlockedCheck!: () => void;
    vi.mocked(api.check).mockImplementationOnce(
      (id, input) =>
        new Promise((resolve) => {
          resolveBlockedCheck = () =>
            resolve({
              schema_version: 1,
              ok: true,
              id,
              revision: input.revision,
              action_sha256: input.action_sha256,
              attemptId: input.attemptId,
              status: "unconfirmed",
            });
        }),
    );
    act(() => {
      fireEvent.click(screen.getByRole("button", { name: "Check status" }));
    });
    expect(store.stateOf(T3_ID).phase).toBe("checking");

    setHidden(true);
    expect(store.getSnapshot().cards).toBeNull();
    expect(store.getSnapshot().secrets).toBeNull();
    expect(store.getSnapshot().states.get(T3_ID)?.phase).toBe("unconfirmed");

    await act(async () => {
      await store.signOut();
      resolveBlockedCheck();
    });
    expect(store.getSnapshot().states.get(T3_ID)?.phase).toBe("unconfirmed");

    setHidden(false);
    await act(async () => {
      await store.signIn("owner", "pass");
    });
    expect((screen.getByRole("button", { name: "Approve once" }) as HTMLButtonElement).disabled).toBe(true);
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Check status" }));
    });
    expect(api.respond).toHaveBeenCalledTimes(1);
    expect(api.check).toHaveBeenLastCalledWith(T3_ID, {
      revision: "1".repeat(64),
      action_sha256: "2".repeat(64),
      attemptId: capturedAttemptId,
    });
    expect(screen.getByRole("status").textContent).toBe("Recorded.");
  });

  it("queues an immediate fresh read when reconnecting during an obsolete read and clears loading on failed signIn", async () => {
    vi.useFakeTimers();
    const staleCard = makeCard({
      body: {
        kind: "approval",
        title: "Stale card",
        action: "echo old",
        target: "desktop",
        scope: "Once",
        effect: "Reads",
        allowed: ["accept"],
      },
    });
    const freshCard = makeCard({
      revision: "9".repeat(64),
      body: {
        kind: "approval",
        title: "Fresh card",
        action: "echo fresh",
        target: "desktop",
        scope: "Once",
        effect: "Reads",
        allowed: ["accept"],
      },
    });
    const api = makeFakeOwnerApi([freshCard]);

    let finishObsoleteRead!: (val: ApprovalSection) => void;
    vi.mocked(api.t3Requests)
      .mockImplementationOnce(() => new Promise((resolve) => { finishObsoleteRead = resolve; }))
      .mockResolvedValueOnce({ status: "ok", truncated: false, items: [freshCard] });

    const store = new InteractionStore(api);
    render(<OwnerRequests store={store} />);
    expect(api.t3Requests).toHaveBeenCalledTimes(1);

    // Go offline and immediately reconnect while the pre-disconnect read is still in flight
    act(() => {
      store.syncOnline(false);
      store.syncOnline(true);
    });
    expect(api.t3Requests).toHaveBeenCalledTimes(1);

    // As soon as the obsolete pre-disconnect read settles, a fresh read runs immediately without waiting for timers
    await act(async () => {
      finishObsoleteRead({ status: "ok", truncated: false, items: [staleCard] });
    });
    expect(api.t3Requests).toHaveBeenCalledTimes(2);
    expect(screen.queryByText("Stale card")).toBeNull();
    expect(screen.getByText("Fresh card")).toBeTruthy();
    expect(store.getSnapshot().loading).toBe(false);

    // Failed signIn during an in-flight read must not leave loading stuck true once the invalidated read settles
    let finishInFlightRead!: (val: ApprovalSection) => void;
    vi.mocked(api.t3Requests).mockImplementationOnce(
      () => new Promise((resolve) => { finishInFlightRead = resolve; }),
    );
    vi.mocked(api.signIn).mockRejectedValueOnce(new OwnerApiError("unauthorized", 401, true));

    act(() => {
      void store.read();
    });
    expect(store.getSnapshot().loading).toBe(true);

    let loginNotice: string | null = null;
    await act(async () => {
      loginNotice = await store.signIn("owner", "wrong-password");
    });
    expect(loginNotice).toBe("invalid_login");

    await act(async () => {
      finishInFlightRead({ status: "ok", truncated: false, items: [freshCard] });
    });
    expect(store.getSnapshot().loading).toBe(false);
  });
});

describe("D-05 & D-06: closed-drawer 768 KiB thread fetch deferral and LiveFeed tray-hide pause", () => {
  it("defers 768 KiB daemon_get_thread_page on cold start until the Chat drawer is opened", async () => {
    let streamChannel: { onmessage: ((msg: DaemonStreamMessage) => void) | null } | null = null;
    const nowIso = new Date().toISOString();
    const thread = {
      id: "thr-cold",
      title: "Deferred Thread",
      provider: "codex",
      model: "gpt-6.3-astra",
      created_at: nowIso,
      updated_at: nowIso,
      messages: [{ id: "m1", role: "assistant", content: "Loaded on open", created_at: nowIso }],
    };

    tauriMocks.invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      switch (cmd) {
        case "get_daemon_live_view":
          return {
            source: "live",
            fallback_reason: null,
            status: { pid: 99, interval_s: 60, updated_at: nowIso, snapshot_at: nowIso, level: "OK", meters: {} },
            pacing: null,
            providers: null,
            snapshot: null,
          };
        case "get_providers_pacing":
          return DEMO_PROVIDERS_PACING;
        case "daemon_list_thread_summaries": {
          const { messages: _messages, ...summaryRow } = thread;
          return {
            schema_version: 1,
            has_more: false,
            next_cursor: null,
            threads: [{ ...summaryRow, message_count: 1 }],
          };
        }
        case "daemon_list_delegates":
          return [];
        case "daemon_stream_events":
          streamChannel = args?.onEvent as { onmessage: ((msg: DaemonStreamMessage) => void) | null };
          return undefined;
        case "daemon_get_thread_page":
          return { thread, older_cursor: null, has_more: false };
        default:
          return null;
      }
    });

    render(<App />);
    await waitFor(() =>
      expect(tauriMocks.invoke).toHaveBeenCalledWith("daemon_list_thread_summaries", expect.anything()),
    );
    await waitFor(() => expect(streamChannel).not.toBeNull());

    // Even if a done delta arrives while the drawer is closed, no 768 KiB page is fetched
    await act(async () => {
      streamChannel?.onmessage?.({
        type: "batch",
        last_event_id: "ep1-1",
        eof: false,
        frames: [
          {
            id: "ep1-1",
            event: "message",
            data: JSON.stringify({
              type: "thread_message_delta",
              thread_id: thread.id,
              message_id: "m1",
              delta: "",
              done: true,
            }),
          },
        ],
      });
    });

    expect(tauriMocks.invoke.mock.calls.filter(([cmd]) => cmd === "daemon_get_thread_page")).toHaveLength(0);

    // Opening Chat immediately triggers the deferred page fetch
    fireEvent.click(screen.getByRole("tab", { name: "Chat" }));
    expect(await screen.findByText("Loaded on open", {}, { timeout: 4000 })).toBeTruthy();
    expect(tauriMocks.invoke.mock.calls.filter(([cmd]) => cmd === "daemon_get_thread_page")).toHaveLength(1);
  });

  it("loads thread history and refreshes completed replies when Workbench Chat is visible even if the Chat drawer stays closed", async () => {
    let streamChannel: { onmessage: ((msg: DaemonStreamMessage) => void) | null } | null = null;
    const nowIso = new Date().toISOString();
    let messages = [{ id: "m-wb-1", role: "assistant", content: "Workbench cold-start history", created_at: nowIso }];
    const baseThread = {
      id: "thr-wb",
      title: "Workbench Thread",
      provider: "codex",
      model: "gpt-6.3-astra",
      created_at: nowIso,
      updated_at: nowIso,
    };

    tauriMocks.invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      switch (cmd) {
        case "get_daemon_live_view":
          return {
            source: "live",
            fallback_reason: null,
            status: { pid: 99, interval_s: 60, updated_at: nowIso, snapshot_at: nowIso, level: "OK", meters: {} },
            pacing: null,
            providers: null,
            snapshot: null,
          };
        case "get_providers_pacing":
          return DEMO_PROVIDERS_PACING;
        case "daemon_list_thread_summaries":
          return {
            schema_version: 1,
            has_more: false,
            next_cursor: null,
            threads: [{ ...baseThread, message_count: messages.length }],
          };
        case "daemon_list_delegates":
          return [];
        case "daemon_stream_events":
          streamChannel = args?.onEvent as { onmessage: ((msg: DaemonStreamMessage) => void) | null };
          return undefined;
        case "daemon_get_thread_page":
          return { thread: { ...baseThread, messages }, older_cursor: null, has_more: false };
        default:
          return null;
      }
    });

    render(<App />);
    await waitFor(() =>
      expect(tauriMocks.invoke).toHaveBeenCalledWith("daemon_list_thread_summaries", expect.anything()),
    );
    await waitFor(() => expect(streamChannel).not.toBeNull());
    expect(tauriMocks.invoke.mock.calls.filter(([cmd]) => cmd === "daemon_get_thread_page")).toHaveLength(0);

    // Open System -> Settings (PanelWorkbench); default non-chat panel still defers thread page reads
    fireEvent.click(screen.getByRole("tab", { name: "System" }));
    const chatComposerBtn = await screen.findByRole("button", { name: "Chat composer" });
    expect(tauriMocks.invoke.mock.calls.filter(([cmd]) => cmd === "daemon_get_thread_page")).toHaveLength(0);

    // Selecting Workbench Chat loads the selected thread page without opening the main Chat drawer
    fireEvent.click(chatComposerBtn);
    expect(await screen.findByText("Workbench cold-start history", {}, { timeout: 4000 })).toBeTruthy();
    expect(tauriMocks.invoke.mock.calls.filter(([cmd]) => cmd === "daemon_get_thread_page")).toHaveLength(1);

    // A completed reply event while Workbench Chat is visible triggers an authoritative page refresh
    messages = [
      ...messages,
      { id: "m-wb-2", role: "assistant", content: "Workbench refreshed reply", created_at: nowIso },
    ];
    await act(async () => {
      streamChannel?.onmessage?.({
        type: "batch",
        last_event_id: "ep1-2",
        eof: false,
        frames: [
          {
            id: "ep1-2",
            event: "message",
            data: JSON.stringify({
              type: "thread_message_delta",
              thread_id: baseThread.id,
              message_id: "m-wb-2",
              delta: "",
              done: true,
            }),
          },
        ],
      });
    });
    expect(await screen.findByText("Workbench refreshed reply", {}, { timeout: 4000 })).toBeTruthy();
    expect(tauriMocks.invoke.mock.calls.filter(([cmd]) => cmd === "daemon_get_thread_page")).toHaveLength(2);
  });

  it("queues a fresh LiveFeed read when hidden and restored while a prior poll is still in flight", async () => {
    vi.useFakeTimers();
    let finishFirst!: (val: string) => void;
    const load = vi
      .fn<() => Promise<string>>()
      .mockImplementationOnce(() => new Promise((resolve) => { finishFirst = resolve; }))
      .mockResolvedValueOnce("fresh-after-tray");

    render(
      <LiveFeed
        source="Refill status"
        load={load}
        pollMs={5_000}
        render={(data) => <span data-testid="tray-feed">{data ?? "loading"}</span>}
      />,
    );

    expect(load).toHaveBeenCalledTimes(1);
    setHidden(true);
    setHidden(false);
    // Still 1 while first request is in flight, then immediately re-reads once first settles
    expect(load).toHaveBeenCalledTimes(1);

    await act(async () => {
      finishFirst("stale-pre-hide");
    });
    expect(load).toHaveBeenCalledTimes(2);
    expect(screen.getByTestId("tray-feed").textContent).toBe("fresh-after-tray");
  });
});
