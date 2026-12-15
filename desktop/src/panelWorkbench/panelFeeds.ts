import { V1_CLIENT, V1_ROUTES } from "../generated/v1-client";
import { invoke } from "@tauri-apps/api/core";
import { isLiveTauri } from "../api";
import { browserDaemonFetchJson, shouldUseBrowserDaemonTransport } from "../browserDaemonTransport";
import type { ContextWindowConfig, AutoClearPolicy } from "../components/operator-controls/contextWindowState";
import type { ConnectProviderId, ConnectProviderObservations } from "../components/provider-connect/providerConnectPanelModel";
import type { RagDirectorySummaryInput, RagDocumentInput } from "../components/rag-directory/ragDirectoryModel";
import type { RagServerSnapshot } from "../components/rag-visualizer/ragVisualizerTypes";
import type { QueueItemStatus, QueueItemView } from "../queueBookmarksModel";
import type { TechnicalPriorityCode } from "../releaseUx";

/// Daemon feeds for the Panels and Schedules views. Every read is a real `/v1/*` request: the Tauri shell sends
/// it through the allowlisted `daemon_panel_request` command, and a browser-hosted shell uses the same-origin
/// cookie transport. Mappers fail closed: a reply that does not match the expected shape throws, so the panel
/// shows its unavailable state instead of invented values.

type Json = Record<string, unknown>;
type Method = "GET" | "POST";

/// Replies from these routes do not stamp `schema_version`.
const UNSTAMPED = new Set(["/v1/rag/contents", V1_ROUTES.getBacklog]);

export async function apiJson(method: Method, route: string, body?: Json): Promise<Json> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserDaemonFetchJson({ method, path: route, body, requireSchemaVersion: !UNSTAMPED.has(route) });
  }
  return invoke<Json>("daemon_panel_request", { request: body === undefined ? { method, route } : { method, route, body } });
}

function object(value: unknown): Json {
  return typeof value === "object" && value !== null && !Array.isArray(value) ? value as Json : {};
}
const count = (value: unknown) => typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? value : null;
const text = (value: unknown) => typeof value === "string" && value.trim() ? value : null;

// ---- RAG index (/v1/rag/contents) ----

export interface RagFeed {
  documents: RagDocumentInput[] | null;
  summary: RagDirectorySummaryInput | null;
  snapshot: RagServerSnapshot;
  truncated: boolean;
}

export function mapRagContents(reply: unknown): RagFeed {
  const raw = object(reply);
  if (typeof raw.available !== "boolean") throw new Error("Invalid RAG contents");
  const updatedAt = text(raw.updated_at);
  const snapshot: RagServerSnapshot = {
    status: raw.available ? "online" : "offline",
    endpoint: null,
    port: null,
    backend: text(raw.backend),
    indexedDocs: count(raw.total_files),
    indexedChunks: count(raw.total_chunks),
    corpusUpdatedAt: updatedAt,
    lastQueryMs: null,
    hitRate: null,
    recentQueries: null,
  };
  if (!raw.available || !Array.isArray(raw.files)) return { documents: null, summary: null, snapshot, truncated: false };
  const documents = raw.files.flatMap((value): RagDocumentInput[] => {
    const file = object(value);
    const path = text(file.path);
    if (!path) return [];
    return [{ path, chunkCount: count(file.chunks), language: text(file.language), lastIndexedAt: updatedAt, status: "ready" }];
  });
  const summary: RagDirectorySummaryInput = {
    totalDocs: count(raw.total_files),
    totalChunks: count(raw.total_chunks),
    indexStatus: "ready",
    lastIndexedAt: updatedAt,
  };
  return { documents, summary, snapshot, truncated: raw.files_truncated === true };
}

export const loadRagFeed = async () => mapRagContents(await apiJson("GET", "/v1/rag/contents"));

// ---- Provider sign-in status (/v1/providers/auth) ----

const AUTH_STATUS: Record<string, string> = {
  connected: "connected",
  auth_required: "needs_sign_in",
  offline: "offline",
  not_installed: "offline",
};
const AUTH_IDS: readonly ConnectProviderId[] = ["claude", "codex", "codex_api", "gemini", "bonsai", "ollama"];

export interface ProviderAuthFeed { observations: ConnectProviderObservations; checkedAtMs: number }

export function mapProviderAuth(reply: unknown, checkedAtMs: number): ProviderAuthFeed {
  const root = object(reply);
  const providers = object(root.providers);
  if (!Object.keys(providers).length) throw new Error("Invalid provider auth reply");
  const checkedAt = new Date(checkedAtMs).toISOString();
  const observations: ConnectProviderObservations = {};
  for (const id of AUTH_IDS) {
    const entry = providers[id] ?? (id === "gemini" ? root.gemini : undefined);
    const status = AUTH_STATUS[String(object(entry).status)];
    if (status) observations[id] = { status, checkedAt };
  }
  return { observations, checkedAtMs };
}

export const loadProviderAuth = async () => mapProviderAuth(await V1_CLIENT.getProvidersAuth(apiJson), Date.now());

// ---- Context policy (/v1/context-policy) ----

function clearPolicy(trigger: unknown): AutoClearPolicy | null {
  if (trigger === "after_task_handoff" || trigger === "at_95_full" || trigger === "manual_only") return trigger;
  return object(trigger).after_idle_minutes === 30 ? "after_30m_idle" : null;
}

export function mapContextPolicy(reply: unknown): ContextWindowConfig {
  const policy = object(object(reply).context_policy);
  const pct = policy.auto_compact_threshold_pct;
  const window = policy.context_window_k_tokens;
  const autoClearPolicy = clearPolicy(policy.auto_clear_trigger);
  if (typeof policy.auto_compact_enabled !== "boolean" || typeof policy.auto_clear_enabled !== "boolean" ||
      typeof pct !== "number" || !autoClearPolicy || (window !== null && count(window) === null)) {
    throw new Error("Invalid context policy");
  }
  return {
    autoCompactEnabled: policy.auto_compact_enabled,
    autoCompactThresholdPct: pct,
    autoClearEnabled: policy.auto_clear_enabled,
    autoClearPolicy,
    contextWindowMode: window === null ? "auto" : "custom",
    contextWindowK: window === null ? 200 : window as number,
  };
}

export const loadContextPolicy = async () => mapContextPolicy(await apiJson("GET", "/v1/context-policy"));

// ---- Work queue (/v1/backlog) ----

function queueStatus(status: unknown): QueueItemStatus | null {
  if (status === "todo" || status === "in_progress" || status === "blocked" || status === "done") return status;
  if (status === "in_review") return "needs_review";
  if (status === "orphan_no_pr" || status === "pr_closed_unmerged" || status === "worktree_missing") return "blocked";
  return null;
}

export function mapBacklog(reply: unknown): QueueItemView[] {
  const { items } = object(reply);
  if (!Array.isArray(items)) throw new Error("Invalid backlog reply");
  return items.flatMap((value): QueueItemView[] => {
    const item = object(value);
    const id = item.id === undefined || item.id === null ? null : String(item.id);
    const title = text(item.title);
    const priority = /^P[0-3]$/.test(String(item.priority)) ? String(item.priority).toLowerCase() as TechnicalPriorityCode : null;
    const status = queueStatus(item.status);
    if (!id || !title || !priority || !status) return [];
    const updated = Date.parse(String(item.updated_at));
    return [{
      id, title, priority,
      track: text(item.repo) ?? "unassigned",
      status,
      prNumber: count(item.pr_number),
      updatedAtEpochS: Number.isFinite(updated) ? Math.floor(updated / 1000) : null,
    }];
  });
}

export const loadBacklog = async () => mapBacklog(await V1_CLIENT.getBacklog(apiJson));
