/**
 * Coalesces authoritative delegate detail GETs (`getDaemonDelegate`) during SSE
 * `delegate_state_changed` bursts.
 *
 * Live events are still applied to workspace state immediately by the caller;
 * this module only bounds the follow-up reads. Per `taskId` it allows at most
 * one in-flight GET and at most one trailing GET: events that land while a read
 * is in flight only raise the trailing read's sequence number, so a burst of N
 * events costs two reads instead of N. Each result is handed back with the
 * sequence number current when its read *started*, so the existing
 * `applyAuthoritativeDelegate` sequence guard still drops stale details.
 *
 * Failed or delayed reads never wedge a task: a settled read (either way)
 * clears the in-flight slot and starts the trailing read if one is pending,
 * and an idle task keeps no state, so the next event starts a fresh read.
 */
import type { DaemonDelegateRun } from "./daemonApi";

export interface DelegateDetailCoalescerOptions {
  /** Authoritative detail read, e.g. `getDaemonDelegate`. */
  fetchDelegate: (taskId: string) => Promise<DaemonDelegateRun>;
  /** Receives each successful read tagged with the sequence it started at. */
  onDelegate: (delegate: DaemonDelegateRun, atSeq: number) => void;
  /** Optional hook for failed reads; the coalescer keeps working either way. */
  onError?: (taskId: string, err: unknown, atSeq: number) => void;
}

export interface DelegateDetailCoalescer {
  /** Ask for fresh details for `taskId` after a live event at `seq`. */
  request: (taskId: string, seq: number) => void;
  /** Number of reads currently in flight for `taskId` (0 or 1). */
  inFlight: (taskId: string) => number;
  /** Stop starting reads and drop results of reads still in flight. */
  dispose: () => void;
}

interface TaskSlot {
  /** A trailing read is owed at this sequence once the in-flight read settles. */
  pendingSeq: number | null;
}

export function createDelegateDetailCoalescer(
  options: DelegateDetailCoalescerOptions,
): DelegateDetailCoalescer {
  // Presence in the map means a read is in flight for that task.
  const slots = new Map<string, TaskSlot>();
  let disposed = false;

  const start = (taskId: string, seq: number): void => {
    slots.set(taskId, { pendingSeq: null });
    const settle = (): void => {
      if (disposed) return;
      const slot = slots.get(taskId);
      slots.delete(taskId);
      if (slot && slot.pendingSeq !== null) start(taskId, slot.pendingSeq);
    };
    // Promise.resolve().then() turns a synchronous throw into a rejection.
    Promise.resolve()
      .then(() => options.fetchDelegate(taskId))
      .then(
        (delegate) => {
          if (!disposed) options.onDelegate(delegate, seq);
        },
        (err: unknown) => {
          if (!disposed) options.onError?.(taskId, err, seq);
        },
      )
      .finally(settle)
      // A throwing callback must not surface as an unhandled rejection.
      .catch(() => undefined);
  };

  return {
    request(taskId, seq) {
      if (disposed) return;
      const slot = slots.get(taskId);
      if (!slot) {
        start(taskId, seq);
        return;
      }
      slot.pendingSeq = slot.pendingSeq === null ? seq : Math.max(slot.pendingSeq, seq);
    },
    inFlight(taskId) {
      return slots.has(taskId) ? 1 : 0;
    },
    dispose() {
      disposed = true;
      slots.clear();
    },
  };
}
