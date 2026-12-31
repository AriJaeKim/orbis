import { invoke } from "@tauri-apps/api/core";
import { Suspense, lazy, useEffect, useMemo, useState } from "react";
import { isLiveTauri } from "../api";
import { browserDaemonFetchJson, shouldUseBrowserDaemonTransport } from "../browserDaemonTransport";
import { isObj } from "../daemonValues";
import { V1_CLIENT } from "../generated/v1-client";
import { indexedImages } from "../threadTranscript";
import {
  T3_THREAD_CACHE_LIMIT, T3ThreadReader, type FetchT3Page, type T3Message, type T3ThreadPage, type T3ThreadView,
} from "../t3ThreadReader";
import { ThreadContextActions } from "./context-lifecycle/ThreadContextActions";
import { MessageFiles, RichContent } from "./ArtifactCard";
import { redactLogStream } from "./SubagentInspectorDrawer";
import { TranscriptImages } from "./TranscriptImages";

const PAGE_MESSAGES = 20;
const ThreadInteractions = lazy(() =>
  import("./approval-inbox/InteractionCard").then(module => ({ default: module.ThreadInteractions })));

export function parseT3Page(raw: unknown): T3ThreadPage {
  if (!isObj(raw) || !Array.isArray(raw.messages)) throw new Error("Missing T3 messages.");
  const messages = raw.messages.map((row: unknown): T3Message => {
    if (!isObj(row) || typeof row.message_id !== "string" || typeof row.role !== "string" ||
        typeof row.content !== "string") throw new Error("Invalid T3 message.");
    return {
      message_id: row.message_id, role: row.role, content: row.content, truncated: row.truncated === true,
      attachments: Array.isArray(row.attachments) ? row.attachments as T3Message["attachments"] : [],
      image_refs: Array.isArray(row.image_refs)
        ? row.image_refs.filter((ref): ref is string => typeof ref === "string") : [],
    };
  });
  return { messages, next_before_id: typeof raw.next_before_id === "string" ? raw.next_before_id : null };
}

const fetchPage: FetchT3Page = async (id, before, signal) => {
  if (!shouldUseBrowserDaemonTransport(isLiveTauri())) {
    // Tauri cannot cancel a command. The reader ignores its answer instead.
    return parseT3Page(await invoke<unknown>("daemon_get_t3_thread", { id, before }));
  }
  return parseT3Page(await V1_CLIENT.getIntegrationsT3ThreadsId(
    (method: "GET", path: string) => browserDaemonFetchJson({ method, path, signal, requireSchemaVersion: false }),
    id,
    before === null ? { limit: PAGE_MESSAGES } : { limit: PAGE_MESSAGES, before_id: before },
  ));
};

/** Kept between selections, so that returning to a thread shows it at once. */
const recentPages = new Map<string, T3ThreadPage>();
const createReader = () => new T3ThreadReader(fetchPage, T3_THREAD_CACHE_LIMIT, recentPages);

function Message({ message }: { message: T3Message }) {
  // Redact before anything parses the text, so no card or link can carry a secret.
  const text = redactLogStream(message.content);
  const images = useMemo(() => indexedImages(message), [message]);
  return (
    <div className="fw-subagent-prose">
      <strong>{message.role}</strong>
      <RichContent text={message.truncated ? text + "…" : text} />
      <TranscriptImages text={text} images={images} />
      <MessageFiles text={text} />
    </div>
  );
}

export function T3ThreadTranscript({ threadId, reader: given }: { threadId: string; reader?: T3ThreadReader }) {
  // One reader per mounted transcript: a linked thread can open over this one.
  const [own] = useState(createReader);
  const reader = given ?? own;
  const id = threadId.replace(/^t3:/, "");
  const [view, setView] = useState<T3ThreadView | null>(null);
  // eslint-disable-next-line no-restricted-syntax -- starts and cancels the daemon read for the selected thread
  useEffect(() => {
    void reader.open(id, setView);
    return () => reader.close();
  }, [id, reader]);
  // Until the effect runs, the state can still hold the previous thread.
  const current = view?.id === id ? view : null;
  const page = current?.page;
  return (
    <div className="fw-subagent-block" aria-label="T3 messages" aria-busy={current?.loading ?? true}>
      <h4 className="fw-subagent-section-label">Latest messages</h4>
      <ThreadContextActions key={id} threadId={"t3:" + id} disabled={current?.loading ?? true}
        onSuccess={() => void reader.open(id, setView)} />
      {page?.next_before_id ? (
        <button type="button" className="fw-subagent-back" disabled={current?.loading}
          onClick={() => void reader.loadEarlier(id, setView)}>Load earlier</button>
      ) : null}
      {page?.messages.map((message) => <Message key={message.message_id} message={message} />)}
      {current?.failed ? <p className="fw-subagent-prose" role="status">T3 messages are unavailable.</p>
        : !page ? <p className="fw-subagent-prose" role="status">Loading messages…</p>
        : page.messages.length === 0 ? <p className="fw-subagent-prose">No messages yet.</p> : null}
      <Suspense fallback={null}><ThreadInteractions threadId={id} /></Suspense>
    </div>
  );
}
