// Keeps threads and delegates current: full reads on connect and replay loss, live events in between.

import { useEffect, useRef, useState } from "react";
import { isLiveTauri } from "../api";
import { isBrowserDaemonActive } from "../browserDaemonTransport";
import { getDaemonDelegate, listDaemonDelegates, type ParsedSseEvent } from "../daemonApi";
import { startDaemonEventChannelStream } from "../daemonEventChannel";
import { DaemonEventStreamClosed } from "../daemonEvents";
import { createDelegateDetailCoalescer } from "../delegateDetailCoalescer";
import {
  applyAuthoritativeDelegate,
  applyDaemonLiveEvent,
  formatDaemonError,
  hydrateDaemonDelegatesSnapshot,
  reconcileThreadsSnapshot,
} from "../prompterShell";
import { usePageHidden } from "../useIdlePreload";
import { applyWorkspaceEvent, coalesceSnapshots, readWorkspaceSummaries } from "../workspaceSnapshots";
import type { ThreadPages } from "./useThreadPages";
import type { WorkspaceModel } from "./useWorkspaceHistory";

type EventStreamHandlers = Omit<Parameters<typeof startDaemonEventChannelStream>[0], "lastEventId">;
export type OpenEventStream = (handlers: EventStreamHandlers) => ReturnType<typeof startDaemonEventChannelStream>;

export type LocalReadingUpdatedHandler = (
  event: Extract<ParsedSseEvent["event"], { type: "local_reading_updated" }>,
) => void;

/// `openStream` is read when the effect runs, so it does not need a stable identity.
export function useDaemonEventStream(
  model: WorkspaceModel,
  pages: ThreadPages,
  live: boolean,
  openStream: OpenEventStream,
  onLocalReadingUpdated?: LocalReadingUpdatedHandler,
) {
  const { workspace, setWorkspace, deltas, workspaceRef, navigationIntentRef, lastEventIdRef, delegateSeqRef } = model;
  const { editsDuringScan, requestLatest, setSnapshotRevision } = pages;
  const [delegatesReady, setDelegatesReady] = useState(false);
  const retrySummaries = useRef<(() => Promise<void>) | null>(null);
  const [summaryError, setSummaryError] = useState<string | null>(null);
  const [delegateError, setDelegateError] = useState<string | null>(null);
  const onReadingRef = useRef(onLocalReadingUpdated);
  onReadingRef.current = onLocalReadingUpdated;

  // A hidden page holds no event stream; the stream resumes from the last event id when it is shown. It stays
  // open while a reply is still arriving: a local send in flight (follow-ups queue only behind one) or the
  // selected thread streaming.
  const replying = Boolean(workspace.localPromptCount
    || (workspace.selectedThreadId && workspace.streamingMessages[workspace.selectedThreadId]));
  const streamPaused = usePageHidden() && !replying;
  // eslint-disable-next-line no-restricted-syntax -- daemon event-stream subscription, closed on cleanup.
  useEffect(() => {
    if ((!isLiveTauri() && !isBrowserDaemonActive()) || !live || streamPaused) return undefined;
    let disposed = false;
    const active = () => !disposed;
    const refreshThreads = coalesceSnapshots(async () => {
      const changed = new Set<string>();
      editsDuringScan.current = changed;
      const intent = navigationIntentRef.current;
      const { rows, error } = await readWorkspaceSummaries(active);
      if (disposed) return;
      editsDuringScan.current = null;
      const selected = workspaceRef.current.selectedThreadId;
      if (selected && intent !== navigationIntentRef.current && !rows.some(row => row.id === selected)) {
        changed.add(selected);
      }
      setWorkspace(prev => reconcileThreadsSnapshot(prev, rows, error === null, changed));
      setSummaryError(error);
      setSnapshotRevision(revision => revision + 1);
    }, active);
    const refreshDelegates = coalesceSnapshots(async () => {
      const seq = delegateSeqRef.current;
      try {
        const delegates = await listDaemonDelegates();
        if (disposed) return;
        setWorkspace(prev => hydrateDaemonDelegatesSnapshot(prev, delegates, seq));
        setDelegateError(null);
        setDelegatesReady(true);
      } catch (err) {
        if (!disposed) setDelegateError(formatDaemonError(err, "Unable to load delegates."));
      }
    }, active);
    const refreshDaemonWorkspace = () => {
      void refreshThreads();
      void refreshDelegates();
    };
    retrySummaries.current = refreshThreads;
    refreshDaemonWorkspace();
    if (!isLiveTauri()) return () => { disposed = true; retrySummaries.current = null; };
    const delegateDetails = createDelegateDetailCoalescer({
      fetchDelegate: getDaemonDelegate,
      onDelegate: (d, atSeq) => setWorkspace((prev) => applyAuthoritativeDelegate(prev, d, atSeq)),
    });
    const handle = openStream({
      onCursor: (next) => {
        lastEventIdRef.current = next;
      },
      onEvent: (parsed: ParsedSseEvent) => {
        if (parsed.event.type === "thread_message_delta" && !parsed.event.done) {
          deltas.push(parsed);
          return;
        }
        deltas.flush();
        if (parsed.event.type === "delegate_state_changed") {
          const eventSeq = ++delegateSeqRef.current;
          setWorkspace((prev) => applyDaemonLiveEvent(prev, parsed.event, parsed.id, eventSeq));
          delegateDetails.request(parsed.event.task_id, eventSeq);
          if (parsed.id) lastEventIdRef.current = parsed.id;
          return;
        }
        setWorkspace((prev) => applyWorkspaceEvent(prev, parsed));
        if (parsed.id || parsed.event.type === "stream_reset" || parsed.event.type === "lagged") {
          lastEventIdRef.current = parsed.id;
        }
        if (parsed.event.type === "local_reading_updated") {
          onReadingRef.current?.(parsed.event);
        }
        if (parsed.event.type === "thread_message_delta" && parsed.event.done) {
          const threadId = parsed.event.thread_id;
          if (workspaceRef.current.selectedThreadId === threadId) void requestLatest.current?.();
          else if (!workspaceRef.current.threads[threadId]) void refreshThreads();
        }
      },
      onResnapshot: () => { deltas.flush(); refreshDaemonWorkspace(); },
      onError: (err) => {
        const recovery = err instanceof DaemonEventStreamClosed ? err.recovery : null;
        if (recovery) lastEventIdRef.current = recovery.id;
        deltas.flush();
        void refreshDaemonWorkspace();
        setWorkspace((prev) => ({
          ...(recovery ? applyDaemonLiveEvent(prev, recovery.event, recovery.id) : prev),
          sseStatus: "fallback",
        }));
      },
    });
    return () => {
      disposed = true;
      retrySummaries.current = null;
      lastEventIdRef.current = handle.lastEventId();
      handle.stop();
      deltas.flush();
      delegateDetails.dispose();
    };
  }, [live, streamPaused]);

  return { streamPaused, retrySummaries, summaryError, delegateError, delegatesReady };
}

export type DaemonEventStream = ReturnType<typeof useDaemonEventStream>;
