// @vitest-environment jsdom
import { expect, it, vi } from "vitest";
import { createRoot } from "react-dom/client";
import { flushSync } from "react-dom";
import { ProjectThreads } from "./App";
import { projectFromDaemon, projectToDaemon } from "./daemonPersistence";
import { fromDaemonThreads, threadPinRank } from "./threadsWorkspaceModel";

it("opens the daemon-owned project thread and keeps its ID out of writes", () => {
  const project = projectFromDaemon({ id: "demo", name: "Demo", orchestrator_thread_id: "proj_demo", mainThreadId: "old" })!;
  expect(projectToDaemon(project)).not.toHaveProperty("orchestrator_thread_id");
  const host = document.createElement("div");
  const root = createRoot(host);
  const open = vi.fn();
  flushSync(() => root.render(<ProjectThreads projects={[project]} mode="pro" onOpen={open} />));
  host.querySelector("button")!.click();
  expect(open).toHaveBeenCalledWith("proj_demo");
  root.unmount();
});

it("ranks project feeds ahead of pinned chats and below Main", () => {
  const rows = fromDaemonThreads([
    { id: "chat", project_id: "demo", pinned: true },
    { id: "proj_demo", project_id: "demo", role: "project_feed" },
    { id: "main-console" },
  ], []).sort((a, b) => threadPinRank(b) - threadPinRank(a));
  expect(rows.map(t => t.id)).toEqual(["main-console", "proj_demo", "chat"]);
  expect(rows[1].orchestratorProject).toBe("demo");
});
