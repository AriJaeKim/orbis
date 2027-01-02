// Typed client and input validators for project-scoped memory routes.
// Uses `apiJson` so Tauri routes through `daemon_panel_request` and browser mode uses same-origin cookies.

import { V1_CLIENT } from "./generated/v1-client";
import { isRecord } from "./lib/guardsAndStorage";
import { apiJson } from "./panelWorkbench/panelFeeds";

export const PROJECT_MEMORY_CATEGORIES = [
  "architecture",
  "build",
  "deploy",
  "convention",
  "gotcha",
  "lesson",
] as const;

export type ProjectMemoryCategory = (typeof PROJECT_MEMORY_CATEGORIES)[number];

export const DEFAULT_PROJECT_MEMORY_CATEGORY: ProjectMemoryCategory = "convention";
export const MAX_PROJECT_MEMORY_KEY_BYTES = 128;
export const MAX_PROJECT_MEMORY_CONTENT_BYTES = 4096;

export interface ProjectMemoryEntry {
  id: string;
  project_id: string;
  key: string;
  category: ProjectMemoryCategory;
  content: string;
  pinned: boolean;
  evidence_ref: string | null;
  commit_sha: string | null;
  created_at_ms: number | null;
  updated_at_ms: number | null;
}

export interface CreateProjectMemoryDraft {
  key: string;
  category: ProjectMemoryCategory;
  content: string;
  pinned?: boolean;
}

const utf8Encoder = new TextEncoder();

function utf8ByteLength(text: string): number {
  return utf8Encoder.encode(text).length;
}

function hasDisallowedControl(text: string, allowMultiline: boolean): boolean {
  for (const ch of text) {
    const code = ch.codePointAt(0) ?? 0;
    const isAsciiOrC1Control = code <= 0x1f || (code >= 0x7f && code <= 0x9f);
    if (!isAsciiOrC1Control) continue;
    if (allowMultiline && (ch === "\n" || ch === "\r" || ch === "\t")) continue;
    return true;
  }
  return false;
}

function isProjectMemoryCategory(value: unknown): value is ProjectMemoryCategory {
  return typeof value === "string" && (PROJECT_MEMORY_CATEGORIES as readonly string[]).includes(value);
}

export function validateProjectMemoryDraft(
  draft: CreateProjectMemoryDraft,
): { ok: true; payload: Record<string, unknown> } | { ok: false; error: string } {
  const key = draft.key.trim();
  if (!key) {
    return { ok: false, error: "Memory key is required." };
  }
  if (utf8ByteLength(key) > MAX_PROJECT_MEMORY_KEY_BYTES || hasDisallowedControl(key, false)) {
    return { ok: false, error: `Memory key must be a single line up to ${MAX_PROJECT_MEMORY_KEY_BYTES} bytes.` };
  }
  if (!isProjectMemoryCategory(draft.category)) {
    return { ok: false, error: "Select a valid memory category." };
  }
  const content = draft.content.trim();
  if (!content) {
    return { ok: false, error: "Memory content is required." };
  }
  if (utf8ByteLength(content) > MAX_PROJECT_MEMORY_CONTENT_BYTES || hasDisallowedControl(content, true)) {
    return {
      ok: false,
      error: `Memory content must be up to ${MAX_PROJECT_MEMORY_CONTENT_BYTES} bytes without control characters.`,
    };
  }
  const payload: Record<string, unknown> = {
    key,
    category: draft.category,
    content,
  };
  if (typeof draft.pinned === "boolean") {
    payload.pinned = draft.pinned;
  }
  return { ok: true, payload };
}

export function parseProjectMemoryEntry(raw: unknown, expectedProjectId: string): ProjectMemoryEntry | null {
  if (!isRecord(raw) || raw.project_id !== expectedProjectId) return null;
  const id = typeof raw.id === "string" && raw.id.trim().length > 0 ? raw.id.trim() : null;
  const key = typeof raw.key === "string" && raw.key.trim().length > 0 ? raw.key.trim() : null;
  const content = typeof raw.content === "string" && raw.content.trim().length > 0 ? raw.content : null;
  if (!id || !content) return null;
  const category = isProjectMemoryCategory(raw.category) ? raw.category : DEFAULT_PROJECT_MEMORY_CATEGORY;
  return {
    id,
    project_id: expectedProjectId,
    key: key ?? id,
    category,
    content,
    pinned: raw.pinned === true,
    evidence_ref: typeof raw.evidence_ref === "string" && raw.evidence_ref.trim() ? raw.evidence_ref : null,
    commit_sha: typeof raw.commit_sha === "string" && raw.commit_sha.trim() ? raw.commit_sha : null,
    created_at_ms: typeof raw.created_at_ms === "number" && Number.isFinite(raw.created_at_ms) ? raw.created_at_ms : null,
    updated_at_ms: typeof raw.updated_at_ms === "number" && Number.isFinite(raw.updated_at_ms) ? raw.updated_at_ms : null,
  };
}

export async function listProjectMemory(projectId: string): Promise<ProjectMemoryEntry[]> {
  const reply = await V1_CLIENT.getProjectsProjectIdMemory(
    (method, path) => apiJson(method, path),
    projectId,
  );
  if (!isRecord(reply) || !Array.isArray(reply.memories)) {
    throw new Error("Project memory unavailable.");
  }
  return reply.memories
    .map((row) => parseProjectMemoryEntry(row, projectId))
    .filter((entry): entry is ProjectMemoryEntry => entry !== null);
}

export async function createProjectMemory(
  projectId: string,
  draft: CreateProjectMemoryDraft,
): Promise<ProjectMemoryEntry> {
  const checked = validateProjectMemoryDraft(draft);
  if (!checked.ok) {
    throw new Error(checked.error);
  }
  const reply = await V1_CLIENT.postProjectsProjectIdMemory(
    (method, path) => apiJson(method, path, checked.payload),
    projectId,
  );
  const created = isRecord(reply) ? parseProjectMemoryEntry(reply.memory, projectId) : null;
  if (!created) {
    throw new Error("The daemon did not confirm the saved project memory.");
  }
  return created;
}

export async function deleteProjectMemory(projectId: string, memoryId: string): Promise<void> {
  const reply = await V1_CLIENT.deleteProjectsProjectIdMemoryId(
    (method, path) => apiJson(method, path),
    projectId,
    memoryId,
  );
  if (!isRecord(reply) || reply.ok === false) {
    throw new Error("The daemon did not confirm deleting project memory.");
  }
}

export function formatProjectMemoryError(err: unknown, fallback: string): string {
  if (err instanceof Error && err.message.trim().length > 0 && err.message !== "[object Object]") {
    return err.message.trim();
  }
  if (isRecord(err) && typeof err.message === "string" && err.message.trim().length > 0) {
    return err.message.trim();
  }
  return fallback;
}
