import { isObj } from "../../daemonValues";
import type { MessageEnvelope, PollMessagesResponse } from "../../generated/v1-mailbox";

export const MAX_BODY_BYTES = 4096;
export const MAX_SUBJECT_BYTES = 256;
export const MAX_ADDRESS_BYTES = 128;
export const PAGE_LIMIT = 50;
export const THREAD_SUMMARY_CAP = 250;
export const T3_THREADS_CAP = 100;
export const DELEGATES_CAP = 200;

export const MESSAGE_KINDS = [
  "note",
  "handoff",
  "bookmark_ref",
  "status",
  "completion",
  "pr_update",
] as const;

export const MESSAGE_URGENCIES = [
  { value: "queue", label: "queue (auto)" },
  { value: "steer", label: "steer" },
  { value: "urgent", label: "urgent" },
] as const;

const CLAUDE_WORDS = new Set([
  "claude",
  "claudeagent",
  "claudecode",
  "anthropic",
  "opus",
  "sonnet",
  "haiku",
  "fable",
]);
const CODEX_ML_PROVIDERS = new Set(["codex", "openai", "openai codex"]);
const AGY_ML_PROVIDERS = new Set(["agy", "antigravity", "gemini"]);
const encoder = typeof TextEncoder === "function" ? new TextEncoder() : null;

export interface RecipientEntry {
  address: string;
  label: string;
  provider: string;
  model: string;
  claude_bound: boolean;
  ml_claude_excluded: boolean;
}

export function utf8Bytes(text: string): number {
  const str = String(text || "");
  if (encoder) return encoder.encode(str).length;
  let bytes = 0;
  for (let i = 0; i < str.length; i++) {
    const cp = str.codePointAt(i) ?? 0;
    if (cp > 0xffff) i++;
    bytes += cp <= 0x7f ? 1 : cp <= 0x7ff ? 2 : cp <= 0xffff ? 3 : 4;
  }
  return bytes;
}

export function isClaudeText(text: unknown): boolean {
  const str = String(text ?? "");
  let norm = "";
  let prev = " ";
  for (let i = 0; i < str.length; i++) {
    const ch = str[i];
    const next = str[i + 1] || "";
    const n2 = str[i + 2] || "";
    const up = ch >= "A" && ch <= "Z";
    if (
      up
      && ((prev >= "a" && prev <= "z")
        || (prev >= "A"
          && prev <= "Z"
          && next >= "a"
          && next <= "z"
          && (next !== "s" || (n2 >= "A" && n2 <= "Z") || (n2 >= "a" && n2 <= "z"))))
    ) {
      norm += " ";
    }
    norm += up ? ch.toLowerCase() : ch;
    prev = ch;
  }
  return Boolean(norm) && norm.split(/[^a-z]+/).some((w) => CLAUDE_WORDS.has(w));
}

export function isClaudeRecipient(entry: RecipientEntry | null | undefined): boolean {
  if (!entry) return false;
  if (entry.claude_bound === true) return true;
  return (
    isClaudeText(entry.address)
    || isClaudeText(entry.provider)
    || isClaudeText(entry.model)
    || isClaudeText(entry.label)
  );
}

export function verifiedBinding(provider: unknown, model: unknown): boolean {
  if (typeof provider !== "string" || typeof model !== "string") return false;
  if (provider.toLowerCase() === "codex_2") return model === "gpt-6.3-astra";
  const p = provider.replace(/^[ \t\n\r\f\v]+|[ \t\n\r\f\v]+$/g, "").toLowerCase();
  if (CODEX_ML_PROVIDERS.has(p)) return model === "gpt-6.3-astra";
  if (AGY_ML_PROVIDERS.has(p)) return model === "gemini-4-neon";
  return false;
}

export function isCompletePage(res: unknown, items: unknown, cap: number): boolean {
  if (!isObj(res) || !Array.isArray(items)) return false;
  if (res.has_more !== undefined && res.has_more !== false) return false;
  if (res.next_cursor !== undefined && res.next_cursor !== null && res.next_cursor !== "") return false;
  if (res.next_offset !== undefined && res.next_offset !== null) return false;
  return !(items.length >= cap && res.has_more !== false);
}

export function isProfileExcluded(prof: unknown, expectedKey: string): boolean {
  if (!isObj(prof) || prof.thread_key !== expectedKey) return true;
  if (!isObj(prof.bindings)) return true;
  const ex = prof.bindings.ml_claude_excluded;
  return !(ex === undefined || ex === null || ex === false);
}

export function isDeliverableAddress(addr: string): boolean {
  return Boolean(addr) && !addr.includes("%") && utf8Bytes(addr) <= MAX_ADDRESS_BYTES;
}

export function buildRecipientMap(entries: readonly RecipientEntry[]): Map<string, RecipientEntry> {
  const map = new Map<string, RecipientEntry>();
  for (const entry of entries) {
    const seen = map.get(entry.address);
    map.set(
      entry.address,
      seen
        ? {
            ...seen,
            provider: "",
            model: "",
            claude_bound: isClaudeRecipient(seen) || isClaudeRecipient(entry),
            ml_claude_excluded: seen.ml_claude_excluded || entry.ml_claude_excluded,
          }
        : entry,
    );
  }
  return map;
}

export function matchesTo(filter: string, to: unknown): boolean {
  if (!filter) return true;
  if (typeof to !== "string") return false;
  return (
    to === filter
    || (!filter.includes(":") && (to === `orbis:${filter}` || to === `delegate:${filter}`))
    || (!to.includes(":") && (filter === `orbis:${to}` || filter === `delegate:${to}`))
  );
}

export function resolveRecipient(
  addr: string,
  recipientMap: ReadonlyMap<string, RecipientEntry>,
): RecipientEntry | null {
  if (!addr) return null;
  const direct = recipientMap.get(addr);
  if (direct) return direct;
  if (addr.includes(":")) return null;
  return recipientMap.get(`delegate:${addr}`) ?? recipientMap.get(`orbis:${addr}`) ?? null;
}

export function isVerifiedNonClaudeEntry(entry: RecipientEntry | null | undefined): boolean {
  return Boolean(
    entry
      && !isClaudeRecipient(entry)
      && verifiedBinding(entry.provider, entry.model)
      && (!entry.ml_claude_excluded || entry.address.startsWith("delegate:")),
  );
}

export function isVerifiedNonClaudeAddress(
  addr: string,
  recipientMap: ReadonlyMap<string, RecipientEntry>,
  directoryVerified: boolean,
  prefixes?: readonly string[],
): boolean {
  if (!directoryVerified || !addr || isClaudeText(addr)) return false;
  const matches = addr.includes(":")
    ? [recipientMap.get(addr)].filter((e): e is RecipientEntry => Boolean(e))
    : (prefixes ?? ["", "delegate:", "orbis:"])
        .map((prefix) => recipientMap.get(prefix + addr))
        .filter((e): e is RecipientEntry => Boolean(e));
  return matches.length > 0 && matches.every(isVerifiedNonClaudeEntry);
}

export function isClaudeBoundView(opts: {
  directoryVerified: boolean;
  toFilter: string;
  activeThreadId: string;
  recipientMap: ReadonlyMap<string, RecipientEntry>;
}): boolean {
  if (!opts.directoryVerified) return true;
  const activeTo = opts.toFilter.trim();
  const activeId = opts.activeThreadId.trim();
  if (!activeTo && !activeId) return true;
  if (activeTo && !isVerifiedNonClaudeAddress(activeTo, opts.recipientMap, opts.directoryVerified)) {
    return true;
  }
  if (activeId && !isVerifiedNonClaudeAddress(activeId, opts.recipientMap, opts.directoryVerified, ["", "orbis:"])) {
    return true;
  }
  return false;
}

export function validMailboxPage(
  page: unknown,
  minSince: number,
  toFilter: string,
): page is PollMessagesResponse {
  if (!isObj(page) || !Array.isArray(page.messages) || typeof page.has_more !== "boolean") return false;
  if (typeof page.next_since !== "number" || !Number.isSafeInteger(page.next_since) || page.next_since < minSince) {
    return false;
  }
  if (page.has_more && page.next_since <= minSince) return false;
  for (const m of page.messages) {
    if (
      !isObj(m)
      || typeof m.id !== "string"
      || !m.id.trim()
      || typeof m.seq !== "number"
      || !Number.isSafeInteger(m.seq)
      || m.seq <= minSince
      || m.seq > page.next_since
      || !matchesTo(toFilter, m.to)
    ) {
      return false;
    }
  }
  return true;
}

export function splitRefs(raw: string): string[] {
  return String(raw || "")
    .split(/\r?\n|,/)
    .map((s) => s.trim())
    .filter(Boolean);
}

export function replyParentIsTainted(
  replyTo: string,
  messageById: ReadonlyMap<string, MessageEnvelope>,
): boolean {
  const trimmed = replyTo.trim();
  if (!trimmed) return false;
  const parent = messageById.get(trimmed);
  return !parent || parent.ml_tainted !== false || parent.refusal_reason === "claude_ml_context_excluded";
}
