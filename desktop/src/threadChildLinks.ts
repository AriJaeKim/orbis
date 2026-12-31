import { isObj } from "./daemonValues";

/** Read-only projections from child_links.rs. Neither namespace is a native thread ID. */
export interface ThreadChildLink {
  id: string;
  source: "t3" | "delegate";
  parent_thread_id: string;
  delegate_id?: string;
  title: string;
  provider: string | null;
  model: string | null;
  updated_at: string | number;
  status?: string;
  host_name?: string;
}

export function isChildLinkId(id: string): boolean {
  return id.startsWith("t3:") || id.startsWith("delegate:");
}

// Match t3_chat::valid, preserving literal %3A in imported IDs.
export function validT3Link(id: string): boolean {
  if (!id.startsWith("t3:")) return false;
  const raw = id.slice(3);
  return raw.length <= 256 && !raw.includes("..") && /^[a-zA-Z0-9][a-zA-Z0-9:_.-]*$/.test(raw.replaceAll("%3A", ":"));
}

export function parseChildLink(row: unknown, validId: (id: string) => boolean): ThreadChildLink | null {
  if (!isObj(row) || "messages" in row || "clear_events" in row) return null;
  const { id, source, parent_thread_id, delegate_id, title, provider, model, updated_at, status, host_name } = row;
  if (typeof id !== "string" || typeof parent_thread_id !== "string" || id === parent_thread_id ||
      (provider != null && typeof provider !== "string") || (model != null && typeof model !== "string") ||
      (title != null && typeof title !== "string") || (status != null && typeof status !== "string") ||
      (host_name != null && typeof host_name !== "string") ||
      !(typeof updated_at === "string" || (typeof updated_at === "number" && Number.isFinite(updated_at)))) return null;
  const fields = {
    id, parent_thread_id, title: title ?? "", provider: provider ?? null, model: model ?? null, updated_at,
    ...(status != null && { status }), ...(host_name != null && { host_name }),
  };
  if (source === "t3" && validT3Link(id) && validT3Link(parent_thread_id)) return { ...fields, source };
  if (source === "delegate" && typeof delegate_id === "string" && id === `delegate:${delegate_id}` &&
      validId(delegate_id) && validId(parent_thread_id)) return { ...fields, source, delegate_id };
  return null;
}
