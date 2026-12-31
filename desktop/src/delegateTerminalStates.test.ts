import { expect, it } from "vitest";
import { applyDaemonLiveEvent, INITIAL_DAEMON_WORKSPACE } from "./prompterShell";
import { fromDaemonDelegateRun, fromDaemonThreadSummary } from "./threadsWorkspaceModel";

it.each([
  ["blocked", "failed"],
  ["no_change", "completed"],
  ["continued", "completed"],
] as const)("keeps %s from SSE and projects it as %s in the workspace", (state, runState) => {
  const next = applyDaemonLiveEvent({
    ...INITIAL_DAEMON_WORKSPACE,
    delegates: {
      d1: {
        id: "d1", parent_thread_id: "t1", provider: "codex", model: "astra",
        state: "working", updated_at: "2026-12-15T12:00:00Z",
      },
    },
  }, { type: "delegate_state_changed", task_id: "d1", state, summary: "Final result" });

  expect(next.delegates.d1).toMatchObject({ state, summary: "Final result" });
  expect(fromDaemonDelegateRun(next.delegates.d1)?.runState).toBe(runState);
  expect(fromDaemonThreadSummary({ id: "t1", run_state: state })?.runState).toBe(runState);
});
