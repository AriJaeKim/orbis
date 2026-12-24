import type { DaemonThreadRecord } from "./daemonThreads";
import { isObj } from "./daemonValues";
import { isChildLinkId, parseChildLink, type ThreadChildLink } from "./threadChildLinks";

export interface DaemonThreadSummary extends Pick<DaemonThreadRecord,
  "id" | "title" | "provider" | "model" | "role" | "project_id" | "host_name" | "effort" | "created_at" | "updated_at"
> {
  pinned: boolean;
  starred: boolean;
  archived: boolean;
  message_count: number | null;
}

export interface DaemonThreadSummaryPage {
  schema_version: number;
  threads: (DaemonThreadSummary | ThreadChildLink)[];
  next_cursor: string | null;
  has_more: boolean;
}

const MAX_SUMMARY_ROWS = 250;
const MAX_SUMMARY_BYTES = 512 * 1024;
const validCursor = (v: unknown): v is string => typeof v === "string" && /^[A-Za-z0-9_-]{1,4096}$/.test(v);

export function checkSummaryCursor(cursor?: string): void {
  if (cursor !== undefined && !validCursor(cursor)) {
    throw { code: "invalid_input", next_action: "configure", message: "Invalid thread summary cursor." };
  }
}

function malformed(): never {
  throw { code: "malformed_response", next_action: "check_status", message: "Malformed thread summary page." };
}

function flag(value: unknown): boolean {
  if (value === undefined) return false;
  return typeof value === "boolean" ? value : malformed();
}

export function parseSummaryPage(
  raw: unknown, cursor: string | undefined, validId: (id: string) => boolean,
): DaemonThreadSummaryPage {
  if (!isObj(raw)) malformed();
  if (raw.schema_version !== 1) {
    throw { code: "schema_mismatch", next_action: "configure", message: "Unsupported thread summary schema." };
  }
  const { threads, next_cursor, has_more } = raw;
  if (!Array.isArray(threads) || threads.length > MAX_SUMMARY_ROWS ||
      (next_cursor !== null && !validCursor(next_cursor)) ||
      has_more !== (next_cursor !== null) || next_cursor === cursor || (has_more && !threads.length)) malformed();

  const ids = new Set<string>();
  const summaries = threads.map((row: unknown): DaemonThreadSummary | ThreadChildLink => {
    if (!isObj(row) || "messages" in row || "clear_events" in row) malformed();
    const { id, title, provider, model, role, project_id, created_at, updated_at, message_count, host_name, effort } = row;
    if (typeof id !== "string" || ids.has(id)) malformed();
    ids.add(id);
    if (isChildLinkId(id)) return parseChildLink(row, validId) ?? malformed();
    if (!validId(id) || typeof title !== "string" ||
        typeof provider !== "string" || typeof model !== "string" ||
        typeof created_at !== "string" || typeof updated_at !== "string" ||
        (role != null && typeof role !== "string") || (project_id != null && typeof project_id !== "string") ||
        (host_name != null && typeof host_name !== "string") || (effort != null && typeof effort !== "string") ||
        (message_count !== null && (typeof message_count !== "number" ||
          !Number.isSafeInteger(message_count) || message_count < 0))) malformed();
    return {
      id, title, provider, model, created_at, updated_at, message_count,
      ...(role != null && { role }), ...(project_id !== undefined && { project_id }),
      ...(host_name != null && { host_name }),
      ...(effort != null && { effort }),
      pinned: flag(row.pinned), starred: flag(row.starred), archived: flag(row.archived),
    };
  });
  return { schema_version: raw.schema_version, threads: summaries, next_cursor, has_more };
}

/** Count decoded body bytes before parsing, even for compressed or chunked replies. */
export async function readSummaryJson(response: Response, timeoutMs: number): Promise<unknown> {
  const reader = response.body?.getReader();
  if (!reader) malformed();
  const tooLarge = { code: "response_too_large", next_action: "check_status", message: "Thread summary page too large." };
  let timedOut = false;
  const timer = setTimeout(() => {
    timedOut = true;
    void reader.cancel().catch(() => {});
  }, timeoutMs);
  try {
    if (Number(response.headers.get("content-length")) > MAX_SUMMARY_BYTES) throw tooLarge;
    const decoder = new TextDecoder("utf-8", { fatal: true });
    let remaining = MAX_SUMMARY_BYTES;
    let json = "";
    for (;;) {
      const { done, value } = await reader.read();
      if (timedOut) throw { code: "unreachable", next_action: "check_status", message: "Thread summary request timed out." };
      if (done) break;
      remaining -= value.byteLength;
      if (remaining < 0) throw tooLarge;
      json += decoder.decode(value, { stream: true });
    }
    return JSON.parse(json + decoder.decode());
  } finally {
    clearTimeout(timer);
    void reader.cancel().catch(() => {});
  }
}
