import { backoffDelayMs } from "./connectionRuntime";
import {
  DaemonEventStreamClosed,
  isMonotonicSequencedCursor,
  isRecoveryControl,
  parseDaemonSseFrame,
  subscribeDaemonEvents,
  type DaemonEventStreamHandle,
  type DaemonEventStreamOptions,
  type ParsedSseEvent,
  type SsePollResult,
} from "./daemonEvents";

export interface DaemonChannelStreamOptions extends Omit<DaemonEventStreamOptions, "poll"> {
  subscribe?: typeof subscribeDaemonEvents;
}

export interface BatchProcessOutcome {
  cursor: string | null;
  delivered: boolean;
  needsSnapshot: boolean;
  recovery: ParsedSseEvent | null;
}

export function processSseBatch(
  res: SsePollResult,
  requestedCursor: string | null,
  currentCursor: string | null,
  isActive: () => boolean,
  options: Pick<DaemonEventStreamOptions, "onEvent" | "onError" | "onCursor">,
  advanceOnlyWhenApplied: boolean,
  onCursor?: (cursor: string | null) => void,
): BatchProcessOutcome {
  // Only inspected frames move the cursor. `res.last_event_id` echoes the last raw frame id without validating it.
  let cursor = currentCursor;
  const updateCursor = (next: string | null) => {
    cursor = next;
    options.onCursor?.(next);
    onCursor?.(next);
  };
  let delivered = false;
  let needsSnapshot = false;
  for (let i = 0; i < res.frames.length; i++) {
    if (!isActive()) return { cursor, delivered, needsSnapshot, recovery: null };
    const frame = res.frames[i];
    const decoded = parseDaemonSseFrame(frame);
    if (!decoded && isRecoveryControl(frame.event)) {
      updateCursor(null);
      // The control name alone invalidates any starts whose finishes may have been lost.
      const invalidation: ParsedSseEvent = {
        id: null, eventName: frame.event,
        event: { type: frame.event === "lagged" ? "lagged" : "stream_reset", reason: "malformed_control" },
      };
      if (!options.onError) options.onEvent(invalidation);
      return { cursor, delivered, needsSnapshot, recovery: invalidation };
    }
    const isRecovery = decoded?.event.type === "stream_reset" || decoded?.event.type === "lagged";
    if (decoded?.event.type === "stream_reset" || decoded?.event.type === "lagged") {
      // Tauri echoes the rejected request id in last_event_id. Consume the
      // daemon's two adjacent controls as one, even when the second is corrupt.
      const next = res.frames[i + 1];
      if (decoded.eventName !== "resnapshot_required" && next?.event === "resnapshot_required") {
        i++;
        const metadata = parseDaemonSseFrame(next);
        if (metadata?.event.type === decoded.event.type && metadata.event.reason === decoded.event.reason) {
          decoded.id = metadata.id;
        }
      }
      if (decoded.event.type === "stream_reset" && decoded.id === requestedCursor) decoded.id = null;
      updateCursor(decoded.id || null);
      // EOF describes the whole poll. Apply any reset preceding more frames
      // in wire order so fallback cannot erase starts from the new epoch.
      if (decoded.event.type === "lagged" || (res.eof && i === res.frames.length - 1)) {
        if (!options.onError) options.onEvent(decoded);
        return { cursor, delivered, needsSnapshot, recovery: decoded };
      }
      needsSnapshot = true;
    } else if (!advanceOnlyWhenApplied && decoded !== null && frame.id) {
      updateCursor(frame.id);
    }
    if (decoded === null) {
      if (isMonotonicSequencedCursor(cursor, frame.id)) {
        updateCursor(frame.id);
        delivered = true;
      }
      continue;
    }
    options.onEvent(decoded);
    if (advanceOnlyWhenApplied && !isRecovery && frame.id) updateCursor(frame.id);
    delivered = true;
  }
  return { cursor, delivered, needsSnapshot, recovery: null };
}

/**
 * Push-based loopback SSE stream backed by `subscribeDaemonEvents` (Tauri Channel).
 * Advances `lastEventId()` strictly after each frame is applied by `onEvent` (or on
 * an explicit recovery control), so reconnects resume from the last applied cursor
 * without skipping or re-dropping unapplied frames.
 */
export function startDaemonEventChannelStream(options: DaemonChannelStreamOptions): DaemonEventStreamHandle {
  let active = true;
  let cursor: string | null = options.lastEventId ?? null;
  const subscribeFn = options.subscribe ?? subscribeDaemonEvents;
  let attempt = 0;
  let retryTimer: ReturnType<typeof setTimeout> | undefined;
  let unsubscribe: (() => Promise<void>) | null = null;
  let gen = 0;

  const scheduleReconnect = (err: unknown, expectedGen: number) => {
    if (!active || expectedGen !== gen) return;
    gen += 1;
    clearTimeout(retryTimer);
    const stopPrev = unsubscribe;
    unsubscribe = null;
    if (stopPrev) void stopPrev().catch(() => {});
    retryTimer = setTimeout(() => void connect(), backoffDelayMs(attempt++));
    options.onError?.(err);
  };

  const connect = async () => {
    if (!active) return;
    const myGen = ++gen;
    const requestedCursor = cursor;
    let stopFn: (() => Promise<void>) | null = null;
    try {
      stopFn = await subscribeFn(
        (message) => {
          if (!active || myGen !== gen) return;
          if (message.type === "error") {
            scheduleReconnect(message.error, myGen);
            return;
          }
          if (message.type === "eof") {
            scheduleReconnect(new DaemonEventStreamClosed(null), myGen);
            return;
          }
          let outcome: BatchProcessOutcome;
          try {
            outcome = processSseBatch(
              message, requestedCursor, cursor, () => active && myGen === gen, options, true,
              (next) => { cursor = next; },
            );
          } catch (err) {
            scheduleReconnect(err, myGen);
            return;
          }
          cursor = outcome.cursor;
          if (outcome.recovery) {
            scheduleReconnect(new DaemonEventStreamClosed(outcome.recovery), myGen);
            return;
          }
          if (message.eof) {
            scheduleReconnect(new DaemonEventStreamClosed(null), myGen);
            return;
          }
          if (active && myGen === gen && outcome.needsSnapshot) options.onResnapshot?.();
          if (outcome.delivered) attempt = 0;
        },
        {
          lastEventId: requestedCursor,
          maxEvents: options.maxEvents,
          timeoutMs: options.timeoutMs ?? 5_000,
        },
      );
      if (!active || myGen !== gen) {
        void stopFn().catch(() => {});
        return;
      }
      unsubscribe = stopFn;
    } catch (err) {
      if (stopFn) void stopFn().catch(() => {});
      scheduleReconnect(err, myGen);
    }
  };

  void connect();

  return {
    stop: () => {
      active = false;
      gen += 1;
      clearTimeout(retryTimer);
      const stopPrev = unsubscribe;
      unsubscribe = null;
      if (stopPrev) void stopPrev().catch(() => {});
    },
    lastEventId: () => cursor,
  };
}
