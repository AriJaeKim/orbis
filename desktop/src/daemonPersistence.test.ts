import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const tauriMocks = vi.hoisted(() => ({
  isTauri: vi.fn<() => boolean>(() => false),
  invoke: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: tauriMocks.isTauri,
  invoke: tauriMocks.invoke,
}));

import { api, OFFLINE } from "./api";
import { probeBrowserDaemon, resetBrowserDaemonProbeCache } from "./browserDaemonTransport";
import type { SavedProviderPayload } from "./components/add-provider";
import type { CreatedProjectPayload } from "./components/project-create";
import {
  getDaemonBalance,
  listDaemonProjects,
  listDaemonProviders,
  priorityFromDaemon,
  priorityToDaemon,
  projectToDaemon,
  providerToDaemon,
  putDaemonBalancePolicy,
  saveDaemonProject,
  saveDaemonProvider,
} from "./daemonPersistence";
import { V1_ROUTES } from "./generated/v1-client";
import { saveErrorText } from "./format";
import { browserSetPacingMode, parsePacingModes, withPersistedModes } from "./pacingPersistence";
import { changePacing } from "./providersPacing";
import { DEMO_PROVIDERS_PACING } from "./demo";

const project: CreatedProjectPayload = { id: "proj-1", name: "Launch", goal: "Ship it", priority: "p1", orchestrator: "auto" };
const provider: SavedProviderPayload = {
  providerId: "my-lm",
  name: "My LM",
  category: "custom",
  hosts: ["https://lm.example.test/v1", "https://backup.example.test/v1"],
  apiKeyEnvRef: "MY_LM_KEY",
  hasMaskedApiKey: true,
  defaultModel: "m-1",
  maxConcurrentSlots: 2,
  healthEndpoint: "/health",
  capabilityReport: null,
};

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json" } });
}

describe("daemon payload mapping", () => {
  it("maps a Desktop project to the /v1/projects body with a numeric priority", () => {
    expect(projectToDaemon(project)).toEqual({ id: "proj-1", name: "Launch", goal: "Ship it", priority: 1, orchestrator: "auto" });
    expect(priorityToDaemon("p0")).toBe(0);
    expect(priorityFromDaemon(7)).toBe("p7");
    expect(priorityFromDaemon(55)).toBe("p2");
    expect(priorityFromDaemon("high")).toBe("p2");
  });

  it("maps a provider to /v1/providers/custom without ever sending a key value", () => {
    const body = providerToDaemon(provider);
    expect(body).toEqual({
      id: "my-lm",
      display_name: "My LM",
      kind: "openai_compatible",
      base_url: "https://lm.example.test/v1",
      api_key_env: "MY_LM_KEY",
      default_model: "m-1",
    });
    expect(JSON.stringify(body)).not.toMatch(/masked|secret|sk-/i);
    expect(providerToDaemon({ ...provider, apiKeyEnvRef: null, defaultModel: "" })).not.toHaveProperty("api_key_env");
    expect(providerToDaemon({ ...provider, apiKeyEnvRef: null, defaultModel: "" })).not.toHaveProperty("default_model");
  });

  it("keeps only valid persisted pacing modes and overlays them on the registry rows", () => {
    expect(parsePacingModes({ a: "hold", b: "turbo", c: "catch_up", d: "auto", e: "slow" })).toEqual({ a: "hold", c: "catch_up", d: "auto", e: "slow" });
    expect(parsePacingModes(null)).toEqual({});
    const single = { ...DEMO_PROVIDERS_PACING, pacing: [
      { ...DEMO_PROVIDERS_PACING.pacing[0], provider_id: "anthropic" },
    ] };
    expect(withPersistedModes(single, { anthropic: "auto", claude: "hold" }).pacing[0].mode).toBe("hold");
    const view = withPersistedModes(DEMO_PROVIDERS_PACING, { "local-lm": "burn" });
    expect(view.overrides_persisted).toBe(true);
    expect(view.pacing.find((r) => r.provider_id === "local-lm")).toMatchObject({ mode: "burn", session_override: true });
    expect(view.pacing.find((r) => r.provider_id === "minimax")).toMatchObject({ mode: "normal", session_override: false });
  });
});

describe("Desktop saves through the Tauri host (native daemon commands)", () => {
  beforeEach(() => {
    tauriMocks.isTauri.mockReturnValue(true);
    tauriMocks.invoke.mockReset();
  });

  it("saves a project via daemon_save_project and returns the daemon record", async () => {
    tauriMocks.invoke.mockResolvedValueOnce({ project: { id: "proj-1", name: "Launch", goal: "Ship it", priority: 1, orchestrator: "codex" } });
    const saved = await saveDaemonProject(project);
    expect(tauriMocks.invoke).toHaveBeenCalledWith("daemon_save_project", {
      payload: { id: "proj-1", name: "Launch", goal: "Ship it", priority: 1, orchestrator: "auto" },
    });
    expect(saved).toEqual({ id: "proj-1", name: "Launch", goal: "Ship it", priority: "p1", orchestrator: "codex" });
  });

  it("rejects with the real daemon error instead of succeeding locally", async () => {
    tauriMocks.invoke.mockRejectedValueOnce({ code: "daemon_rejected", daemon_code: "duplicate_project", message: "A project with that id already exists." });
    await expect(saveDaemonProject(project)).rejects.toMatchObject({ daemon_code: "duplicate_project" });
  });

  it("rehydrates projects and providers from the daemon after a restart", async () => {
    tauriMocks.invoke
      .mockResolvedValueOnce({ projects: [{ id: "a", name: "A", priority: 3 }, { id: "", name: "bad" }, "junk"], roots: [] })
      .mockResolvedValueOnce({
        providers: [{ id: "my-lm", display_name: "My LM", kind: "openai_compatible", base_url: "https://lm.example.test/v1", api_key_env: "MY_LM_KEY", default_model: "m-1" }],
      });
    expect(await listDaemonProjects()).toEqual([{ id: "a", name: "A", goal: "", priority: "p3", orchestrator: "auto" }]);
    const providers = await listDaemonProviders();
    expect(tauriMocks.invoke).toHaveBeenNthCalledWith(1, "daemon_list_projects");
    expect(tauriMocks.invoke).toHaveBeenNthCalledWith(2, "daemon_list_custom_providers");
    expect(providers).toHaveLength(1);
    expect(providers[0]).toMatchObject({ providerId: "my-lm", name: "My LM", hosts: ["https://lm.example.test/v1"], apiKeyEnvRef: "MY_LM_KEY", hasMaskedApiKey: false, defaultModel: "m-1" });
  });

  it("keeps Desktop-only extras on a saved provider and never claims a stored key", async () => {
    tauriMocks.invoke.mockResolvedValueOnce({
      created: true,
      provider: { id: "my-lm", display_name: "My LM", base_url: "https://lm.example.test/v1", api_key_env: "MY_LM_KEY", default_model: "m-1" },
    });
    const saved = await saveDaemonProvider(provider);
    expect(tauriMocks.invoke).toHaveBeenCalledWith("daemon_save_custom_provider", { payload: providerToDaemon(provider) });
    expect(saved).toMatchObject({ providerId: "my-lm", maxConcurrentSlots: 2, healthEndpoint: "/health" });
  });

  it("writes pacing through the native command and reads the daemon-persisted view back", async () => {
    const view = withPersistedModes(DEMO_PROVIDERS_PACING, { anthropic: "hold" });
    tauriMocks.invoke.mockResolvedValueOnce(view);
    const result = await api.setPacingMode("anthropic", "hold");
    expect(tauriMocks.invoke).toHaveBeenCalledWith("set_provider_pacing_mode", { providerId: "anthropic", mode: "hold" });
    expect(result.overrides_persisted).toBe(true);
  });

  it("exposes the canonical balance policy routes as native commands", async () => {
    tauriMocks.invoke.mockResolvedValueOnce({ policy: { mode: "auto" }, nodes: [] }).mockResolvedValueOnce({ policy: { mode: "manual" } });
    await getDaemonBalance();
    await putDaemonBalancePolicy({ mode: "manual" });
    expect(tauriMocks.invoke).toHaveBeenNthCalledWith(1, "daemon_get_balance");
    expect(tauriMocks.invoke).toHaveBeenNthCalledWith(2, "daemon_put_balance_policy", { payload: { mode: "manual" } });
  });

  it("rejects a malformed host reply instead of inventing data", async () => {
    tauriMocks.invoke.mockResolvedValueOnce("ok");
    await expect(listDaemonProjects()).rejects.toMatchObject({ code: "malformed_response" });
  });
});

describe("Desktop saves through a daemon-hosted page", () => {
  const fetchMock = vi.fn<typeof fetch>();

  async function activate() {
    fetchMock.mockResolvedValueOnce(jsonResponse({ schema_version: 1, ok: true, service: "fw-daemon" }));
    expect(await probeBrowserDaemon()).toBe(true);
    fetchMock.mockClear();
  }

  beforeEach(() => {
    resetBrowserDaemonProbeCache();
    tauriMocks.isTauri.mockReturnValue(false);
    tauriMocks.invoke.mockReset();
    fetchMock.mockReset();
    vi.stubGlobal("window", { location: { protocol: "http:" } });
    vi.stubGlobal("fetch", fetchMock);
  });

  afterEach(() => {
    resetBrowserDaemonProbeCache();
    vi.unstubAllGlobals();
  });

  it("is offline (no silent local success) when neither the window nor a daemon is present", async () => {
    await expect(saveDaemonProject(project)).rejects.toEqual(OFFLINE);
    await expect(listDaemonProviders()).rejects.toEqual(OFFLINE);
  });

  it("POSTs an unstamped /v1/projects reply and GETs the list back", async () => {
    await activate();
    fetchMock
      .mockResolvedValueOnce(jsonResponse({ project: { id: "proj-1", name: "Launch", goal: "Ship it", priority: 1, orchestrator: "auto" } }, 201))
      .mockResolvedValueOnce(jsonResponse({ projects: [{ id: "proj-1", name: "Launch", goal: "Ship it", priority: 1, orchestrator: "auto" }], roots: [] }));
    await saveDaemonProject(project);
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe("/v1/projects");
    expect(init?.method).toBe("POST");
    expect(JSON.parse(String(init?.body))).toEqual({ id: "proj-1", name: "Launch", goal: "Ship it", priority: 1, orchestrator: "auto" });
    expect(await listDaemonProjects()).toEqual([project]);
    expect(fetchMock.mock.calls[1][0]).toBe("/v1/projects");
    expect(tauriMocks.invoke).not.toHaveBeenCalled();
  });

  it("POSTs a custom provider and reads it back with the schema-stamped reply", async () => {
    await activate();
    const record = { id: "my-lm", display_name: "My LM", kind: "openai_compatible", base_url: "https://lm.example.test/v1", api_key_env: "MY_LM_KEY", default_model: "m-1" };
    fetchMock
      .mockResolvedValueOnce(jsonResponse({ schema_version: 1, created: true, provider: record }))
      .mockResolvedValueOnce(jsonResponse({ schema_version: 1, providers: [record], count: 1 }));
    expect(await saveDaemonProvider(provider)).toMatchObject({ providerId: "my-lm" });
    expect(fetchMock.mock.calls[0][0]).toBe("/v1/providers/custom");
    expect(JSON.parse(String(fetchMock.mock.calls[0][1]?.body))).toEqual(providerToDaemon(provider));
    expect((await listDaemonProviders())[0]).toMatchObject({ providerId: "my-lm", apiKeyEnvRef: "MY_LM_KEY" });
  });

  it("surfaces the daemon's rejection code so the dialog can show why a save failed", async () => {
    await activate();
    fetchMock.mockResolvedValueOnce(jsonResponse({ schema_version: 1, error: { code: "duplicate_project" } }, 409));
    const failure = await saveDaemonProject(project).catch((e: unknown) => e);
    expect(failure).toMatchObject({ code: "http_error", daemon_code: "duplicate_project" });
    expect(saveErrorText(failure)).toBe("The Fleet Watch daemon reported HTTP 409. (duplicate_project)");
  });

  it("writes pacing to /v1/providers/pacing-mode, then re-reads the shared state", async () => {
    await activate();
    const registryReply = {
      schema_version: 1,
      providers: {
        anthropic: {
          id: "anthropic", schema_version: 1, enabled: true, display_name: "Anthropic", auth_mode: "subscription", protocol: "anthropic",
          base_url: null, api_key_env: null, api_key_present: false, unmetered: false, models: ["m"], burn_mode: false,
          burn_model_policy: "highest", caps: { weekly_pct: 90, five_hour_pct: 80, monthly_usd: null },
        },
      },
    };
    fetchMock
      .mockResolvedValueOnce(jsonResponse({ provider_pacing_modes: { anthropic: "hold" } }))
      .mockResolvedValueOnce(jsonResponse(registryReply))
      .mockResolvedValueOnce(jsonResponse({ schema_version: 1, status: { provider_pacing_modes: { anthropic: "hold" } } }));
    const view = await api.setPacingMode("anthropic", "hold");
    const [url, init] = fetchMock.mock.calls[0];
    expect(url).toBe("/v1/providers/pacing-mode");
    expect(init?.method).toBe("POST");
    expect(JSON.parse(String(init?.body))).toEqual({ provider_id: "anthropic", mode: "hold" });
    expect(view.overrides_persisted).toBe(true);
    expect(view.pacing[0]).toMatchObject({ provider_id: "anthropic", configured_mode: "normal", mode: "hold", session_override: true });
    expect(fetchMock.mock.calls[2][0]).toBe("/v1/status");
  });

  it("confirms an effective alias hold and never infers a saved mode from a registry default", async () => {
    await activate();
    const provider = DEMO_PROVIDERS_PACING.registry.providers.anthropic;
    const registry = { schema_version: 1, providers: { anthropic: provider } };
    const writeThenRead = (mode: string, modes: Record<string, string>) => {
      fetchMock
        .mockResolvedValueOnce(jsonResponse({ provider_pacing_modes: { anthropic: mode } }))
        .mockResolvedValueOnce(jsonResponse(registry))
        .mockResolvedValueOnce(jsonResponse({ schema_version: 1, status: { provider_pacing_modes: modes } }));
    };
    writeThenRead("hold", { claude: "hold" });
    const view = await api.setPacingMode("anthropic", "hold");
    expect(view.pacing[0]).toMatchObject({ provider_id: "anthropic", mode: "hold" });
    writeThenRead("normal", { anthropic: "normal", claude: "hold" });
    await expect(api.setPacingMode("anthropic", "normal")).rejects.toMatchObject({ code: "pacing_unconfirmed" });
    writeThenRead("normal", {});
    await expect(api.setPacingMode("anthropic", "normal")).rejects.toMatchObject({ code: "pacing_unconfirmed" });
  });

  it("only treats browser endpoint_unavailable as a definite refusal on HTTP 503", async () => {
    await activate();
    const body = { error: { code: "endpoint_unavailable" } };
    fetchMock.mockResolvedValueOnce(jsonResponse(body, 503)).mockResolvedValueOnce(jsonResponse(body, 500));
    const refused = await changePacing(null, "anthropic", "hold", false);
    expect(fetchMock).toHaveBeenCalledWith(V1_ROUTES.postProvidersPacingMode, expect.objectContaining({ method: "POST" }));
    expect(refused.actionError).toBe("Pacing not changed. The Fleet Watch daemon reported HTTP 503. (endpoint_unavailable)");
    const uncertain = await changePacing(null, "anthropic", "hold", false);
    expect(uncertain.actionError).toBe("The pacing change is unconfirmed. Refresh to check the active mode.");
    expect(fetchMock).toHaveBeenCalledTimes(2);
    expect(tauriMocks.invoke).not.toHaveBeenCalled();
  });

  it("does not pretend a pacing change stuck when the daemon refuses it", async () => {
    await activate();
    fetchMock.mockResolvedValueOnce(jsonResponse({ schema_version: 1, error: { code: "unknown_provider" } }, 404));
    await expect(browserSetPacingMode("ghost", "burn")).rejects.toMatchObject({ daemon_code: "unknown_provider" });
    fetchMock.mockResolvedValueOnce(jsonResponse({ schema_version: 1, error: { code: "config_write_failed" } }, 500));
    await expect(api.setPacingMode("ghost", "burn")).rejects.toMatchObject({ daemon_code: "config_write_failed" });
  });

  it("sends the balance policy with PUT to the canonical route", async () => {
    await activate();
    fetchMock.mockResolvedValueOnce(jsonResponse({ policy: { mode: "manual" } }));
    await putDaemonBalancePolicy({ mode: "manual" });
    expect(fetchMock.mock.calls[0][0]).toBe("/v1/delegation/balance/policy");
    expect(fetchMock.mock.calls[0][1]?.method).toBe("PUT");
  });
});
