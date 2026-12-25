import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { HostBadge } from "./HostBadge";
import { SubagentInspectorDrawer } from "./components/SubagentInspectorDrawer";
import { OrchestratorPage } from "./components/orchestrator-page/OrchestratorPage";
import { SideChatsStrip, formatSideChatTooltip, type SideChatItem } from "./components/orchestrator-page/SideChatsStrip";
import { buildSubagentInspectorTree } from "./components/subagentTreeAdapter";
import type { DaemonDelegateRun } from "./daemonApi";
import { parseSummaryPage } from "./daemonThreadSummaries";
import { ThreadRow } from "./ThreadsWorkspaceRows";
import { fromDaemonThreads } from "./threadsWorkspaceModel";

const at = "2026-12-01T00:00:00Z";
const local = {
  id: "thread_1", title: "Local", provider: "codex", model: "test", created_at: at, updated_at: at,
  message_count: 1, host_name: "desk",
};
const link = {
  id: "delegate:del_1", source: "delegate", delegate_id: "del_1", parent_thread_id: "thread_1",
  title: "Linked", provider: "codex", model: "test", updated_at: at, host_name: "office",
};
const remote: DaemonDelegateRun = {
  id: "del_2", parent_thread_id: "thread_1", title: "Remote", provider: "codex", model: "test",
  state: "working", updated_at: at, host_name: "office",
};
const badge = (name: string) => `data-host-name="${name}"`;
const page = (threads: unknown[]) => ({ schema_version: 1, threads, next_cursor: null, has_more: false });

describe("computer labels", () => {
  it("keeps local and remote names from thread summaries and rejects other types", () => {
    const parsed = parseSummaryPage(page([local, link]), undefined, () => true);
    expect(parsed.threads.map(row => row.host_name)).toEqual(["desk", "office"]);
    for (const row of [local, link]) {
      expect(() => parseSummaryPage(page([{ ...row, host_name: 7 }]), undefined, () => true)).toThrow();
    }
  });

  it.each(["text", "cards"] as const)("shows the computer on local and remote %s rows", density => {
    const rows = fromDaemonThreads([local], [remote]);
    expect(rows.map(row => row.hostName)).toEqual(["desk", "office"]);
    for (const thread of rows) {
      const html = renderToStaticMarkup(<ThreadRow
        thread={thread} selected={false} isChild={false} nowEpochS={0} onSelect={() => {}} density={density} />);
      expect(html).toContain(badge(thread.hostName ?? "missing"));
    }
  });

  it("uses the delegate's computer when its thread record has none", () => {
    const rows = fromDaemonThreads([{ ...local, id: "del_2", host_name: undefined }], [remote]);
    expect(rows[0].hostName).toBe("office");
  });

  it("shows the computer on running agents", () => {
    const root = buildSubagentInspectorTree({ ...local, messages: [] }, {}, [remote]);
    const html = renderToStaticMarkup(<SubagentInspectorDrawer open root={root} onClose={() => {}} />);
    expect(html).toContain(badge("desk"));
    expect(html).toContain(badge("office"));
  });

  it("shows the computer on side chats and in the open thread's header", () => {
    const item: SideChatItem = { id: "del_2", title: "Remote", kind: "subagent", status: "working", hostName: "office" };
    expect(renderToStaticMarkup(<SideChatsStrip items={[item]} onSelect={() => {}} />)).toContain(badge("office"));
    expect(formatSideChatTooltip(item)).toContain("on office");
    const header = (props: object) => renderToStaticMarkup(
      <OrchestratorPage state={{ status: "idle", model: "test" }} entries={[]} {...props} />).split("</header>")[0];
    expect(header({ routeThread: local })).toContain(badge("desk"));
    expect(header({ sideChats: [item], activeSideChatId: "del_2" })).toContain(badge("office"));
    expect(header({})).not.toContain("data-host-name");
  });

  it("escapes names and shows nothing for an unnamed computer", () => {
    expect(renderToStaticMarkup(<HostBadge name="<b>" />)).not.toContain("<b>");
    expect(renderToStaticMarkup(<HostBadge />)).toBe("");
  });
});
