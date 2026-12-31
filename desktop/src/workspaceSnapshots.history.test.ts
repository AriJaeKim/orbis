import { describe, expect, it } from "vitest";
import { INITIAL_DAEMON_WORKSPACE } from "./prompterShell";
import type { DaemonThreadPage } from "./daemonApi";
import {
  applyHistoryAppend, applyHistoryPage, applyWorkspaceEvent, AUTOMATIC_OVERLAP_MESSAGES, extendHistory, type WorkspaceHistory,
} from "./workspaceSnapshots";

function page(start: number, end: number, id = "a"): DaemonThreadPage {
  return {
    thread: {
      id, title: id, model: "auto", provider: "auto", created_at: "", updated_at: "",
      messages: Array.from({ length: end - start + 1 }, (_, index) => ({
        id: String(start + index), role: "user", created_at: "", content: String(start + index),
      })),
    },
    older_cursor: start > 1 ? "before-" + start : null, has_more: start > 1,
  };
}

function initial(): WorkspaceHistory {
  return { workspace: { ...INITIAL_DAEMON_WORKSPACE, selectedThreadId: "a" }, pages: {}, recent: [] };
}

describe("bounded workspace history", () => {
  it("replaces a real gap on retry and never keeps an expired older cursor", () => {
    const loaded = extendHistory(applyHistoryPage(initial(), page(30, 49)), page(2, 29), false);
    const gap = applyHistoryPage(loaded, page(60, 79));
    expect(gap.pages.a.refreshNeeded).toBe(true);
    expect(gap.workspace.threads.a.messages).toHaveLength(48);
    const replaced = applyHistoryPage(gap, page(60, 79), true);
    expect(replaced.workspace.threads.a.messages).toEqual(page(60, 79).thread.messages);
    expect(replaced.pages.a).toEqual({ cursor: "before-60", hasMore: true, loading: false });
    const expired = applyHistoryPage(loaded, page(32, 51), true);
    expect(expired.pages.a.cursor).toBe("before-32");
  });

  it("rolls automatic history only at an actual page boundary and retires persisted deltas", () => {
    let state = initial();
    for (let i = 1; i < 300; ++i) {
      state.workspace.streamingMessages = { a: { [i]: String(i), other: "still running" } };
      state = applyHistoryPage(state, page(i, i + 19));
      const messages = state.workspace.threads.a.messages;
      expect(messages.length).toBeLessThanOrEqual(20 + AUTOMATIC_OVERLAP_MESSAGES);
      expect(state.pages.a.cursor).toBe(messages[0].id === "1" ? null : "before-" + messages[0].id);
      expect(messages[messages.length - 1].id).toBe(String(i + 19));
      expect(state.workspace.streamingMessages.a).toEqual({ other: "still running" });
    }
  });

  it("keeps manually loaded rows, attachments and their cursor through rollover and gap recovery", () => {
    let state = applyHistoryPage(initial(), page(30, 49));
    const earlier = page(2, 29);
    earlier.thread.messages[0].metadata = { upload_ids: ["image"] };
    state = extendHistory(state, earlier, false);
    for (let i = 31; i <= 50 + AUTOMATIC_OVERLAP_MESSAGES; i++) {
      state = applyHistoryPage(state, page(i, i + 19));
    }
    expect(state.pages.a.gapCursor).toBeUndefined();
    state = applyHistoryPage(state, page(115, 134));
    expect(state.pages.a.cursor).toBe("before-2");
    expect(state.pages.a.gapCursor).toBe("before-115");
    expect(state.workspace.threads.a.messages[0].metadata).toEqual({ upload_ids: ["image"] });
    expect(state.workspace.threads.a.messages.length).toBe(68);
    state = extendHistory(state, page(90, 114), true);
    expect(state.pages.a.gapCursor).toBe("before-90");
    state = extendHistory(state, page(1, 89), true);
    expect(state.pages.a.gapCursor).toBeUndefined();
    expect(state.pages.a.cursor).toBe("before-2");
    expect(state.workspace.threads.a.messages.map(m => m.id)).toEqual(page(2, 134).thread.messages.map(m => m.id));
  });

  it("retains the older cursor and concurrent rows when a receipt extends a previous snapshot", () => {
    let state = applyHistoryPage(initial(), page(12, 24));
    state = applyHistoryPage(state, page(15, 25));
    const receipt = page(12, 24).thread;
    receipt.messages.push(page(26, 26).thread.messages[0]);
    state = applyHistoryAppend(state, receipt);
    expect(state.workspace.threads.a.messages).toEqual(page(12, 26).thread.messages);
    expect(state.pages.a.cursor).toBe("before-12");
    expect(state.pages.a.hasMore).toBe(true);
  });

  it("releases finished inactive streams without discarding pending text or mutating the prior state", () => {
    const { workspace } = initial();
    workspace.streamingMessages = { b: { m: "finished", other: "pending" } };
    const event = { type: "thread_message_delta", thread_id: "b", message_id: "m", delta: "", done: true } as const;
    const next = applyWorkspaceEvent(workspace, { event, id: "event", eventName: "message" });
    expect(workspace.streamingMessages.b.m).toBe("finished");
    expect(next.streamingMessages.b).toEqual({ other: "pending" });
    expect(applyWorkspaceEvent(next, { event: { ...event, message_id: "other" }, eventName: "message", id: "last" }).streamingMessages).toEqual({});
  });

  it("evicts inactive details and paging together without losing edits or stealing selection", () => {
    let state = applyHistoryPage(initial(), page(3, 12));
    state.workspace.threads.a.title = "edited";
    state.workspace.threads.a.starred = true;
    state.workspace.threads.a.message_count = 123;
    state.workspace.threads.a.traces = ["large"];
    for (const id of ["b", "c", "d", "e"]) {
      state.workspace.selectedThreadId = id;
      state = applyHistoryPage(state, page(2, 12, id));
    }
    expect(state.workspace.threads.a).toMatchObject({ title: "edited", starred: true, messages: [], message_count: 123 });
    expect(state.workspace.threads.a.traces).toBeUndefined();
    expect(state.pages.a).toBeUndefined();
    state = applyHistoryPage(state, page(10, 14));
    expect(state.workspace.selectedThreadId).toBe("e");
    expect(state.workspace.threads.e.messages).toHaveLength(11);
    expect(state.workspace.threads.a.title).toBe("edited");
    expect(state.pages.a.cursor).toBe("before-10");
    expect(Object.keys(state.pages)).toHaveLength(4);
  });
});
