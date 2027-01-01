// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { ThreadsWorkspaceDrawer } from "../../ThreadsWorkspace";
import type { ThreadSummaryView } from "../../threadsWorkspaceModel";
import { OrchestratorPage } from "../orchestrator-page/OrchestratorPage";
import { SubagentInspectorDrawer } from "../SubagentInspectorDrawer";
import { LiveChatComposerView } from "./LiveChatComposerPanel";
import { createInitialLiveChatState } from "./liveChatState";
import { ChatTarget } from "./ChatTarget";
import { WorkbenchChatContext } from "./WorkbenchChatContext";
import type { ChatMessage } from "./types";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

const thread = { id: "a", title: "Build", provider: "codex", model: "model-a", effort: "high",
  created_at: "", updated_at: "", messages: [], host_name: "PC A" };

it("inspects the same destination on both composers without dispatching or leaking across threads", () => {
  const page = (id: string) => <OrchestratorPage state={{ status: "idle", model: thread.model }}
    entries={[]} routeThread={{ ...thread, id, title: id === "a" ? "Build" : "Review", host_name: "PC " + id.toUpperCase() }}
    activeSideChatId={id} onSendPrompt={vi.fn()} />;
  const view = render(page("a"));
  const inspect = () => {
    const target = screen.getByLabelText("Chat target");
    fireEvent.click(target.querySelector("summary")!);
    for (const value of ["Build", "PC A", "Thread · a", "model-a"]) expect(target.textContent).toContain(value);
  };
  const prompt = () => screen.getByLabelText<HTMLTextAreaElement>("Prompt");
  fireEvent.change(prompt(), { target: { value: "keep me" } });
  fireEvent.paste(prompt(), { clipboardData: { files: [new File(["x"], "plan.txt", { type: "text/plain" })] } });
  inspect();
  view.rerender(page("b"));
  expect(screen.getByLabelText("Chat target").textContent).toContain("PC B");
  expect(prompt().value).toBe("");
  expect(screen.queryByLabelText("Remove plan.txt")).toBeNull();
  view.rerender(page("a"));
  expect(prompt().value).toBe("keep me");
  expect(screen.getByLabelText("Remove plan.txt")).toBeTruthy();
  view.rerender(<OrchestratorPage state={{ status: "idle", model: "auto" }} entries={[]} routeThread={thread}
    activeSideChatId="b" sideChats={[{ id: "b", kind: "thread", status: "idle", title: "Review token=private", hostName: "PC B" }]} />);
  const target = screen.getByLabelText("Chat target");
  expect(target.textContent).toContain("PC B");
  expect(target.textContent).not.toMatch(/private|PC A|model-a/);
  expect(target.textContent).toContain("[REDACTED]");
  view.unmount();

  const send = vi.fn(), stop = vi.fn();
  const live = (id: string) => <WorkbenchChatContext.Provider value={{ live: true, thread }}>
    <LiveChatComposerView recordedThread state={createInitialLiveChatState(id, { draft: "draft", streamingRunId: "run" })}
      dispatch={vi.fn()} onSend={send} onCancelRun={stop} />
  </WorkbenchChatContext.Provider>;
  const workbench = render(live("a"));
  inspect();
  fireEvent.keyDown(prompt(), { key: "Enter", repeat: true });
  fireEvent.keyDown(prompt(), { key: "Enter", isComposing: true });
  fireEvent.keyDown(prompt(), { key: "Enter", shiftKey: true });
  expect(send).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: "Queue" }));
  fireEvent.keyDown(prompt(), { key: "Enter", ctrlKey: true });
  expect(send.mock.calls.map(call => call[1])).toEqual(["queue", "steer"]);
  fireEvent.click(screen.getByRole("button", { name: "Stop waiting" }));
  expect(stop).toHaveBeenCalledTimes(1);
  workbench.rerender(live("b"));
  expect(screen.getByLabelText("Chat target").textContent).not.toContain("PC A");
});

it.each(["RSA PRIVATE KEY", "PGP PRIVATE KEY BLOCK"].flatMap(kind =>
  [true, false].map(complete => ({ kind, complete }))))("redacts $kind in text, titles and logs (complete=$complete)", ({ kind, complete }) => {
  const lines = ["before", "-----BEGIN " + kind + "-----", "SYNTHETIC_PRIVATE_MATERIAL",
    ...(complete ? ["-----END " + kind + "-----", "after"] : [])];
  const text = lines.join("\n");
  const view = render(<>
    <ChatTarget title={text} id={text} route={text} host={text} />
    <SubagentInspectorDrawer open root={{ ...thread, name: "Build", status: "working", logs: lines }}
      selectedId="a" onClose={vi.fn()} />
  </>);
  const target = screen.getByLabelText("Chat target");
  expect(target.querySelector("strong")?.title).toContain("[REDACTED]");
  expect(screen.getByLabelText("Selected subagent details").textContent).toContain("[REDACTED]");
  expect(view.container.innerHTML).not.toMatch(/SYNTHETIC_PRIVATE_MATERIAL|PRIVATE KEY/);
  if (complete) expect(target.textContent).toContain("after");
});

it("keeps the pending Stop on the selected agent when moving between detail and list", async () => {
  vi.spyOn(window, "confirm").mockReturnValue(true);
  let finish!: () => void;
  const stop = vi.fn(() => new Promise<void>(resolve => { finish = resolve; }));
  render(<SubagentInspectorDrawer open root={{ ...thread, name: "Build", status: "working", canStop: true, hostName: "PC A" }}
    onClose={vi.fn()} onStop={stop} />);
  fireEvent.click(screen.getByRole("button", { name: "Inspect Build" }));
  const detail = within(screen.getByLabelText("Selected subagent details"));
  expect(detail.getByText("PC A")).toBeTruthy();
  fireEvent.click(detail.getByRole("button", { name: "Stop Build" }));
  fireEvent.click(screen.getByRole("button", { name: "All agents" }));
  const action = screen.getByRole<HTMLButtonElement>("button", { name: "Stop Build" });
  expect(action.disabled).toBe(true);
  expect(stop.mock.calls).toEqual([["a"]]);
  await act(async () => finish());
  expect(action.disabled).toBe(false);
});

it("groups the rail by computer after pinning, keeps remote children and searches host names", () => {
  const NOW = 100;
  const makeThread = (overrides: Partial<ThreadSummaryView> & { id: string }): ThreadSummaryView => ({
    title: overrides.id, model: "auto", provider: "auto", runState: "idle", createdAtEpochS: 0,
    updatedAtEpochS: 0, messageCount: 1, parentThreadId: null, unreadCount: 0, ...overrides,
  });
  const threads = [
    makeThread({ id: "a", hostName: "PC A", pinned: true }),
    makeThread({ id: "b", hostName: "PC B", updatedAtEpochS: NOW }),
    makeThread({ id: "c", hostName: "PC A" }),
    makeThread({ id: "child", hostName: "PC B", parentThreadId: "a" }),
    makeThread({ id: "unknown" }),
  ];
  const select = vi.fn();
  const rail = (searchQuery = "") => ThreadsWorkspaceDrawer({ threads, nowEpochS: NOW, selectedThreadId: "child",
    onSelectThread: select, onCreateThread: vi.fn(), searchQuery });
  const view = render(rail());
  const ids = () => Array.from(view.container.querySelectorAll("[data-thread-group]"), row => row.getAttribute("data-thread-group"));
  expect(ids()).toEqual(["a", "c", "b", "unknown"]);
  expect(screen.getAllByRole("heading", { level: 3 }).map(el => el.textContent)).toEqual(["PC A", "PC B", "Computer unknown"]);
  expect(view.container.querySelector('[data-thread-group="a"] [data-thread-id="child"]')).toBeTruthy();
  view.rerender(rail("pc b"));
  expect(ids()).toEqual(["b", "child"]);
  fireEvent.click(view.container.querySelector('[data-thread-id="child"]')!);
  expect(select).toHaveBeenCalledWith("child");
});

it("does not re-project 2,000 stable messages across 100 draft edits", () => {
  const STABLE_MESSAGES = 2000, DRAFT_EDITS = 100, MIDDLE = 1000;
  let reads = 0;
  const counted = <T extends object>(target: T, counts: (key: PropertyKey) => boolean) => new Proxy(target, {
    get(source, key, receiver) {
      if (counts(key)) reads += 1;
      return Reflect.get(source, key, receiver);
    },
  });
  const rows = Array.from({ length: STABLE_MESSAGES }, (_, index): ChatMessage => ({
    id: `m${index}`, role: index % 2 ? "user" : "assistant", text: `message ${index}`, createdAt: "",
  }));
  // A middle row sits outside the rendered tail and the list ends, so only a whole-list pass touches it.
  rows[MIDDLE] = counted(rows[MIDDLE], () => true);
  const state = createInitialLiveChatState("a", { messages: counted(rows, key => key === String(MIDDLE)) });
  const view = (draft: string) => <LiveChatComposerView state={{ ...state, draft }} dispatch={vi.fn()} onSend={vi.fn()} />;
  const rendered = render(view(""));
  expect(reads).toBeGreaterThan(0);
  reads = 0;
  for (let edit = 1; edit <= DRAFT_EDITS; edit += 1) rendered.rerender(view("x".repeat(edit)));
  expect(screen.getByDisplayValue("x".repeat(DRAFT_EDITS))).toBeTruthy();
  expect(reads).toBe(0);
});
