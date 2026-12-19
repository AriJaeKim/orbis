import { renderToStaticMarkup } from "react-dom/server";
import {
  INITIAL_DAEMON_WORKSPACE, reconcileThreadsSnapshot,
  type DaemonWorkspaceState,
} from "../prompterShell";
import type { DaemonThreadRecord } from "../daemonApi";
import { describe, expect, it } from "vitest";
import { ThreadsWorkspaceDrawer } from "../ThreadsWorkspace";
import {
  MAIN_CONSOLE_THREAD_ID,
  MAIN_CONSOLE_THREAD_TITLE,
  compareThreadsDesc,
  fromDaemonThreads,
  groupThreadsByParent,
  isMainConsoleThread,
  resolveSelectedThreadId,
} from "../threadsWorkspaceModel";

const NOW = 1_765_000_000;

const WIRE_THREADS = [
  {
    id: "thr_newer",
    title: "Newer work",
    provider: "claude",
    model: "m",
    created_at: "2026-12-10T10:00:00Z",
    updated_at: "2026-12-10T12:00:00Z",
    messages: [],
  },
  {
    id: MAIN_CONSOLE_THREAD_ID,
    title: "Main Orchestrator",
    provider: "bonsai",
    model: "bonsai-2.5-27b",
    created_at: "2026-12-01T10:00:00Z",
    updated_at: "2026-12-01T10:00:00Z",
    messages: [],
    role: "main",
  },
];

describe("Main Console thread", () => {
  it("is detected by id or role", () => {
    expect(isMainConsoleThread({ id: MAIN_CONSOLE_THREAD_ID })).toBe(true);
    expect(isMainConsoleThread({ id: "x", role: "main" })).toBe(true);
    expect(isMainConsoleThread({ id: "x", role: "project_feed" })).toBe(false);
    expect(isMainConsoleThread(null)).toBe(false);
  });

  it("is titled Main Console and sorts first even when older", () => {
    const views = fromDaemonThreads(WIRE_THREADS);
    const main = views.find((v) => v.id === MAIN_CONSOLE_THREAD_ID);
    expect(main?.title).toBe(MAIN_CONSOLE_THREAD_TITLE);
    expect(main?.isMain).toBe(true);
    expect([...views].sort(compareThreadsDesc)[0].id).toBe(MAIN_CONSOLE_THREAD_ID);
    expect(groupThreadsByParent(views)[0].thread.id).toBe(MAIN_CONSOLE_THREAD_ID);
  });

  it("renders a Main pill only on the Main Console row", () => {
    const html = renderToStaticMarkup(
      <ThreadsWorkspaceDrawer
        threads={fromDaemonThreads(WIRE_THREADS)}
        selectedThreadId={MAIN_CONSOLE_THREAD_ID}
        nowEpochS={NOW}
        onSelectThread={() => undefined}
        onCreateThread={() => undefined}
      />,
    );
    expect(html.match(/data-main-pill="true"/g)?.length).toBe(1);
    expect(html).toContain("Main Console");
    expect(html).not.toContain("Main Orchestrator");
    expect(html.indexOf("Main Console")).toBeLessThan(html.indexOf("Newer work"));
  });

  it("selects Main Console by default and when the active thread disappears", () => {
    const ids = ["thr_newer", MAIN_CONSOLE_THREAD_ID];
    expect(resolveSelectedThreadId(null, ids)).toBe(MAIN_CONSOLE_THREAD_ID);
    expect(resolveSelectedThreadId("thr_newer", ids)).toBe("thr_newer");
    expect(resolveSelectedThreadId("thr_deleted", ids)).toBe(MAIN_CONSOLE_THREAD_ID);
    expect(resolveSelectedThreadId("thr_deleted", ["thr_a", "thr_b"])).toBe("thr_a");
    expect(resolveSelectedThreadId(null, [])).toBeNull();
  });
});

describe("reconcileThreadsSnapshot", () => {
  const wire = (id: string) => ({ ...WIRE_THREADS[0], id }) as unknown as DaemonThreadRecord;
  const summary = (id: string) => ({ ...WIRE_THREADS[0], id, pinned: false, starred: false, archived: false, message_count: 64 });

  it("keeps local edits, new threads and deletions while applying unrelated metadata", () => {
    const active = { ...wire("active"), clear_events: [{ cleared_at: "now", cleared_count: 10, handoff_message_id: "h" }],
      messages: [{ id: "m", content: "loaded", role: "user" as const, created_at: "now" }] };
    const prev = { ...INITIAL_DAEMON_WORKSPACE, selectedThreadId: active.id, threads: {
      active, edited: { ...wire("edited"), title: "Local", pinned: true }, created: wire("created"),
    } };
    const next = reconcileThreadsSnapshot(prev, [summary("deleted"), summary("edited"),
      { ...summary("active"), starred: true }, { ...summary("archive"), archived: true, message_count: null }],
      true, new Set(["deleted", "edited", "created"]));
    expect(next.threads.deleted).toBeUndefined();
    expect(next.threads.edited).toBe(prev.threads.edited);
    expect(next.threads.created).toBe(prev.threads.created);
    expect(next.threads.active.messages).toBe(active.messages);
    expect(next.threads.active.clear_events).toBe(active.clear_events);
    expect(fromDaemonThreads([next.threads.active, next.threads.archive])).toMatchObject([
      { id: "active", starred: true, messageCount: 64 }, { id: "archive", archived: true, messageCount: null },
    ]);
  });

  it("prunes vanished threads and falls back to Main Console when the active thread disappears", () => {
    const prev: DaemonWorkspaceState = {
      ...INITIAL_DAEMON_WORKSPACE,
      threads: { thr_gone: wire("thr_gone"), [MAIN_CONSOLE_THREAD_ID]: wire(MAIN_CONSOLE_THREAD_ID) },
      selectedThreadId: "thr_gone",
    };
    const next = reconcileThreadsSnapshot(prev, [summary(MAIN_CONSOLE_THREAD_ID), summary("thr_kept")]);
    expect(Object.keys(next.threads).sort()).toEqual([MAIN_CONSOLE_THREAD_ID, "thr_kept"]);
    expect(next.threads.thr_gone).toBeUndefined();
    expect(next.selectedThreadId).toBe(MAIN_CONSOLE_THREAD_ID);
  });
});
