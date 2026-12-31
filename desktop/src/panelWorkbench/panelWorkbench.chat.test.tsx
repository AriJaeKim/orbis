// @vitest-environment jsdom
import type { ComponentProps } from "react";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { WorkbenchChatContext } from "../components/live-chat/WorkbenchChatContext";
import type { ChatSendRequest } from "../components/live-chat/types";
import { PanelWorkbench } from "./PanelWorkbench";

const probe = vi.hoisted(() => ({
  loaded: vi.fn(), mounted: vi.fn(), disposed: vi.fn(), rendered: vi.fn(), fail: false,
  send: vi.fn<(request: ChatSendRequest) => Promise<void>>(),
}));

vi.mock("./LiveFeed", () => ({ LiveFeed: () => <p>Other panel</p> }));
vi.mock("../panelS4Actions", async importOriginal => ({
  ...await importOriginal<typeof import("../panelS4Actions")>(), sendLiveChatTurn: probe.send,
}));
vi.mock("../components/live-chat/LiveChatComposerPanel", async importOriginal => {
  probe.loaded();
  // A stable callback ref observes actual mounts and unmounts, including hidden panels.
  const observeMount = (node: HTMLSpanElement | null) => {
    if (node) probe.mounted();
    else probe.disposed();
  };
  const { LiveChatComposerPanel: Composer } = await importOriginal<typeof import("../components/live-chat/LiveChatComposerPanel")>();
  return {
    LiveChatComposerPanel(props: ComponentProps<typeof Composer>) {
      probe.rendered();
      if (probe.fail) throw new Error("private detail");
      return <><span ref={observeMount} hidden /><Composer {...props} /></>;
    },
  };
});

afterEach(() => {
  cleanup();
  probe.fail = false;
  vi.restoreAllMocks();
  vi.clearAllMocks();
});

const thread = {
  id: "alpha", title: "Test", archived: false, provider: "auto", model: "auto", messages: [],
  created_at: "2026-12-19T00:00:00Z", updated_at: "2026-12-19T00:00:00Z",
};
function workbench({
  live = true,
  initialPanelId = "context-window",
  requestedPanel,
  contextLive = true,
  visible = true,
}: {
  live?: boolean;
  initialPanelId?: string;
  requestedPanel?: { id?: string; seq: number };
  contextLive?: boolean;
  visible?: boolean;
} = {}) {
  return (
    <WorkbenchChatContext.Provider value={{ thread, live: contextLive }}>
      <PanelWorkbench
        sourceKind="live"
        live={live}
        visible={visible}
        initialPanelId={initialPanelId}
        requestedPanel={requestedPanel}
      />
    </WorkbenchChatContext.Provider>
  );
}
const select = (name: string) => fireEvent.click(screen.getByRole("button", { name }));
const type = (value: string) => fireEvent.change(screen.getByLabelText("Prompt"), { target: { value } });
const attach = (file: File) => fireEvent.drop(screen.getByLabelText("Prompt"), { dataTransfer: { files: [file] } });

it("loads chat on demand and retains one composer without exposing inactive controls", async () => {
  const view = render(workbench({ visible: false }));
  expect(screen.queryByTestId("panel-workbench")).toBeNull();
  view.rerender(workbench());
  await screen.findByText("Other panel");
  view.rerender(workbench({ visible: false }));
  expect(screen.queryByText("Other panel")).toBeNull();
  view.rerender(workbench());
  expect(probe.loaded).not.toHaveBeenCalled();
  expect(probe.mounted).not.toHaveBeenCalled();
  select("Chat composer");
  const prompt = await screen.findByLabelText("Prompt");
  type("Keep this draft");
  attach(new File(["draft"], "draft.txt"));
  const renders = probe.rendered.mock.calls.length;
  for (let i = 0; i < 2; i++) {
    select("Context window");
    await screen.findByText("Other panel");
    expect(screen.queryByLabelText("Prompt")).toBeNull();
    expect(screen.queryByText("draft.txt")).toBeNull();
    fireEvent.keyDown(prompt, { key: "Enter" });
    expect(probe.send).not.toHaveBeenCalled();
    expect(probe.rendered).toHaveBeenCalledTimes(renders);
    select("Chat composer");
    expect(screen.getByDisplayValue("Keep this draft")).toBe(prompt);
    expect(screen.getByText("draft.txt")).toBeTruthy();
  }
  const send = screen.getByRole("button", { name: "Send" });
  view.rerender(workbench({ visible: false }));
  expect(screen.queryByTestId("panel-workbench")).toBeNull();
  expect(prompt.isConnected).toBe(false);
  fireEvent.click(send);
  expect(probe.send).not.toHaveBeenCalled();
  view.rerender(workbench());
  expect(screen.getByDisplayValue("Keep this draft")).toBe(prompt);
  expect(probe.mounted).toHaveBeenCalledOnce();
  expect(probe.disposed).not.toHaveBeenCalled();
  view.unmount();
  expect(probe.disposed).toHaveBeenCalledOnce();
});

it("accepts a background receipt but holds the queued file until both connection signals recover", async () => {
  let finish!: () => void;
  probe.send.mockImplementationOnce(request => new Promise<void>(resolve => {
    finish = () => {
      request.onStreamEvent({ ...request, type: "chunk", chunk: "Received" });
      request.onStreamEvent({ ...request, type: "complete" });
      resolve();
    };
  })).mockResolvedValue(undefined);
  const view = render(workbench({ initialPanelId: "live-chat" }));
  const prompt = await screen.findByLabelText("Prompt");
  type("First");
  select("Send");
  const file = new File(["queued"], "queued.txt");
  attach(file);
  type("Second");
  select("Send");
  type("Next draft");
  select("Context window");
  view.rerender(workbench({ live: false, visible: false }));
  expect(probe.send.mock.calls[0][0].signal.aborted).toBe(false);
  await act(async () => finish());
  view.rerender(workbench({ live: false }));
  select("Chat composer");
  expect(screen.getByText("Received")).toBeTruthy();
  expect(screen.getByText("Queued for next turn")).toBeTruthy();
  fireEvent.keyDown(prompt, { key: "Enter" });
  view.rerender(workbench({ contextLive: false }));
  fireEvent.keyDown(prompt, { key: "Enter" });
  expect(probe.send).toHaveBeenCalledOnce();
  view.rerender(workbench());
  expect(probe.send).toHaveBeenCalledTimes(2);
  expect(probe.send.mock.calls[1][0].files?.[0]).toBe(file);
  expect(probe.send.mock.calls[1][0].prompt).toBe("Second");
  expect(screen.getByDisplayValue("Next draft")).toBeTruthy();
});

it("retries a failed composer on reselect", async () => {
  vi.spyOn(console, "error").mockImplementation(() => undefined);
  probe.fail = true;
  render(workbench({ initialPanelId: "live-chat" }));
  const error = await screen.findByTestId("workbench-panel-error");
  expect(error.textContent).not.toContain("private detail");
  select("Context window");
  expect(screen.queryByTestId("workbench-panel-error")).toBeNull();
  probe.fail = false;
  select("Chat composer");
  expect(await screen.findByLabelText("Prompt")).toBeTruthy();
});

it("switches active panel on requestedPanel seq change without remounting or losing chat state", async () => {
  const view = render(workbench({ requestedPanel: { id: "live-chat", seq: 1 } }));
  const prompt = await screen.findByLabelText("Prompt");
  type("Survives requestedPanel jump");
  const workbenchEl = screen.getByTestId("panel-workbench");
  const searchInput = screen.getByLabelText("Search settings");
  fireEvent.change(searchInput, { target: { value: "" } });
  expect(probe.mounted).toHaveBeenCalledOnce();
  expect(probe.disposed).not.toHaveBeenCalled();

  view.rerender(workbench({ requestedPanel: { id: "approval-inbox", seq: 2 } }));
  expect(screen.getByTestId("workbench-stage").getAttribute("data-panel-id")).toBe("approval-inbox");
  expect(screen.getByTestId("panel-workbench")).toBe(workbenchEl);
  expect(probe.disposed).not.toHaveBeenCalled();

  view.rerender(workbench({ requestedPanel: { id: "queue-bookmarks", seq: 3 } }));
  expect(screen.getByTestId("workbench-stage").getAttribute("data-panel-id")).toBe("queue-bookmarks");
  expect(screen.getByTestId("panel-workbench")).toBe(workbenchEl);
  expect(probe.disposed).not.toHaveBeenCalled();

  view.rerender(workbench({ requestedPanel: { id: "live-chat", seq: 4 } }));
  expect(screen.getByTestId("workbench-stage").getAttribute("data-panel-id")).toBe("live-chat");
  expect(screen.getByDisplayValue("Survives requestedPanel jump")).toBe(prompt);
  expect(probe.mounted).toHaveBeenCalledOnce();
  expect(probe.disposed).not.toHaveBeenCalled();
});
