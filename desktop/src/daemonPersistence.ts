// Durable Desktop state through the real fw-daemon endpoints (the same ones Web uses), so a save survives a restart and
// shows up on every surface:
//   projects          POST/GET /v1/projects
//   custom providers  POST/GET /v1/providers/custom
//   (pacing modes live in pacingPersistence.ts / the native set_provider_pacing_mode command)
//   balance policy    GET /v1/delegation/balance, PUT /v1/delegation/balance/policy
// Inside the Tauri window the credential stays in the native host (`invoke`); a browser-hosted page uses the
// same-origin cookie transport. Real daemon errors are thrown, never swallowed into window-local state.

import { invoke } from "@tauri-apps/api/core";
import { isLiveTauri, OFFLINE } from "./api";
import { browserDaemonFetchJson, isBrowserDaemonActive } from "./browserDaemonTransport";
import type { SavedProviderPayload } from "./components/add-provider";
import type { CreatedProjectPayload } from "./components/project-create";
import type { TechnicalPriorityCode } from "./releaseUx";

export const ROUTE_PROJECTS = "/v1/projects";
export const ROUTE_CUSTOM_PROVIDERS = "/v1/providers/custom";
export const ROUTE_BALANCE = "/v1/delegation/balance";
export const ROUTE_BALANCE_POLICY = "/v1/delegation/balance/policy";

type Json = Record<string, unknown>;

const isObj = (v: unknown): v is Json => typeof v === "object" && v !== null && !Array.isArray(v);
const str = (v: unknown): string | null => (typeof v === "string" && v.length > 0 ? v : null);

// ---------------------------------------------------------------------------------------------- transport

/** Tauri `invoke` in the window, the same-origin cookie transport in a daemon-hosted page, else offline. */
async function daemonCall(
  command: string,
  args: Json | undefined,
  browser: () => Promise<Json>,
): Promise<Json> {
  let reply: unknown;
  if (isLiveTauri()) {
    reply = args === undefined ? await invoke<unknown>(command) : await invoke<unknown>(command, args);
  } else if (isBrowserDaemonActive()) {
    reply = await browser();
  } else {
    throw OFFLINE;
  }
  if (!isObj(reply)) throw { code: "malformed_response", message: "The Fleet Watch daemon returned unreadable data." };
  return reply;
}

const browserJson = (method: "GET" | "POST" | "PUT", path: string, body?: unknown, requireSchemaVersion = false) =>
  browserDaemonFetchJson({ method, path, ...(body !== undefined ? { body } : {}), requireSchemaVersion });

// ---------------------------------------------------------------------------------------------- projects

/** `p0`..`p9` <-> the daemon's numeric project `priority`. */
export function priorityToDaemon(code: TechnicalPriorityCode): number {
  return Number(code.slice(1));
}

export function priorityFromDaemon(value: unknown): TechnicalPriorityCode {
  return typeof value === "number" && Number.isInteger(value) && value >= 0 && value <= 9
    ? (`p${value}` as TechnicalPriorityCode)
    : "p2";
}

/** The `POST /v1/projects` body for a Desktop "New Project" payload. */
export function projectToDaemon(project: CreatedProjectPayload): Json {
  return {
    id: project.id,
    name: project.name,
    goal: project.goal,
    priority: priorityToDaemon(project.priority),
    orchestrator: project.orchestrator,
    ...(project.workspace ? { workspace: project.workspace } : {}),
  };
}

export function projectFromDaemon(value: unknown): CreatedProjectPayload | null {
  if (!isObj(value)) return null;
  const id = str(value.id);
  const name = str(value.name);
  const threadId = str(value.orchestrator_thread_id) ?? str(value.mainThreadId);
  if (id === null || name === null) return null;
  return {
    id,
    name,
    ...(threadId ? { orchestratorThreadId: threadId } : {}),
    goal: typeof value.goal === "string" ? value.goal : "",
    priority: priorityFromDaemon(value.priority),
    orchestrator: str(value.orchestrator) ?? "auto",
    ...(str(value.workspace) ? { workspace: str(value.workspace) as string } : {}),
  };
}

export async function saveDaemonProject(project: CreatedProjectPayload): Promise<CreatedProjectPayload> {
  const body = projectToDaemon(project);
  const reply = await daemonCall("daemon_save_project", { payload: body }, () => browserJson("POST", ROUTE_PROJECTS, body));
  return projectFromDaemon(reply.project) ?? project;
}

/** Projects the daemon holds, newest first as the daemon orders them. */
export async function listDaemonProjects(): Promise<CreatedProjectPayload[]> {
  const reply = await daemonCall("daemon_list_projects", undefined, () => browserJson("GET", ROUTE_PROJECTS));
  const rows = Array.isArray(reply.projects) ? reply.projects : [];
  return rows.map(projectFromDaemon).filter((p): p is CreatedProjectPayload => p !== null);
}

/** Workspace folders the daemon allows a project to work in (`roots` in the daemon project list). */
export async function listDaemonProjectRoots(): Promise<string[]> {
  const reply = await daemonCall("daemon_list_projects", undefined, () => browserJson("GET", ROUTE_PROJECTS));
  if (!Array.isArray(reply.roots)) throw new Error("Invalid project folders reply");
  return reply.roots.filter((root): root is string => typeof root === "string" && root.length > 0);
}

// ---------------------------------------------------------------------------------------------- custom providers

/** The `POST /v1/providers/custom` body. A key value is never sent: only the env-var NAME, never a typed key. */
export function providerToDaemon(provider: SavedProviderPayload): Json {
  return {
    id: provider.providerId,
    display_name: provider.name,
    kind: "openai_compatible",
    base_url: provider.hosts[0] ?? "",
    ...(provider.apiKeyEnvRef ? { api_key_env: provider.apiKeyEnvRef } : {}),
    ...(provider.defaultModel ? { default_model: provider.defaultModel } : {}),
  };
}

export function providerFromDaemon(value: unknown, fallback?: SavedProviderPayload): SavedProviderPayload | null {
  if (!isObj(value)) return null;
  const providerId = str(value.id);
  if (providerId === null) return null;
  const baseUrl = str(value.base_url);
  return {
    providerId,
    name: str(value.display_name) ?? providerId,
    category: fallback?.category ?? "custom",
    hosts: baseUrl ? [baseUrl] : [],
    apiKeyEnvRef: str(value.api_key_env),
    hasMaskedApiKey: false,
    defaultModel: str(value.default_model) ?? "",
    maxConcurrentSlots: fallback?.maxConcurrentSlots ?? 4,
    healthEndpoint: fallback?.healthEndpoint ?? null,
    capabilityReport: fallback?.capabilityReport ?? null,
  };
}

export async function saveDaemonProvider(provider: SavedProviderPayload): Promise<SavedProviderPayload> {
  const body = providerToDaemon(provider);
  const reply = await daemonCall("daemon_save_custom_provider", { payload: body }, () =>
    browserJson("POST", ROUTE_CUSTOM_PROVIDERS, body, true),
  );
  const saved = providerFromDaemon(reply.provider, provider);
  // Keep the local-only extras (slots, health, capability report) the daemon record does not carry.
  return saved ? { ...provider, ...saved, hasMaskedApiKey: provider.hasMaskedApiKey } : provider;
}

export async function listDaemonProviders(): Promise<SavedProviderPayload[]> {
  const reply = await daemonCall("daemon_list_custom_providers", undefined, () =>
    browserJson("GET", ROUTE_CUSTOM_PROVIDERS, undefined, true),
  );
  const rows = Array.isArray(reply.providers) ? reply.providers : [];
  return rows.map((r) => providerFromDaemon(r)).filter((p): p is SavedProviderPayload => p !== null);
}

// ---------------------------------------------------------------------------------------------- balance policy

/** `GET /v1/delegation/balance` -> `{ policy, nodes }`, the one canonical delegation balance state. */
export async function getDaemonBalance(): Promise<Json> {
  return daemonCall("daemon_get_balance", undefined, () => browserJson("GET", ROUTE_BALANCE));
}

/** `PUT /v1/delegation/balance/policy`: the single write path Web and Desktop share. */
export async function putDaemonBalancePolicy(policy: Json): Promise<Json> {
  return daemonCall("daemon_put_balance_policy", { payload: policy }, () => browserJson("PUT", ROUTE_BALANCE_POLICY, policy));
}
