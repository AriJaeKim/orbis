// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import * as api from "../../api";
import * as midTurn from "../../midTurn";
import { OrchestratorPage } from "./OrchestratorPage";
import type { PromptRequest, SendPromptHandler } from "./orchestratorPageModel";

const props = { state: { status: "idle" as const, model: "auto" }, entries: [] };
const photo = (name: string) => new File(["photo"], name, { type: "image/png" });
const paste = (file: File) => fireEvent.paste(screen.getByLabelText("Prompt"), { clipboardData: { files: [file] } });
const send = () => screen.getByRole("button", { name: "Send" }) as HTMLButtonElement;
const revoke = vi.fn();
const type = (value: string) => fireEvent.change(screen.getByLabelText("Prompt"), { target: { value } });
function submit(value: string) {
  type(value);
  fireEvent.keyDown(screen.getByLabelText("Prompt"), { key: "Enter" });
}
function deferred<T>() {
  let resolve!: (result: T) => void;
  const promise = new Promise<T>(finish => { resolve = finish; });
  return { promise, resolve };
}
const running = { status: "running" as const, model: "auto" };
const pageFor = (id: string, handler: SendPromptHandler) => (
  <OrchestratorPage {...props} state={running} activeSideChatId={id}
    routeThread={{ id, model: "auto", provider: "auto" }} onSendPrompt={handler} />
);

beforeEach(() => {
  sessionStorage.clear();
  vi.spyOn(midTurn, "steerThread").mockRejectedValue(new Error("Unexpected steer"));
  revoke.mockClear();
  vi.stubGlobal("URL", class extends URL {
    static createObjectURL = vi.fn(() => "blob:local");
    static revokeObjectURL = revoke;
  });
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

it("previews picker, pasted and dropped images locally, removes one and submits just the others", async () => {
  const handler = vi.fn<SendPromptHandler>().mockResolvedValue({ accepted: true });
  render(<OrchestratorPage {...props} onSendPrompt={handler} />);
  expect(send().disabled).toBe(true);
  const chosen = photo("chosen.png"), dropped = photo("dropped.png");
  fireEvent.change(screen.getByLabelText("Choose attachments"), { target: { files: [chosen] } });
  paste(photo("clipboard.png"));
  fireEvent.drop(screen.getByLabelText("Prompt"), { dataTransfer: { files: [dropped] } });
  expect(screen.getAllByRole("img")).toHaveLength(3);
  expect(screen.getByAltText("chosen.png").getAttribute("src")).toBe("blob:local");
  expect(handler).not.toHaveBeenCalled();
  fireEvent.click(screen.getByLabelText("Remove clipboard.png"));
  expect(screen.queryByAltText("clipboard.png")).toBeNull();
  expect(send().disabled).toBe(false);
  fireEvent.keyDown(screen.getByLabelText("Prompt"), { key: "Enter" });
  expect(handler.mock.calls[0][0]).toMatchObject({ text: "Review the attached files.", files: [chosen, dropped] });
  await waitFor(() => expect(send().disabled).toBe(true));
  expect(screen.queryByRole("img")).toBeNull();
  expect(revoke).toHaveBeenCalledTimes(vi.mocked(URL.createObjectURL).mock.calls.length);
});

it("retains the same files after a failed first turn and scopes them to the created thread", async () => {
  const handler = vi.fn<SendPromptHandler>().mockImplementationOnce(async request => {
    request.onThreadCreated?.("created");
    return { accepted: false, error: "Uncertain" };
  }).mockRejectedValueOnce(new Error("offline")).mockResolvedValue({ accepted: true });
  const page = (id?: string) => <OrchestratorPage {...props} activeSideChatId={id} onSendPrompt={handler} />;
  const view = render(page());
  const file = photo("first.png");
  paste(file);
  fireEvent.change(screen.getByLabelText("Prompt"), { target: { value: "Review this" } });
  fireEvent.click(send());
  await screen.findByText("Uncertain");
  view.rerender(page("other"));
  expect(screen.queryByAltText(file.name)).toBeNull();
  view.rerender(page("created"));
  expect(screen.getByAltText(file.name)).toBeTruthy();
  fireEvent.click(send());
  await screen.findByText("Send failed; draft kept.");
  expect(screen.getByDisplayValue("Review this")).toBeTruthy();
  fireEvent.click(send());
  await waitFor(() => expect(screen.queryByAltText(file.name)).toBeNull());
  for (const [request] of handler.mock.calls) expect(request.files?.[0]).toBe(file);
});

it("blocks duplicate sends and preserves edits made during a send", async () => {
  let finish!: () => void;
  const handler = vi.fn((_request: PromptRequest) => new Promise<{ accepted: boolean }>(resolve => {
    finish = () => resolve({ accepted: true });
  }));
  render(<OrchestratorPage {...props} onSendPrompt={handler} />);
  paste(photo("one.png"));
  fireEvent.click(send());
  expect(send().disabled).toBe(true);
  fireEvent.keyDown(screen.getByLabelText("Prompt"), { key: "Enter" });
  fireEvent.change(screen.getByLabelText("Prompt"), { target: { value: "Next" } });
  expect(handler).toHaveBeenCalledTimes(1);
  await act(async () => finish());
  expect(screen.getByDisplayValue("Next")).toBeTruthy();
  expect(screen.queryByRole("img")).toBeNull();
});

it("ignores read-only input, preserves ordinary paste and rejects bad additions atomically", () => {
  const view = render(<OrchestratorPage {...props} />);
  paste(photo("blocked.png"));
  expect(screen.queryByRole("img")).toBeNull();
  view.rerender(<OrchestratorPage {...props} onSendPrompt={vi.fn()} />);
  expect(fireEvent.paste(screen.getByLabelText("Prompt"), { clipboardData: { files: [] } })).toBe(true);
  paste(photo("keep.png"));
  paste(new File(["a"], "bad.svg", { type: "image/svg+xml" }));
  expect(screen.getByRole("alert").textContent).toContain("Unsupported");
  expect(screen.getAllByRole("img")).toHaveLength(1);
  expect(screen.getByAltText("keep.png")).toBeTruthy();
  view.unmount();
  expect(revoke).toHaveBeenCalledWith("blob:local");
});

it("uses desktop-compatible data URLs in Tauri without submitting the draft", async () => {
  vi.spyOn(api, "isLiveTauri").mockReturnValue(true);
  const handler = vi.fn();
  render(<OrchestratorPage {...props} onSendPrompt={handler} />);
  paste(photo("desktop.png"));
  await waitFor(() => expect(screen.getByAltText("desktop.png").getAttribute("src")).toBe("data:image/png;base64,cGhvdG8="));
  expect(URL.createObjectURL).not.toHaveBeenCalled();
  expect(handler).not.toHaveBeenCalled();
});

it("steers only a locally running thread and isolates identical edits and receipts across navigation", async () => {
  const turn = deferred<{ accepted: boolean }>();
  const steer = deferred<midTurn.SteerReceipt>();
  const handler = vi.fn<SendPromptHandler>().mockReturnValueOnce(turn.promise).mockResolvedValue({ accepted: true });
  vi.mocked(midTurn.steerThread).mockReturnValueOnce(steer.promise);
  const view = render(pageFor("a", handler));
  submit("start");
  act(() => handler.mock.calls[0][0].onRequestId?.("local-turn"));
  submit("correct that");
  expect(handler).toHaveBeenCalledOnce();
  expect(midTurn.steerThread).toHaveBeenCalledWith("a", "correct that", expect.any(String), "local-turn");
  const requestId = vi.mocked(midTurn.steerThread).mock.calls[0][2];
  expect(requestId).toBeTruthy();
  type("correct that");
  view.rerender(pageFor("b", handler));
  expect((screen.getByLabelText("Prompt") as HTMLTextAreaElement).value).toBe("");
  await act(async () => submit("new turn"));
  expect(handler.mock.calls[1][0]).toMatchObject({ text: "new turn", targetThreadId: "b" });
  type("correct that");
  await act(async () => steer.resolve({ status: "queued", threadId: "a", requestId, steerId: "s", queuedCount: 1 }));
  expect(screen.queryByText(/Queued for the agent/)).toBeNull();
  await act(async () => turn.resolve({ accepted: true }));
  expect(screen.getByDisplayValue("correct that")).toBeTruthy();
  view.rerender(pageFor("a", handler));
  expect(screen.getByDisplayValue("correct that")).toBeTruthy();
  expect(screen.getByText("Queued for the agent.")).toBeTruthy();
  expect(midTurn.steerThread).toHaveBeenCalledOnce();
});

it("keeps a short correction behind a long prompt and retains controls across navigation", async () => {
  const first = deferred<{ accepted: boolean }>();
  const second = deferred<{ accepted: boolean }>();
  const handler = vi.fn<SendPromptHandler>().mockReturnValueOnce(first.promise)
    .mockReturnValueOnce(second.promise).mockResolvedValue({ accepted: true });
  const other = vi.fn<SendPromptHandler>();
  const view = render(pageFor("a", handler));
  submit("start");
  act(() => handler.mock.calls[0][0].onRequestId?.("parent"));
  fireEvent.click(screen.getByText("Clarify: OFF"));
  fireEvent.change(screen.getByLabelText("Thread model"), { target: { value: "gpt-6-luna" } });
  fireEvent.change(screen.getByLabelText("Thread effort"), { target: { value: "high" } });
  const long = "x".repeat(161);
  submit(long);
  submit("late correction");
  fireEvent.click(screen.getByText("Clarify: ON"));
  fireEvent.change(screen.getByLabelText("Thread effort"), { target: { value: "low" } });
  const file = photo("queue.png");
  paste(file);
  expect(screen.getByAltText(file.name)).toBeTruthy();
  fireEvent.click(send());
  expect(screen.queryByAltText(file.name)).toBeNull();
  expect(handler).toHaveBeenCalledOnce();
  expect(midTurn.steerThread).not.toHaveBeenCalled();
  view.rerender(pageFor("b", other));
  type("keep");
  paste(photo("new.png"));
  await act(async () => first.resolve({ accepted: true }));
  expect(handler.mock.calls[1][0]).toMatchObject({
    text: long, targetThreadId: "a", clarify: true, model: "gpt-6-luna", effort: "high",
  });
  await act(async () => handler.mock.calls[1][0].onRequestId?.("long-turn"));
  expect(handler).toHaveBeenCalledTimes(2);
  expect(midTurn.steerThread).not.toHaveBeenCalled();
  await act(async () => second.resolve({ accepted: true }));
  expect(handler.mock.calls[2][0]).toMatchObject({ text: "late correction", targetThreadId: "a", clarify: true });
  expect(handler.mock.calls[3][0]).toMatchObject({ files: [file], targetThreadId: "a", effort: "low", clarify: false });
  expect(handler.mock.calls[3][0].files?.[0]).toBe(file);
  expect(other).not.toHaveBeenCalled();
  expect(screen.getByDisplayValue("keep")).toBeTruthy();
  expect(screen.getByAltText("new.png")).toBeTruthy();
});

it("never falls back after uncertain delivery, even if the explicit same-ID retry gets idle", async () => {
  const turn = deferred<{ accepted: boolean }>();
  const handler = vi.fn<SendPromptHandler>().mockReturnValueOnce(turn.promise);
  vi.mocked(midTurn.steerThread).mockRejectedValueOnce(new midTurn.SteerError("delivery_unknown"))
    .mockRejectedValueOnce(new midTurn.SteerError("idle"));
  render(pageFor("a", handler));
  submit("start");
  act(() => handler.mock.calls[0][0].onRequestId?.("turn"));
  await act(async () => submit("steer"));
  expect(midTurn.steerThread).toHaveBeenCalledOnce();
  type("next");
  await act(async () => { fireEvent.click(screen.getByText("Retry steer")); });
  const calls = vi.mocked(midTurn.steerThread).mock.calls;
  expect(calls).toHaveLength(2);
  expect(calls[1]).toEqual(calls[0]);
  expect(screen.getByText(/Check the thread for the original message/)).toBeTruthy();
  await act(async () => turn.resolve({ accepted: true }));
  expect(handler).toHaveBeenCalledOnce();
  expect(screen.getByDisplayValue("next")).toBeTruthy();
  type("");
  fireEvent.click(screen.getByText("Restore draft"));
  expect(screen.getByDisplayValue("steer")).toBeTruthy();
  expect(handler).toHaveBeenCalledOnce();
});

it("binds queued follow-ups and unsent edits when the first prompt creates a thread", async () => {
  const turn = deferred<{ accepted: boolean }>();
  const handler = vi.fn<SendPromptHandler>().mockReturnValueOnce(turn.promise).mockResolvedValue({ accepted: true });
  const view = render(<OrchestratorPage {...props} activeSideChatId={null} onSendPrompt={handler} />);
  submit("create");
  submit("while creating");
  type("unsent");
  act(() => handler.mock.calls[0][0].onThreadCreated?.("created"));
  view.rerender(pageFor("created", handler));
  expect(screen.getByDisplayValue("unsent")).toBeTruthy();
  await act(async () => turn.resolve({ accepted: true }));
  expect(handler.mock.calls[1][0]).toMatchObject({ text: "while creating", targetThreadId: "created" });
  expect(midTurn.steerThread).not.toHaveBeenCalled();
  view.rerender(pageFor("other", handler));
  type("different");
  view.unmount();
  render(pageFor("created", handler));
  expect(screen.getByDisplayValue("unsent")).toBeTruthy();
});

it("does not create another thread from a follow-up when the original destination is unknown", async () => {
  const turn = deferred<{ accepted: boolean }>();
  const handler = vi.fn<SendPromptHandler>().mockReturnValueOnce(turn.promise);
  render(<OrchestratorPage {...props} activeSideChatId={null} onSendPrompt={handler} />);
  submit("first");
  submit("second");
  await act(async () => turn.resolve({ accepted: false }));
  fireEvent.click(screen.getByText("Dismiss"));
  expect(screen.getByText(/No thread ID returned/)).toBeTruthy();
  fireEvent.click(screen.getByText("Restore draft"));
  expect(screen.getByDisplayValue("second")).toBeTruthy();
  expect(handler).toHaveBeenCalledOnce();
});

it("keeps queued files and the next draft when the host hides the mounted Prompter", async () => {
  const turn = deferred<{ accepted: boolean }>();
  const handler = vi.fn<SendPromptHandler>().mockReturnValueOnce(turn.promise).mockResolvedValue({ accepted: true });
  const host = (hidden: boolean) => <div hidden={hidden}>{pageFor("a", handler)}</div>;
  const view = render(host(false));
  submit("first");
  const file = photo("queued.png");
  paste(file);
  submit("see this");
  type("unfinished");
  view.rerender(host(true));
  await act(async () => turn.resolve({ accepted: true }));
  view.rerender(host(false));
  expect(handler.mock.calls[1][0]).toMatchObject({ text: "see this", targetThreadId: "a" });
  expect(handler.mock.calls[1][0].files?.[0]).toBe(file);
  expect(screen.getByDisplayValue("unfinished")).toBeTruthy();
  expect(handler).toHaveBeenCalledTimes(2);
});

it("ignores a stale failed request after a remount and never dispatches a queued turn read-only", async () => {
  const turn = deferred<{ accepted: boolean }>();
  const handler = vi.fn<SendPromptHandler>().mockReturnValueOnce(turn.promise);
  const view = render(pageFor("a", handler));
  submit("first");
  view.unmount();
  const reopened = render(pageFor("a", handler));
  type("keep me");
  await act(async () => turn.resolve({ accepted: false }));
  reopened.unmount();
  const follow = deferred<{ accepted: boolean }>();
  handler.mockReturnValueOnce(follow.promise);
  const last = render(pageFor("a", handler));
  expect(screen.getByDisplayValue("keep me")).toBeTruthy();
  fireEvent.click(send());
  submit("two\nlines");
  last.rerender(<OrchestratorPage {...props} activeSideChatId="a" />);
  await act(async () => follow.resolve({ accepted: true }));
  expect(handler).toHaveBeenCalledTimes(2);
  expect(midTurn.steerThread).not.toHaveBeenCalled();
  expect(screen.getByText(/1 queued locally/)).toBeTruthy();
  last.rerender(pageFor("a", handler));
  expect(handler).toHaveBeenCalledTimes(2);
  handler.mockResolvedValueOnce({ accepted: true });
  await act(async () => { fireEvent.click(screen.getByText("Resume queue")); });
  expect(handler.mock.calls[2][0]).toMatchObject({ targetThreadId: "a", text: "two\nlines" });
});

it("stops at an ambiguous normal failure and keeps the submitted file separate from the next draft", async () => {
  const turn = deferred<{ accepted: boolean }>();
  const handler = vi.fn<SendPromptHandler>().mockReturnValueOnce(turn.promise)
    .mockRejectedValueOnce(new Error("timeout")).mockResolvedValue({ accepted: true });
  render(pageFor("a", handler));
  submit("first");
  const file = photo("original.png");
  paste(file);
  submit("inspect");
  submit("last\nturn");
  type("new draft");
  await act(async () => turn.resolve({ accepted: true }));
  expect(handler).toHaveBeenCalledTimes(2);
  expect(screen.getByDisplayValue("new draft")).toBeTruthy();
  expect((screen.getByText("Restore draft") as HTMLButtonElement).disabled).toBe(true);
  type("");
  await act(async () => { fireEvent.click(screen.getByText("Restore draft")); });
  expect(handler).toHaveBeenCalledTimes(2);
  expect(screen.getByDisplayValue("inspect")).toBeTruthy();
  expect(screen.getByAltText(file.name)).toBeTruthy();
  await act(async () => { fireEvent.click(send()); });
  expect(handler.mock.calls.map(([r]) => r.text)).toEqual(["first", "inspect", "inspect", "last\nturn"]);
  expect(handler.mock.calls[2][0].files?.[0]).toBe(file);
});

it("steers or queues on request while a turn runs and reports what the daemon did", async () => {
  const handler = vi.fn<SendPromptHandler>().mockResolvedValue({ accepted: true })
    .mockImplementationOnce(request => { request.onRequestId?.("parent"); return new Promise(() => {}); });
  const steer = vi.mocked(midTurn.steerThread).mockResolvedValue({
    status: "steered", threadId: "a", requestId: "r", steerId: "s", queuedCount: 1,
  });
  render(pageFor("a", handler));
  expect(screen.queryByRole("button", { name: "Steer" })).toBeNull();
  submit("Parent");
  const input = screen.getByLabelText("Prompt") as HTMLTextAreaElement;
  expect(input.disabled || input.readOnly).toBe(false);
  type("Two\nlines");
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Steer" })); });
  expect(steer).toHaveBeenLastCalledWith("a", "Two\nlines", expect.any(String), "parent");
  expect(screen.getByText(/Steered the running turn/)).toBeTruthy();
  type("Short");
  fireEvent.click(screen.getByRole("button", { name: "Queue" }));
  expect(steer).toHaveBeenCalledOnce();
  expect(screen.getByText(/1 queued locally/)).toBeTruthy();
});

it("sends an explicit Steer ahead of queued turns, but never past a failure", async () => {
  const turn = deferred<{ accepted: boolean }>();
  const receipt = deferred<midTurn.SteerReceipt>();
  const handler = vi.fn<SendPromptHandler>().mockResolvedValue({ accepted: true })
    .mockImplementationOnce(request => { request.onRequestId?.("parent"); return turn.promise; });
  const accepted = { status: "steered" as const, threadId: "a", requestId: "r", steerId: "s", queuedCount: 1 };
  const steer = vi.mocked(midTurn.steerThread).mockResolvedValue(accepted)
    .mockReturnValueOnce(receipt.promise).mockRejectedValueOnce(new midTurn.SteerError("stop_unknown"));
  render(pageFor("a", handler));
  submit("Parent");
  const press = async (value: string, name: string) => {
    type(value);
    await act(async () => { fireEvent.click(screen.getByRole("button", { name })); });
  };
  await press("Later", "Queue");
  await press("Now", "Steer");
  await press("Refused", "Steer");
  expect(steer).toHaveBeenCalledOnce();
  await act(async () => receipt.resolve(accepted));
  expect(steer.mock.calls.map(call => call[1])).toEqual(["Now", "Refused"]);
  expect(screen.getByText(/could not check the emergency stop/)).toBeTruthy();
  await press("After", "Steer");
  expect(steer).toHaveBeenCalledTimes(2);
  await act(async () => { fireEvent.click(screen.getByText("Dismiss")); });
  expect(steer.mock.calls.map(call => call[1])).toEqual(["Now", "Refused", "After"]);
  expect(handler).toHaveBeenCalledOnce();
  await act(async () => turn.resolve({ accepted: true }));
  expect(handler.mock.calls.map(([request]) => request.text)).toEqual(["Parent", "Later"]);
});
