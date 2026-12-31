import { ATTACHMENT_ONLY_PROMPT } from "../../composerUploads";
import { MANAGED_UPLOAD_PREFIX } from "../../daemonMedia";
import type { ChatMessage } from "./types";

// Recorded prompts get fresh daemon IDs. The send callback returns upload IDs
// but no message IDs. Never collapse repeated text across the whole transcript.
function findEcho(
  local: ChatMessage, requests: ReadonlyMap<string, ChatMessage>, prompts: ReadonlyMap<string, ChatMessage[]>,
  positions: ReadonlyMap<string, number>,
  reserved?: ReadonlySet<string>,
) {
  if (!local.clientRequestId || local.delivery === "rejected" ||
      local.delivery === "waiting" || local.delivery === "steering") return;
  const exact = requests.get(local.clientRequestId);
  if (exact && !reserved?.has(exact.id)) return exact;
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
  const imageMatches: ChatMessage[] = [];
  const matches: ChatMessage[] = [];
  for (const remote of candidates) {
    if (reserved?.has(remote.id) || remote.clientRequestId) continue;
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

// A saved prompt can arrive before its reply. More than one accepted turn
// may still be waiting for history when the next submission starts.
export type EarlyEcho = ReadonlyMap<string, string | undefined>;

function pinnedPair(user: ChatMessage, answer: ChatMessage | undefined, prompt: ChatMessage | undefined,
  reply: ChatMessage | undefined, links: ReadonlyMap<string, string>) {
  if (!prompt || prompt.clientRequestId || links.get(user.id) !== prompt.id ||
      !answer || !reply || links.get(answer.id) !== reply.id || !reply.text || reply.interrupted ||
      user.submissionEndedAtMs === undefined || (user.images?.length && !prompt.images?.length)) return false;
  // The daemon normally omits request IDs. Only retire a unique match that
  // findEcho already pinned inside this send's closed time window.
  const stamp = Date.parse(prompt.createdAt);
  return Date.parse(user.createdAt) <= stamp && stamp <= user.submissionEndedAtMs;
}

/** Keep persisted order and corrections, with local IDs for retry and stream actions. */
export function reconcileWorkbenchMessages(
  recorded: readonly ChatMessage[], local: readonly ChatMessage[], links: ReadonlyMap<string, string>,
  previousEcho?: EarlyEcho,
) {
  const byId = new Map(recorded.map(message => [message.id, message]));
  const rows = [...byId.values()];
  const retired = new Set<string>();
  let echoes: Map<string, string | undefined> | undefined;
  if (!local.length) return { messages: rows, links, retired, earlyEcho: undefined };
  const positions = new Map<string, number>();
  const requests = new Map<string, ChatMessage>();
  const prompts = new Map<string, ChatMessage[]>();
  const replies = new Map<string, ChatMessage>();
  let prompt: ChatMessage | undefined;
  for (const [index, row] of rows.entries()) {
    positions.set(row.id, index);
    if (row.role === "user") {
      prompt = row;
      if (row.clientRequestId) requests.set(row.clientRequestId, row);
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
  for (const [index, message] of local.entries()) {
    if (retired.has(message.id)) continue;
    const linkedId = links.get(message.id);
    let match = byId.get(linkedId ?? message.id);
    if (message.role === "user") {
      pending = message.delivery === "pending";
      if (!linkedId) match ??= findEcho(message, requests, prompts, positions, reserved);
      if (match) reserved.add(match.id);
      // Pin strong identities immediately, even if the next page omits metadata.
      if (match && (match.clientRequestId || (match.images?.length && message.images?.length))) pending = false;
      reply = match && !overlays.has(match.id) ? replies.get(match.id) : undefined;
      const requestId = message.clientRequestId;
      if (requestId) {
        const next = local[index + 1];
        const answer = next?.role === "assistant" ? next : undefined;
        const prior = previousEcho?.has(requestId);
        const identified = prior || match?.clientRequestId === requestId;
        const replyText = reply?.streaming ? undefined : reply?.text ?? previousEcho?.get(requestId);
        const settled = message.delivery === "accepted" && !reply?.streaming &&
          (!answer || (!answer.streaming && !answer.interrupted && answer.text === replyText));
        // The next page can reveal a second candidate inside the same send
        // window. Recheck all rows, including those reserved by earlier pins.
        if (settled && (identified || (pinnedPair(message, answer, match, reply, links) &&
            findEcho(message, requests, prompts, positions)?.id === match?.id))) {
          retired.add(message.id);
          if (answer) retired.add(answer.id);
          reply = undefined;
          if (prior) (echoes ??= new Map(previousEcho)).delete(requestId);
          continue;
        }
        if (identified && (message.delivery === "pending" || message.delivery === "accepted")) {
          if (!prior || previousEcho?.get(requestId) !== replyText) {
            (echoes ??= new Map(previousEcho)).set(requestId, replyText);
          }
        } else if (prior) (echoes ??= new Map(previousEcho)).delete(requestId);
      }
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
  for (const id of retired) {
    if (!links.has(id)) continue;
    newLinks ??= new Map(links);
    newLinks.delete(id);
  }
  const earlyEcho = echoes ?? previousEcho;
  return { messages: [...rows.flatMap(row => overlays.get(row.id) ?? row), ...tail],
    links: newLinks ?? links, retired, earlyEcho: earlyEcho?.size ? earlyEcho : undefined };
}
