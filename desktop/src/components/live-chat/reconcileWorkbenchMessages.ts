import { ATTACHMENT_ONLY_PROMPT } from "../../composerUploads";
import { MANAGED_UPLOAD_PREFIX } from "../../daemonMedia";
import type { ChatMessage } from "./types";

// Recorded prompts get fresh daemon IDs. The send callback returns upload IDs
// but no message IDs. Never collapse repeated text across the whole transcript.
function findEcho(
  local: ChatMessage, prompts: ReadonlyMap<string, ChatMessage[]>, positions: ReadonlyMap<string, number>,
  reserved: ReadonlySet<string>,
) {
  if (!local.clientRequestId || local.delivery === "rejected" ||
      local.delivery === "waiting" || local.delivery === "steering") return;
  const text = local.text || ATTACHMENT_ONLY_PROMPT;
  // Passive logs append exactly these lines. Match only our own uploads in
  // order, without stripping arbitrary Markdown from the recorded prompt.
  const suffix = local.images?.every(image => image.kind === "local" && image.value.startsWith(MANAGED_UPLOAD_PREFIX))
    ? local.images.map(image => "\n\n![Attached image](" + image.value + ")").join("") : "";
  const plain = prompts.get(text) ?? [];
  const candidates = suffix ? plain.concat(prompts.get(text + suffix) ?? []) : plain;
  const after = local.afterRecordedId ? positions.get(local.afterRecordedId) : undefined;
  const start = Date.parse(local.createdAt);
  const end = local.submissionEndedAtMs ?? Infinity;
  const exact = candidates.find(remote => remote.clientRequestId === local.clientRequestId && !reserved.has(remote.id));
  if (exact) return exact;
  const imageMatches: ChatMessage[] = [];
  const matches: ChatMessage[] = [];
  for (const remote of candidates) {
    if (reserved.has(remote.id) || remote.clientRequestId) continue;
    if (after !== undefined && (positions.get(remote.id) ?? -1) <= after) continue;
    if (local.images?.length && remote.images?.length) {
      if (local.images.length === remote.images.length &&
          local.images.every((image, i) => image.kind === remote.images?.[i].kind && image.value === remote.images?.[i].value)) {
        imageMatches.push(remote);
      }
      continue;
    }
    if (remote.text !== text) {
      imageMatches.push({ ...remote, images: local.images });
      continue;
    }
    const stamp = Date.parse(remote.createdAt);
    if (stamp >= start && stamp <= end && (!remote.images?.length || local.attachments?.length)) matches.push(remote);
  }
  if (imageMatches.length) return imageMatches.length === 1 ? imageMatches[0] : undefined;
  return matches.length === 1 ? matches[0] : undefined;
}

/** Keep persisted order and corrections, with local IDs for retry and stream actions. */
export function reconcileWorkbenchMessages(
  recorded: readonly ChatMessage[], local: readonly ChatMessage[], links: ReadonlyMap<string, string>,
) {
  const byId = new Map(recorded.map(message => [message.id, message]));
  const rows = [...byId.values()];
  if (!local.length) return { messages: rows, links };
  const positions = new Map<string, number>();
  const prompts = new Map<string, ChatMessage[]>();
  const replies = new Map<string, ChatMessage>();
  let prompt: ChatMessage | undefined;
  for (const [index, row] of rows.entries()) {
    positions.set(row.id, index);
    if (row.role === "user") {
      prompt = row;
      const group = prompts.get(row.text) ?? [];
      group.push(row);
      prompts.set(row.text, group);
    } else if (prompt && row.role === "assistant") {
      replies.set(prompt.id, row);
      prompt = undefined;
    }
  }

  const reserved = new Set(links.values());
  const overlays = new Map<string, ChatMessage[]>();
  let newLinks: Map<string, string> | undefined;
  const tail: ChatMessage[] = [];
  let reply: ChatMessage | undefined;
  let pending = false;
  for (const message of local) {
    const linkedId = links.get(message.id);
    let match = byId.get(linkedId ?? message.id);
    if (message.role === "user") {
      pending = message.delivery === "pending";
      if (!linkedId) match ??= findEcho(message, prompts, positions, reserved);
      if (match) reserved.add(match.id);
      // Pin strong identities immediately, even if the next page omits metadata.
      if (match && (match.clientRequestId || (match.images?.length && message.images?.length))) pending = false;
      reply = match && !overlays.has(match.id) ? replies.get(match.id) : undefined;
    } else if (message.role === "assistant") {
      if (!linkedId && reply && (!message.text || reply.text === message.text ||
        (reply.interrupted && message.text.startsWith(reply.text)))) match ??= reply;
      reply = undefined;
    }
    if (!match || overlays.has(match.id)) {
      tail.push(message);
      continue;
    }
    // Pin confirmed matches so an edit or a later bounded page cannot retarget a turn.
    if (!pending && !linkedId && match.id !== message.id) {
      newLinks ??= new Map(links);
      newLinks.set(message.id, match.id);
    }
    overlays.set(match.id, [...tail, {
      ...match,
      ...message,
      text: match.interrupted && message.text.startsWith(match.text) ? message.text : match.text || message.text,
      images: match.images?.length ? match.images : message.images,
      ragTrace: match.ragTrace ?? message.ragTrace,
      interrupted: match.interrupted || message.interrupted,
      streaming: match.text ? match.streaming : message.streaming,
    }]);
    tail.length = 0;
  }
  return { messages: [...rows.flatMap(row => overlays.get(row.id) ?? row), ...tail], links: newLinks ?? links };
}
