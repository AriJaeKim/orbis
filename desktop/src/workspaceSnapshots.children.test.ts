import { expect, it, vi } from "vitest";
import { getDaemonThread, getDaemonThreadPage, listDaemonThreads } from "./daemonThreads";
import { readWorkspaceSummaries } from "./workspaceSnapshots";
import { buildSubagentInspectorTree } from "./components/subagentTreeAdapter";
import { parseSummaryPage } from "./daemonThreadSummaries";
import { INITIAL_DAEMON_WORKSPACE, reconcileThreadsSnapshot } from "./prompterShell";
import { fromDaemonThreads, resolveSelectedThreadId } from "./threadsWorkspaceModel";
import { isValidResourceId } from "./browserDaemonTransport";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke, isTauri: () => true }));

const t3 = {
  id: "t3:thread:delegated-task:x%3A1", source: "t3", parent_thread_id: "t3:main",
  title: "Read code", model: null, provider: null, updated_at: 1,
} as const;
const delegate = {
  id: "delegate:run1", source: "delegate", delegate_id: "run1", parent_thread_id: "main-console",
  title: "Check results", status: "working", provider: "codex", model: "test", updated_at: "2026-12-19T00:00:00Z",
} as const;
const native = {
  id: "main-console", title: "Console", provider: "codex", model: "test",
  created_at: delegate.updated_at, updated_at: delegate.updated_at, message_count: null,
};
function parse(...threads: unknown[]) {
  return parseSummaryPage({ schema_version: 1, threads, next_cursor: null, has_more: false }, undefined, isValidResourceId);
}

it.each([t3, delegate])("inspects $source without a transcript or native fallback", child => {
  const node = buildSubagentInspectorTree(child, { [child.id]: child }, []);
  expect(node).toMatchObject({ id: child.id, name: child.title, canStop: false });
  expect(node?.logs).toBeUndefined();
  expect(node?.brief).toBeUndefined();
  expect(resolveSelectedThreadId(child.id, [child.id])).toBeNull();
  expect(resolveSelectedThreadId(child.id, [child.id, native.id])).toBe(native.id);
});

it("keeps both projections on the unpaged list and rejects native reads before IPC", async () => {
  invoke.mockReset().mockResolvedValueOnce([{ ...native, messages: [] }, t3, delegate]);
  const rows = await listDaemonThreads();
  expect(rows.slice(1)).toEqual([t3, delegate]);
  for (const child of [t3, delegate]) {
    await expect(getDaemonThreadPage(child.id)).rejects.toMatchObject({ code: "invalid_input" });
    await expect(getDaemonThread(child.id)).rejects.toMatchObject({ code: "invalid_input" });
  }
  expect(invoke.mock.calls).toEqual([["daemon_list_threads"]]);
});

it("keeps child-only scans unselected and only reads metadata", async () => {
  invoke.mockReset().mockResolvedValueOnce({
    schema_version: 1, threads: [t3, delegate], next_cursor: null, has_more: false,
  });
  const { rows, error } = await readWorkspaceSummaries(() => true);
  expect(error).toBeNull();
  const workspace = reconcileThreadsSnapshot(INITIAL_DAEMON_WORKSPACE, rows);
  expect(workspace.selectedThreadId).toBeNull();
  expect(workspace.threads).toEqual({});
  expect(workspace.childLinks).toEqual([t3, delegate]);
  expect(buildSubagentInspectorTree(null, {}, [], false, workspace.childLinks)?.children).toMatchObject([
    { id: t3.id, status: "waiting" }, { id: delegate.id, status: "working", canStop: false },
  ]);
  expect(invoke.mock.calls).toEqual([["daemon_list_thread_summaries", { cursor: null }]]);
});

it("retains child links separately from loaded native history across scans", () => {
  const loaded = { ...native, messages: [{ id: "m", role: "assistant" as const, content: "result", created_at: native.updated_at }] };
  const prev = { ...INITIAL_DAEMON_WORKSPACE, threads: { [native.id]: loaded }, selectedThreadId: native.id };
  const next = reconcileThreadsSnapshot(prev, parse(t3, delegate, native).threads);
  expect(Object.keys(next.threads)).toEqual([native.id]);
  expect(next.threads[native.id].messages).toBe(loaded.messages);
  expect(next.selectedThreadId).toBe(native.id);
  expect(next.childLinks?.map(link => link.id)).toEqual([t3.id, delegate.id]);
  const root = buildSubagentInspectorTree(next.threads[native.id], next.threads, [], false, next.childLinks);
  expect(root?.summary).toBe("result");
  expect(root?.children?.map(node => node.id).sort()).toEqual([delegate.id, t3.id]);
  expect(reconcileThreadsSnapshot(next, [], false).childLinks).toEqual(next.childLinks);
  expect(reconcileThreadsSnapshot(next, [parse(native).threads[0]]).childLinks).toEqual([]);
});

it("keeps links read-only with lineage and prefers a full delegate over its projection", () => {
  const views = fromDaemonThreads([t3, delegate]);
  expect(views).toMatchObject([
    { id: t3.id, parentThreadId: t3.parent_thread_id, persisted: false, messageCount: null },
    { id: delegate.id, parentThreadId: native.id, persisted: false, runState: "working" },
  ]);
  const run = { ...delegate, id: "run1", state: "completed" as const, summary: "Done" };
  expect(fromDaemonThreads([delegate], [run]).map(view => view.id)).toEqual([run.id]);
  const root = buildSubagentInspectorTree(null, {}, [run], false, [delegate]);
  expect(root?.children).toMatchObject([{ id: run.id, summary: "Done", status: "completed" }]);
});

it("also renders legacy mixed lists and keeps loaded content over a matching link", () => {
  const mixed = buildSubagentInspectorTree(null, { [t3.id]: t3, [delegate.id]: delegate }, []);
  expect(mixed?.children?.map(node => node.id)).toEqual([t3.id, delegate.id]);
  const detail = {
    ...native, ...t3, model: "test", provider: "codex", updated_at: native.updated_at,
    messages: [{ id: "m", role: "assistant" as const, content: "retained", created_at: native.updated_at }],
  };
  const tree = buildSubagentInspectorTree(null, { [t3.id]: detail }, [], false, [t3]);
  expect(tree?.children).toMatchObject([{ id: t3.id, summary: "retained", logs: ["[assistant] retained"] }]);
});

it.each([
  { ...delegate, delegate_id: "mismatch" }, { ...delegate, parent_thread_id: "../bad" },
  { ...t3, id: "t3:bad%2Fid" }, { ...t3, parent_thread_id: "native" }, { ...t3, source: "delegate" },
  { ...t3, messages: [] }, { ...t3, parent_thread_id: t3.id },
])("rejects invalid child metadata %#", row => {
  expect(() => parse(row)).toThrow();
});
