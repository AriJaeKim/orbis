import { expect, it } from "vitest";
import { buildSubagentInspectorTree, countWorkingSubagents } from "./subagentTreeAdapter";

it.each([
  ["blocked", "failed"],
  ["no_change", "completed"],
  ["continued", "completed"],
] as const)("renders %s as terminal", (state, status) => {
  const delegates = [{
    id: "child", parent_thread_id: "parent", provider: "codex", model: "test", state,
    started_at: "2026-12-01T00:00:00Z", updated_at: "2026-12-01T00:00:03Z",
  }];
  const tree = buildSubagentInspectorTree(null, {}, delegates);
  expect(tree?.children?.[0]).toMatchObject({ status, canStop: false, elapsedMs: 3000 });
  expect(tree?.status).toBe(status);
  expect(countWorkingSubagents(delegates)).toBe(0);
});
