import { isObj } from "../../daemonValues";
import type {
  MessageEnvelope,
  MessageKind,
  MessageUrgency,
  PollMessagesResponse,
  SendMessageRequest,
} from "../../generated/v1-mailbox";
import type { MailboxDirectorySources } from "./mailboxClient";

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
  return (str.toLowerCase() + " " + norm).split(/[^a-z]+/).some((w) => CLAUDE_WORDS.has(w));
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
  if (AGY_ML_PROVIDERS.has(p)) return model === "gemini-4-neon" || model === "gemini-helium";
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

export function isMlIsolationEnabled(togglesRes: unknown): boolean {
  if (!isObj(togglesRes)) return true;
  const toggles = isObj(togglesRes.toggles) ? togglesRes.toggles : togglesRes;
  const guardrails = isObj(toggles.safety_guardrails) ? toggles.safety_guardrails : null;
  return !guardrails || typeof guardrails.claude_ml_context_isolation !== "boolean"
    ? true
    : guardrails.claude_ml_context_isolation;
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
  activeThreadProvider?: string;
  activeThreadModel?: string;
  recipientMap: ReadonlyMap<string, RecipientEntry>;
  mlIsolationEnabled?: boolean;
}): boolean {
  if (opts.mlIsolationEnabled === false) return false;
  if (!opts.directoryVerified) return true;
  const liveProvider = opts.activeThreadProvider ?? "";
  const liveModel = opts.activeThreadModel ?? "";
  if (
    (liveProvider !== "" || liveModel !== "")
    && (
      isClaudeText(liveProvider)
      || isClaudeText(liveModel)
      || !verifiedBinding(liveProvider, liveModel)
    )
  ) {
    return true;
  }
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

let dedupeCounter = 0;

export function makeMailboxDedupeKey(): string {
  dedupeCounter += 1;
  const rand = typeof crypto !== "undefined" && typeof crypto.getRandomValues === "function"
    ? Array.from(crypto.getRandomValues(new Uint8Array(6)), (b) => b.toString(16).padStart(2, "0")).join("")
    : Math.floor(Math.random() * 0xffffffffffff).toString(16).padStart(12, "0");
  return `mb-${Date.now().toString(36)}-${dedupeCounter.toString(36)}-${rand}`;
}

export function parseMailboxDirectorySources(
  sources: MailboxDirectorySources,
  activeAtStart: string,
  filterAtStart: string,
): {
  list: RecipientEntry[];
  verified: boolean;
  nextSenderExcluded: boolean;
  mlIsolationEnabled: boolean;
  viewKeys: string[];
} {
  const { threadsRes, t3Res, delegatesRes, senderProfile, togglesRes } = sources;
  const delItems = delegatesRes?.delegates ?? delegatesRes?.items;
  let verified =
    isCompletePage(threadsRes, threadsRes?.threads, THREAD_SUMMARY_CAP)
    && isCompletePage(t3Res, t3Res?.threads, T3_THREADS_CAP)
    && isCompletePage(delegatesRes, delItems, DELEGATES_CAP);
  const nextSenderExcluded = isProfileExcluded(senderProfile, "orbis:main-console");
  const mlIsolationEnabled = isMlIsolationEnabled(togglesRes);

  const list: RecipientEntry[] = [];
  const addEntry = (item: unknown, prefix: "orbis:" | "t3:" | "delegate:") => {
    if (!isObj(item) || typeof item.id !== "string" || !item.id.trim()) { verified = false; return; }
    const rawId = item.id;
    const addr = prefix === "t3:" ? prefix + rawId : rawId.startsWith(prefix) ? rawId : prefix + rawId;
    const title = typeof item.title === "string" && item.title ? item.title : rawId;
    list.push({
      address: addr,
      label: `${title} (${addr})`,
      provider: typeof item.provider === "string" ? item.provider : "",
      model: typeof item.model === "string" ? item.model : "",
      claude_bound: item.claude_bound === true,
      ml_claude_excluded: item.ml_claude_excluded === true,
    });
  };

  for (const t of Array.isArray(threadsRes?.threads) ? threadsRes.threads : []) {
    if (!isObj(t) || typeof t.id !== "string" || !t.id.trim()) { verified = false; continue; }
    if (t.source !== "t3" && t.source !== "delegate") addEntry(t, "orbis:");
  }
  for (const t of Array.isArray(t3Res?.threads) ? t3Res.threads : []) addEntry(t, "t3:");
  for (const d of Array.isArray(delItems) ? delItems : []) {
    if (!isObj(d) || typeof d.id !== "string" || !d.id.trim()) { verified = false; continue; }
    if (d.target_node || d.remote_id || (d.id.includes(":") && !d.id.startsWith("delegate:"))) continue;
    addEntry({ ...d, title: "" }, "delegate:");
  }

  const viewKeySet = new Set<string>();
  for (const raw of [activeAtStart, filterAtStart]) {
    if (!raw) continue;
    for (const entry of list) {
      if (!entry.address.startsWith("delegate:") && (entry.address === raw || (!raw.includes(":") && entry.address === `orbis:${raw}`))) {
        viewKeySet.add(entry.address);
      }
    }
  }

  return { list, verified, nextSenderExcluded, mlIsolationEnabled, viewKeys: [...viewKeySet] };
}

export function prepareMailboxSend(opts: {
  target: string;
  kind: MessageKind;
  urgency: MessageUrgency;
  subject: string;
  body: string;
  refsText: string;
  replyTo: string;
  tainted: boolean;
  recipientMap: ReadonlyMap<string, RecipientEntry>;
  directoryVerified: boolean;
  mlIsolationEnabled?: boolean;
}): { fingerprint: string; payload: Omit<SendMessageRequest, "dedupe_key"> } {
  const { target, kind, urgency, body, tainted, recipientMap, directoryVerified } = opts;
  const restrict = (opts.mlIsolationEnabled ?? true) && tainted;
  if (!target) throw new Error("Recipient is required");
  const trimmedSubject = opts.subject.trim();
  if (utf8Bytes(trimmedSubject) > MAX_SUBJECT_BYTES) throw new Error("Subject exceeds 256 UTF-8 byte cap");
  if (utf8Bytes(body) > MAX_BODY_BYTES) throw new Error("Body exceeds 4096 UTF-8 byte cap");
  const known = resolveRecipient(target, recipientMap);
  if (restrict && ((known && isClaudeRecipient(known)) || isClaudeText(target))) {
    throw new Error("Claude-bound recipient is disabled for ML-tainted messages");
  }
  if (restrict && !directoryVerified && !target.includes(":")) {
    throw new Error("Directory incomplete; use an explicit recipient address for ML-tainted messages");
  }
  const refs = splitRefs(opts.refsText);
  const trimmedReply = opts.replyTo.trim();
  const payload: Omit<SendMessageRequest, "dedupe_key"> = {
    to: target,
    kind,
    urgency,
    subject: trimmedSubject,
    body,
    refs,
    ml_tainted: tainted,
    ...(trimmedReply ? { reply_to: trimmedReply } : {}),
  };
  return { fingerprint: JSON.stringify(payload), payload };
}

export function sentTargetMatches(target: string, sentTo: string): boolean {
  return target.includes(":")
    ? sentTo === target
    : [target, `delegate:${target}`, `orbis:${target}`].includes(sentTo);
}
