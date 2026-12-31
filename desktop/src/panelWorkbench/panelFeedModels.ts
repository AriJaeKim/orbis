import type { ConnectProviderId, ConnectProviderObservations } from "../components/provider-connect/providerConnectPanelModel";
import type { RagDirectorySummaryInput, RagDocumentInput } from "../components/rag-directory/ragDirectoryModel";
import type { RagServerSnapshot } from "../components/rag-visualizer/ragVisualizerTypes";
import { isValidHostAuthReceipt, TEAM_ROLES, type HostAuthReceipt, type TeammateRecord } from "../components/cloud-hud/cloudHudState";
import { isSafeHttpUrl, type BookmarkItemView, type QueueItemStatus, type QueueItemView } from "../queueBookmarksModel";
import type { TechnicalPriorityCode } from "../releaseUx";

type Json = Record<string, unknown>;

export function object(value: unknown): Json {
  return typeof value === "object" && value !== null && !Array.isArray(value) ? value as Json : {};
}
export const count = (value: unknown) => typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? value : null;
export const text = (value: unknown) => typeof value === "string" && value.trim() ? value : null;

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

// ---- Work queue (/v1/backlog) ----

function queueStatus(status: unknown): QueueItemStatus | null {
  if (status === "todo" || status === "in_progress" || status === "blocked" || status === "done") return status;
  if (status === "in_review") return "needs_review";
  if (status === "orphan_no_pr" || status === "pr_closed_unmerged" || status === "worktree_missing") return "blocked";
  return null;
}

function queueClaim(item: Json): Pick<QueueItemView, "claim"> {
  const host = text(item.claim_owner_host);
  if (!host) return {};
  const expires = Date.parse(String(item.claim_expires_at));
  return { claim: {
    host, worker: text(item.claim_worker_id),
    expiresAtEpochS: Number.isFinite(expires) ? Math.floor(expires / 1000) : null,
  } };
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
      ...queueClaim(item),
    }];
  });
}

export function bookmarkList(raw: Json): BookmarkItemView[] {
  if (raw.ok !== true || !Array.isArray(raw.bookmarks)) throw new Error("Bookmarks unavailable");
  return raw.bookmarks.map((row) => {
    const b = object(row);
    if (typeof b.id !== "string" || !b.id || typeof b.title !== "string" || typeof b.track !== "string"
      || typeof b.summary !== "string" || typeof b.url !== "string" || !isSafeHttpUrl(b.url)
      || !Array.isArray(b.tags) || !b.tags.every((tag) => typeof tag === "string")
      || (b.verdict !== "build" && b.verdict !== "bookmark")
      || (b.savedAtEpochS !== undefined && count(b.savedAtEpochS) === null)) throw new Error("Invalid bookmark");
    return { id: b.id, title: b.title, url: b.url, track: b.track, verdict: b.verdict,
      summary: b.summary, tags: b.tags, savedAtEpochS: count(b.savedAtEpochS) ?? undefined };
  });
}

export function teammate(value: unknown): TeammateRecord {
  const raw = object(value);
  const role = TEAM_ROLES.find((role) => role === raw.role);
  if (!role || typeof raw.id !== "string" || typeof raw.name !== "string" || typeof raw.handle !== "string"
    || typeof raw.lastSeenLabel !== "string" || raw.syncStatus !== "host_effective" || raw.presence !== "unknown") {
    throw new Error("Invalid teammate");
  }
  return { id: raw.id, role, name: raw.name, handle: raw.handle, lastSeenLabel: raw.lastSeenLabel,
    syncStatus: raw.syncStatus, presence: raw.presence };
}

export function receipt(raw: Json) {
  const value = raw.receipt as HostAuthReceipt | undefined;
  if (!isValidHostAuthReceipt(value)) throw new Error("Team authentication unavailable");
  return value;
}
