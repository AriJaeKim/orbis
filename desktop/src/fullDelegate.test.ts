import { describe, expect, it } from "vitest";
import { hydrateDaemonDelegatesSnapshot, applyAuthoritativeDelegate, INITIAL_DAEMON_WORKSPACE } from "./prompterShell";
import type { DaemonDelegateRun } from "./daemonThreads";

const run = (over: Partial<DaemonDelegateRun>): DaemonDelegateRun => ({
  id: "d1", state: "completed", summary: "short…", summary_truncated: true, updated_at: "2026-12-23T00:00:00Z", ...over,
} as DaemonDelegateRun);

describe("full delegate summaries", () => {
  it("keeps a full summary while the listed run is unchanged, then takes the new one", () => {
    let state = hydrateDaemonDelegatesSnapshot(INITIAL_DAEMON_WORKSPACE, [run({})], 1);
    expect(state.delegates.d1.summary_truncated).toBe(true);
    state = applyAuthoritativeDelegate(state, run({ summary: "the whole summary", summary_truncated: undefined }), 1);
    state = hydrateDaemonDelegatesSnapshot(state, [run({})], 2);
    expect(state.delegates.d1.summary).toBe("the whole summary");
    expect(state.delegates.d1.summary_truncated).toBe(false);
    state = hydrateDaemonDelegatesSnapshot(state, [run({ summary: "newer…", updated_at: "2026-12-23T00:01:00Z" })], 3);
    expect(state.delegates.d1.summary).toBe("newer…");
    expect(state.delegates.d1.summary_truncated).toBe(true);
  });
});
