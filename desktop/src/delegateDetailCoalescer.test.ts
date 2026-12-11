import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => false, invoke: vi.fn() }));

import type { DaemonDelegateRun, DaemonLiveEvent, DelegateState } from "./daemonApi";
import { createDelegateDetailCoalescer } from "./delegateDetailCoalescer";
import {
  INITIAL_DAEMON_WORKSPACE,
  applyAuthoritativeDelegate,
  applyDaemonLiveEvent,
  upsertDaemonDelegate,
  type DaemonWorkspaceState,
} from "./prompterShell";

const DELEGATE_COUNT = 6;
const BURST: ReadonlyArray<{ state: string; normalized: DelegateState }> = [
  { state: "starting", normalized: "starting" },
  { state: "running", normalized: "working" },
  { state: "working", normalized: "working" },
  { state: "completed", normalized: "completed" },
];
const UNCOALESCED_READS = DELEGATE_COUNT * BURST.length;
/** One leading read plus one trailing read per delegate. */
const MAX_COALESCED_READS = DELEGATE_COUNT * 2;

const flush = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

function run(id: string, state: DelegateState, summary: string | null): DaemonDelegateRun {
  return {
    id,
    parent_thread_id: "thread-1",
    provider: "claude",
    model: "opus",
    state,
    summary,
    updated_at: "2026-12-08T00:00:00Z",
  };
}

interface PendingRead {
  taskId: string;
  /** Server-side record as of the moment the read was issued. */
  snapshot: DaemonDelegateRun;
  resolve: () => void;
  reject: (err: unknown) => void;
}

/**
 * Wires the coalescer to the real workspace reducers the same way App.tsx does,
 * with a fake daemon whose reads stay pending until the test settles them.
 */
function harness(ids: readonly string[]) {
  let state: DaemonWorkspaceState = INITIAL_DAEMON_WORKSPACE;
  let seq = 0;
  for (const id of ids) state = upsertDaemonDelegate(state, run(id, "starting", null), ++seq);

  const server = new Map<string, DaemonDelegateRun>(ids.map((id) => [id, run(id, "starting", null)]));
  const pending: PendingRead[] = [];
  const active = new Map<string, number>();
  const peak = new Map<string, number>();
  let reads = 0;
  const errors: string[] = [];

  const fetchDelegate = (taskId: string) => {
    reads += 1;
    const now = (active.get(taskId) ?? 0) + 1;
    active.set(taskId, now);
    peak.set(taskId, Math.max(peak.get(taskId) ?? 0, now));
    const snapshot = { ...(server.get(taskId) as DaemonDelegateRun) };
    return new Promise<DaemonDelegateRun>((resolve, reject) => {
      const done = () => active.set(taskId, (active.get(taskId) ?? 1) - 1);
      pending.push({
        taskId,
        snapshot,
        resolve: () => {
          done();
          resolve(snapshot);
        },
        reject: (err) => {
          done();
          reject(err);
        },
      });
    });
  };

  const coalescer = createDelegateDetailCoalescer({
    fetchDelegate,
    onDelegate: (d, atSeq) => {
      state = applyAuthoritativeDelegate(state, d, atSeq);
    },
    onError: (taskId) => errors.push(taskId),
  });

  return {
    coalescer,
    get state() {
      return state;
    },
    get reads() {
      return reads;
    },
    peak,
    errors,
    pending,
    server,
    /** Mirror App.tsx: apply the live event now, then request coalesced details. */
    event(taskId: string, eventState: string, summary?: string) {
      const daemonState: DelegateState = eventState === "running" ? "working" : (eventState as DelegateState);
      server.set(taskId, run(taskId, daemonState, summary ?? null));
      const eventSeq = ++seq;
      const event: DaemonLiveEvent = {
        type: "delegate_state_changed",
        task_id: taskId,
        state: eventState,
        ...(summary !== undefined ? { summary } : {}),
      };
      state = applyDaemonLiveEvent(state, event, `evt-${eventSeq}`, eventSeq);
      coalescer.request(taskId, eventSeq);
    },
    /** Settle and remove every read currently pending (optionally filtered). */
    async settle(mode: "resolve" | "reject", filter: (r: PendingRead) => boolean = () => true) {
      const batch = pending.filter(filter);
      for (const r of batch) pending.splice(pending.indexOf(r), 1);
      for (const r of batch) (mode === "resolve" ? r.resolve() : r.reject(new Error("daemon unavailable")));
      await flush();
    },
  };
}

const ids = Array.from({ length: DELEGATE_COUNT }, (_, i) => `task-${i + 1}`);

describe("createDelegateDetailCoalescer", () => {
  it("replays 6 delegates x 4 burst transitions with <= 12 reads and 1 concurrent GET per task", async () => {
    const h = harness(ids);
    for (const [step, transition] of BURST.entries()) {
      for (const id of ids) {
        h.event(id, transition.state, `${id} step ${step + 1}`);
        // Live state is applied immediately, before any GET resolves.
        expect(h.state.delegates[id].state).toBe(transition.normalized);
        expect(h.state.delegates[id].summary).toBe(`${id} step ${step + 1}`);
      }
    }
    await flush();
    // Only the leading read per task is in flight; the other 3 events per task were coalesced.
    expect(h.reads).toBe(DELEGATE_COUNT);
    for (const id of ids) expect(h.coalescer.inFlight(id)).toBe(1);

    // The daemon finishes; trailing reads (issued after the leading ones settle) see this.
    h.server.forEach((record, id) => h.server.set(id, { ...record, summary: `${id} final report` }));

    // Leading reads carry the stale first-step snapshot; the sequence guard drops them.
    await h.settle("resolve");
    for (const id of ids) {
      expect(h.state.delegates[id].state).toBe("completed");
      expect(h.state.delegates[id].summary).toBe(`${id} step ${BURST.length}`);
    }
    // Exactly one trailing read per task was scheduled.
    expect(h.reads).toBe(MAX_COALESCED_READS);

    await h.settle("resolve");

    expect(h.reads).toBeLessThanOrEqual(MAX_COALESCED_READS);
    expect(h.reads).toBeLessThan(UNCOALESCED_READS);
    for (const id of ids) {
      expect(h.peak.get(id)).toBe(1);
      expect(h.coalescer.inFlight(id)).toBe(0);
      expect(h.state.delegates[id]).toMatchObject({ state: "completed", summary: `${id} final report` });
    }
    expect(h.pending).toHaveLength(0);
  });

  it("confirms terminal details from the newest refresh when a read is delayed past later events", async () => {
    const h = harness(["task-1"]);
    h.event("task-1", "starting", "booting");
    await flush();
    expect(h.reads).toBe(1);

    // Events keep arriving while the leading read is delayed.
    h.event("task-1", "running", "halfway");
    h.event("task-1", "completed", "all done");
    await flush();
    expect(h.reads).toBe(1);
    expect(h.state.delegates["task-1"].state).toBe("completed");

    // Delayed leading read returns "starting"; it must not regress live state.
    await h.settle("resolve");
    expect(h.state.delegates["task-1"]).toMatchObject({ state: "completed", summary: "all done" });
    expect(h.reads).toBe(2);

    // A newer event lands while the trailing read is in flight: one more trailing read.
    h.event("task-1", "failed", "post-check failed");
    await h.settle("resolve");
    expect(h.state.delegates["task-1"].state).toBe("failed");
    expect(h.reads).toBe(3);

    await h.settle("resolve");
    expect(h.state.delegates["task-1"]).toMatchObject({ state: "failed", summary: "post-check failed" });
    expect(h.reads).toBe(3);
    expect(h.peak.get("task-1")).toBe(1);
    expect(h.coalescer.inFlight("task-1")).toBe(0);
  });

  it("keeps state and still runs the trailing read when the leading read fails", async () => {
    const h = harness(ids);
    for (const transition of BURST) for (const id of ids) h.event(id, transition.state);
    await flush();

    await h.settle("reject");
    expect(h.errors).toHaveLength(DELEGATE_COUNT);
    for (const id of ids) expect(h.state.delegates[id].state).toBe("completed");
    expect(h.reads).toBe(MAX_COALESCED_READS);

    await h.settle("resolve");
    for (const id of ids) {
      expect(h.state.delegates[id].state).toBe("completed");
      expect(h.coalescer.inFlight(id)).toBe(0);
      expect(h.peak.get(id)).toBe(1);
    }
    expect(h.reads).toBe(MAX_COALESCED_READS);
  });

  it("does not wedge after the trailing read fails: the next event starts a fresh read", async () => {
    const h = harness(["task-1"]);
    h.event("task-1", "starting");
    h.event("task-1", "completed", "done");
    await flush();
    await h.settle("reject");
    await h.settle("reject");
    expect(h.errors).toEqual(["task-1", "task-1"]);
    expect(h.coalescer.inFlight("task-1")).toBe(0);
    expect(h.state.delegates["task-1"]).toMatchObject({ state: "completed", summary: "done" });

    h.event("task-1", "completed", "done (confirmed)");
    await flush();
    expect(h.coalescer.inFlight("task-1")).toBe(1);
    await h.settle("resolve");
    expect(h.state.delegates["task-1"]).toMatchObject({ state: "completed", summary: "done (confirmed)" });
    expect(h.reads).toBe(3);
  });

  it("treats a synchronously throwing fetch as a failed read", async () => {
    const onError = vi.fn();
    const onDelegate = vi.fn();
    const fetchDelegate = vi
      .fn<(id: string) => Promise<DaemonDelegateRun>>()
      .mockImplementationOnce(() => {
        throw new Error("boom");
      })
      .mockImplementation(async (id) => run(id, "completed", "ok"));
    const c = createDelegateDetailCoalescer({ fetchDelegate, onDelegate, onError });
    c.request("task-1", 1);
    c.request("task-1", 2);
    await flush();
    expect(onError).toHaveBeenCalledWith("task-1", expect.any(Error), 1);
    expect(onDelegate).toHaveBeenCalledWith(run("task-1", "completed", "ok"), 2);
    expect(fetchDelegate).toHaveBeenCalledTimes(2);
    expect(c.inFlight("task-1")).toBe(0);
  });

  it("drops in-flight results and stops reading after dispose", async () => {
    const h = harness(["task-1"]);
    h.event("task-1", "starting");
    h.event("task-1", "completed", "done");
    await flush();
    const before = h.state;
    h.coalescer.dispose();
    await h.settle("resolve");
    expect(h.state).toBe(before);
    expect(h.reads).toBe(1);
    h.event("task-1", "failed");
    await flush();
    expect(h.reads).toBe(1);
  });
});
