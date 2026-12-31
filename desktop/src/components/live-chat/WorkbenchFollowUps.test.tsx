// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import * as daemon from "../../daemonThreads";
import * as midTurn from "../../midTurn";
import { MANAGED_UPLOAD_PREFIX } from "../../daemonMedia";
import { sendLiveChatTurn } from "../../panelS4Actions";
import { LiveChatComposerPanel } from "./LiveChatComposerPanel";
import { reconcileWorkbenchMessages } from "./reconcileWorkbenchMessages";
import { ChatSubmissionRejectedError } from "./types";
import type { ChatMessage, ChatSendRequest } from "./types";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>(done => { resolve = done; });
  return { resolve, promise };
}

const fastUpload = MANAGED_UPLOAD_PREFIX + "att-fast.png";
const pictureEcho = `Picture\n\n![Attached image](${fastUpload})`;
const send = (request: ChatSendRequest) => sendLiveChatTurn(request);
function chat(threadId = "alpha", recordedMessages: ChatMessage[] = [], onSend = send) {
  return <LiveChatComposerPanel recordedThread threadId={threadId} recordedMessages={recordedMessages} onSend={onSend} />;
}
const draft = () => screen.getByLabelText("Prompt") as HTMLTextAreaElement;
const type = (value: string) => fireEvent.change(draft(), { target: { value } });
const submit = (value: string) => {
  type(value);
  fireEvent.click(screen.getByRole("button", { name: "Send" }));
};
const attach = (name: string) => fireEvent.paste(draft(), {
  clipboardData: { files: [new File(["image"], name, { type: "image/png" })] },
});
const done = { ok: true, reply: "Done" };
const queued: midTurn.SteerReceipt = {
  status: "queued", threadId: "alpha", requestId: "request", steerId: "steer_1", queuedCount: 1,
};

it("serializes rapid short steers, ignores held Enter and never promotes a pending receipt on EOF", async () => {
  const turn = deferred<typeof done>();
  const receipt = deferred<midTurn.SteerReceipt>();
  const web = vi.spyOn(daemon, "sendDaemonWebPrompt").mockReturnValue(turn.promise);
  const steer = vi.spyOn(midTurn, "steerThread").mockResolvedValue(queued).mockReturnValueOnce(receipt.promise);
  render(chat());
  submit("First");
  type("Correction");
  fireEvent.keyDown(draft(), { key: "Enter", repeat: true });
  expect(steer).not.toHaveBeenCalled();
  fireEvent.keyDown(draft(), { key: "Enter" });
  fireEvent.keyDown(draft(), { key: "Enter" });
  const parent = web.mock.calls[0][0].client_request_id;
  expect(parent).toEqual(expect.any(String));
  expect(steer).toHaveBeenCalledExactlyOnceWith("alpha", "Correction", expect.any(String), parent);
  expect(steer.mock.calls[0][2]).not.toBe(parent);
  expect(screen.getByText("Sending follow-up?")).toBeTruthy();
  submit("Also");
  expect(steer).toHaveBeenCalledTimes(1);
  await act(async () => receipt.resolve(queued));
  expect(steer).toHaveBeenCalledTimes(2);
  expect(steer.mock.calls[1][3]).toBe(parent);
  expect(steer.mock.calls[1][2]).not.toBe(steer.mock.calls[0][2]);
  expect(screen.getAllByText("Queued for current turn")).toHaveLength(2);
  const last = deferred<midTurn.SteerReceipt>();
  steer.mockReturnValueOnce(last.promise);
  submit("Last");
  await act(async () => turn.resolve(done));
  await act(async () => last.resolve(queued));
  expect(web).toHaveBeenCalledTimes(1);
  expect(screen.getAllByText("Queued for current turn")).toHaveLength(3);
});

it.each(["idle", "mismatch"] as const)("defers %s behind the original run and preserves the ID and newer draft", async code => {
  const turn = deferred<typeof done>();
  const web = vi.spyOn(daemon, "sendDaemonWebPrompt").mockResolvedValue(done).mockReturnValueOnce(turn.promise);
  const steer = vi.spyOn(midTurn, "steerThread").mockRejectedValue(new midTurn.SteerError(code));
  render(chat());
  submit("First");
  submit("Correction");
  type("Keep typing");
  await screen.findByText("Queued for next turn");
  expect(web).toHaveBeenCalledTimes(1);
  await act(async () => turn.resolve(done));
  expect(web).toHaveBeenCalledTimes(2);
  expect(web.mock.calls[1][0]).toMatchObject({
    thread_id: "alpha", prompt: "Correction", client_request_id: steer.mock.calls[0][2],
  });
  expect(draft().value).toBe("Keep typing");
});

it("keeps a late mismatch behind a failed parent and binds later steers to the promoted turn", async () => {
  const first = deferred<void>();
  const promoted = deferred<typeof done>();
  const result = deferred<void>();
  const handler = vi.fn(send).mockImplementationOnce(async () => {
    await first.promise;
    throw new Error("Lost parent acknowledgement");
  });
  const web = vi.spyOn(daemon, "sendDaemonWebPrompt").mockReturnValue(promoted.promise);
  const steer = vi.spyOn(midTurn, "steerThread").mockResolvedValue(queued).mockImplementationOnce(async () => {
    await result.promise;
    throw new midTurn.SteerError("mismatch");
  });
  render(chat("alpha", [], handler));
  submit("Parent");
  submit("Correction");
  await act(async () => first.resolve());
  await act(async () => result.resolve());
  expect(web).not.toHaveBeenCalled();
  expect(handler).toHaveBeenCalledOnce();
  fireEvent.click(screen.getByRole("button", { name: "Resume queued messages" }));
  expect(web.mock.calls[0][0].client_request_id).toBe(steer.mock.calls[0][2]);
  submit("One more");
  expect(steer.mock.calls[1][3]).toBe(web.mock.calls[0][0].client_request_id);
  await act(async () => promoted.resolve(done));
  expect(web).toHaveBeenCalledOnce();
});

it("does not replay an unknown steer as a turn after switching away and returning", async () => {
  const turn = deferred<typeof done>();
  const web = vi.spyOn(daemon, "sendDaemonWebPrompt").mockReturnValue(turn.promise);
  const steer = vi.spyOn(midTurn, "steerThread").mockRejectedValue(new midTurn.SteerError("delivery_unknown"));
  const view = render(chat());
  submit("First");
  submit("Maybe");
  await screen.findByText(/Delivery unknown/);
  expect(screen.queryByRole("button", { name: "Restore for retry" })).toBeNull();
  view.rerender(chat("beta"));
  await act(async () => turn.resolve(done));
  view.rerender(chat());
  expect(web).toHaveBeenCalledTimes(1);
  expect(steer).toHaveBeenCalledTimes(1);
  expect(screen.getByText(/Delivery unknown/)).toBeTruthy();
});

it("drains files and long text in order on the original route while preserving drafts across threads", async () => {
  const first = deferred<typeof done>();
  const second = deferred<typeof done>();
  const web = vi.spyOn(daemon, "sendDaemonWebPrompt").mockResolvedValue(done)
    .mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise);
  const steer = vi.spyOn(midTurn, "steerThread").mockResolvedValue(queued);
  const upload = vi.spyOn(daemon, "uploadDaemonAttachment").mockResolvedValue({
    upload_id: "att-photo.png", mime: "image/png", bytes: 5, name: "photo.png",
  });
  vi.spyOn(daemon, "readDaemonImage").mockResolvedValue("data:image/png;base64,aW1hZ2U=");
  const alpha = vi.fn(send);
  const beta = vi.fn(send);
  const view = render(chat("alpha", [], alpha));
  submit("First");
  attach("photo.png");
  submit("See attached");
  const long = "x".repeat(200);
  submit(long);
  submit("After");
  expect(upload).not.toHaveBeenCalled();
  expect(screen.getAllByText("Queued for next turn")).toHaveLength(3);
  type("Alpha draft");
  attach("draft.png");
  view.rerender(chat("beta", [], beta));
  type("Beta draft");
  await act(async () => first.resolve(done));
  await waitFor(() => expect(web).toHaveBeenCalledTimes(2));
  expect(web.mock.calls[1][0]).toMatchObject({
    thread_id: "alpha", prompt: "See attached", attachments: [{ upload_id: "att-photo.png" }],
  });
  expect(draft().value).toBe("Beta draft");
  expect(screen.queryByText("See attached")).toBeNull();
  view.rerender(chat("alpha", [], alpha));
  expect(draft().value).toBe("Alpha draft");
  expect(screen.getByLabelText("Remove draft.png")).toBeTruthy();
  await act(async () => second.resolve(done));
  expect(alpha.mock.calls.map(([request]) => request.prompt)).toEqual(["First", "See attached", long, "After"]);
  expect(beta).not.toHaveBeenCalled();
  expect(steer).not.toHaveBeenCalled();
  expect(draft().value).toBe("Alpha draft");
  view.rerender(chat("beta", [], beta));
  expect(draft().value).toBe("Beta draft");
});

it.each(["Picture", pictureEcho])("reconciles image echo %# during generation", async text => {
  const turn = deferred<typeof done>();
  vi.spyOn(daemon, "sendDaemonWebPrompt").mockResolvedValue(done).mockReturnValueOnce(turn.promise);
  vi.spyOn(daemon, "uploadDaemonAttachment").mockResolvedValue({
    upload_id: "att-fast.png", mime: "image/png", bytes: 5, name: "fast.png",
  });
  vi.spyOn(daemon, "readDaemonImage").mockResolvedValue("data:image/png;base64,aW1hZ2U=");
  const view = render(chat());
  attach("fast.png");
  submit("Picture");
  const image = await screen.findByAltText("att-fast.png");
  expect(screen.getByText("Pending")).toBeTruthy();
  submit("Next\nturn");
  const createdAt = new Date().toISOString();
  view.rerender(chat("alpha", [
    { id: "u", role: "user", text, createdAt },
    { id: "a", role: "assistant", text: "Done", createdAt },
  ]));
  expect(screen.getByAltText("att-fast.png")).toBe(image);
  expect(screen.getByText("Queued for next turn")).toBeTruthy();
  expect(screen.getByRole("log").querySelectorAll("article")).toHaveLength(3);
  expect(screen.getAllByText("Agent")).toHaveLength(1);
  await act(async () => turn.resolve(done));
  expect(screen.getByRole("log").querySelectorAll("article")).toHaveLength(4);
  expect(screen.getByAltText("att-fast.png")).toBe(image);
});

it("queues even short messages for a remote stream until its own history shows completion", async () => {
  const web = vi.spyOn(daemon, "sendDaemonWebPrompt").mockResolvedValue(done);
  const steer = vi.spyOn(midTurn, "steerThread").mockResolvedValue(queued);
  const running: ChatMessage = {
    id: "remote", role: "assistant", streaming: true, text: "Working", createdAt: new Date().toISOString(),
  };
  const view = render(chat("alpha", [running]));
  submit("Correction");
  await screen.findByText("Queued for next turn");
  expect(steer).not.toHaveBeenCalled();
  submit("First line\nSecond line");
  view.rerender(chat("beta"));
  expect(web).not.toHaveBeenCalled();
  view.rerender(chat("alpha", [running]));
  expect(web).not.toHaveBeenCalled();
  view.rerender(chat("alpha", [{ ...running, streaming: false }]));
  await waitFor(() => expect(web).toHaveBeenCalledTimes(2));
  expect(web.mock.calls[0][0]).toMatchObject({ thread_id: "alpha", prompt: "Correction" });
  expect(web.mock.calls[1][0]).toMatchObject({ thread_id: "alpha", prompt: "First line\nSecond line" });
  expect(steer).not.toHaveBeenCalled();
});

it.each(["rejected", "unknown"])("holds dependents of a %s parent until an explicit retry succeeds", async outcome => {
  const first = deferred<void>();
  const retry = deferred<typeof done>();
  const web = vi.spyOn(daemon, "sendDaemonWebPrompt").mockResolvedValue(done).mockReturnValueOnce(retry.promise);
  const handler = vi.fn(send).mockImplementationOnce(async () => {
    await first.promise;
    throw outcome === "unknown" ? new Error("Lost acknowledgement") : new ChatSubmissionRejectedError("Rejected");
  });
  const steer = vi.spyOn(midTurn, "steerThread").mockResolvedValue(queued);
  const view = render(chat("alpha", [], handler));
  submit("Parent");
  submit("Second\nline");
  submit("Third");
  await act(async () => first.resolve());
  view.rerender(chat("beta"));
  view.rerender(chat("alpha", [], handler));
  expect(handler).toHaveBeenCalledOnce();
  expect(screen.getByRole("button", { name: "Resume queued messages" })).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: outcome === "unknown" ? "Restore for retry" : "Restore to composer" }));
  expect(handler).toHaveBeenCalledOnce();
  fireEvent.click(screen.getByRole("button", { name: "Send" }));
  expect(handler).toHaveBeenCalledTimes(2);
  expect(handler.mock.calls[1][0].clientRequestId).toBe(handler.mock.calls[0][0].clientRequestId);
  await act(async () => retry.resolve(done));
  expect(handler.mock.calls.map(([request]) => request.prompt)).toEqual(["Parent", "Parent", "Second\nline", "Third"]);
  expect(web).toHaveBeenCalledTimes(3);
  expect(steer).not.toHaveBeenCalled();
});

it("holds follow-ups through an aborted upload and resumes only on the original thread", async () => {
  const photo = { upload_id: "att-photo.png", mime: "image/png", bytes: 5, name: "photo.png" };
  const receipt = deferred<typeof photo>();
  const upload = vi.spyOn(daemon, "uploadDaemonAttachment").mockReturnValue(receipt.promise);
  const web = vi.spyOn(daemon, "sendDaemonWebPrompt").mockResolvedValue(done);
  const steer = vi.spyOn(midTurn, "steerThread").mockResolvedValue(queued);
  const view = render(chat());
  attach("photo.png");
  submit("Picture");
  await waitFor(() => expect(upload).toHaveBeenCalledOnce());
  submit("Second");
  submit("Third");
  view.rerender(chat("beta"));
  await act(async () => receipt.resolve(photo));
  view.rerender(chat());
  expect(web).not.toHaveBeenCalled();
  expect(steer).not.toHaveBeenCalled();
  expect(screen.getByRole("button", { name: "Restore to composer" })).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Resume queued messages" }));
  await waitFor(() => expect(web).toHaveBeenCalledTimes(2));
  expect(web.mock.calls.map(([request]) => [request.thread_id, request.prompt])).toEqual([
    ["alpha", "Second"], ["alpha", "Third"],
  ]);
});

it.each(["busy", "delivery_unknown"] as const)("never retries a terminal %s steer when resuming dependents", async code => {
  const turn = deferred<typeof done>();
  const web = vi.spyOn(daemon, "sendDaemonWebPrompt").mockResolvedValue(done).mockReturnValueOnce(turn.promise);
  const steer = vi.spyOn(midTurn, "steerThread").mockRejectedValue(new midTurn.SteerError(code));
  render(chat());
  submit("Parent");
  submit("Correction");
  submit("Dependent");
  await act(async () => turn.resolve(done));
  expect(web).toHaveBeenCalledOnce();
  fireEvent.click(screen.getByRole("button", { name: "Resume queued messages" }));
  await waitFor(() => expect(web).toHaveBeenCalledTimes(2));
  expect(web.mock.calls[1][0].prompt).toBe("Dependent");
  expect(steer).toHaveBeenCalledOnce();
});

it("matches the exact uploaded image suffix once and leaves unrelated Markdown and other requests alone", () => {
  const createdAt = "2026-12-19T00:00:00Z";
  const user: ChatMessage = { id: "local", role: "user", text: "Picture", createdAt, clientRequestId: "mine",
    images: [{ kind: "local", value: fastUpload }], delivery: "accepted" };
  const answer: ChatMessage = { id: "local-a", role: "assistant", text: "Done", createdAt };
  const echo: ChatMessage = { id: "remote", role: "user", text: pictureEcho, createdAt };
  const other = [
    { ...echo, id: "other", text: echo.text.replace("fast", "slow") },
    { ...echo, id: "caption", text: echo.text + "\nMore text" },
    { ...echo, id: "different", clientRequestId: "another" },
  ];
  const local = [user, answer];
  expect(reconcileWorkbenchMessages(other, local, new Map()).messages).toHaveLength(5);
  const result = reconcileWorkbenchMessages([...other, echo, { ...answer, id: "remote-a" }], local, new Map());
  expect(result.messages.map(row => row.id)).toEqual(["other", "caption", "different", "local", "local-a"]);
  expect(result.messages.filter(row => row.role === "assistant")).toHaveLength(1);
});

it("keeps a queued repeat distinct and uses request IDs to match late same-text rows", async () => {
  const turn = deferred<typeof done>();
  const web = vi.spyOn(daemon, "sendDaemonWebPrompt").mockResolvedValue(done).mockReturnValueOnce(turn.promise);
  const handler = vi.fn(send);
  const view = render(chat("alpha", [], handler));
  const text = "Repeat\nthis";
  submit(text);
  submit(text);
  const createdAt = new Date().toISOString();
  const first: ChatMessage = { id: "u1", role: "user", text, createdAt,
    clientRequestId: handler.mock.calls[0][0].clientRequestId };
  view.rerender(chat("alpha", [first]));
  const rows = () => screen.getByRole("log").querySelectorAll("article");
  expect(rows()).toHaveLength(3);
  await act(async () => turn.resolve(done));
  const answer: ChatMessage = { id: "a1", role: "assistant", text: "Done", createdAt };
  view.rerender(chat("alpha", [
    first, answer,
    { ...first, id: "u2", clientRequestId: handler.mock.calls[1][0].clientRequestId },
    { ...answer, id: "a2" },
  ]));
  expect(rows()).toHaveLength(4);
  expect(web).toHaveBeenCalledTimes(2);
});

it("retires a completed turn when history takes ownership, even with a draft and another active turn", async () => {
  const first = deferred<typeof done>();
  const second = deferred<typeof done>();
  const web = vi.spyOn(daemon, "sendDaemonWebPrompt")
    .mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise);
  const handler = vi.fn(send);
  const view = render(chat("alpha", [], handler));
  submit("First");
  const createdAt = new Date().toISOString();
  const echo: ChatMessage = { id: "saved", role: "user", text: "First", createdAt,
    clientRequestId: handler.mock.calls[0][0].clientRequestId };
  const reply: ChatMessage = { id: "answer", role: "assistant", text: "Done", createdAt };
  view.rerender(chat("alpha", [echo, reply]));
  expect(screen.getByText("Pending")).toBeTruthy();
  await act(async () => first.resolve(done));
  expect(screen.getAllByText("Done")).toHaveLength(1);
  submit("Second");
  type("Keep my draft");
  attach("draft.png");
  const later: ChatMessage = { ...reply, id: "later", text: "Latest history" };
  view.rerender(chat("alpha", [later]));
  expect(screen.queryByText("First")).toBeNull();
  expect(screen.queryByText("Done")).toBeNull();
  expect(screen.getByText("Second")).toBeTruthy();
  expect(screen.getByText("Streaming")).toBeTruthy();
  view.rerender(chat("beta"));
  await act(async () => second.resolve({ ok: true, reply: "New reply" }));
  view.rerender(chat("alpha", [later]));
  expect(screen.getByText("New reply")).toBeTruthy();
  expect(screen.queryByText("First")).toBeNull();
  expect(draft().value).toBe("Keep my draft");
  expect(screen.getByLabelText("Remove draft.png")).toBeTruthy();
  expect(web).toHaveBeenCalledTimes(2);
});

it("remembers a saved pair that leaves the page before the send settles", async () => {
  const turn = deferred<typeof done>();
  vi.spyOn(daemon, "sendDaemonWebPrompt").mockReturnValue(turn.promise);
  const handler = vi.fn(send);
  const view = render(chat("alpha", [], handler));
  submit("Early echo");
  const createdAt = new Date().toISOString();
  const clientRequestId = handler.mock.calls[0][0].clientRequestId;
  view.rerender(chat("alpha", [
    { id: "u", role: "user", text: "Early echo", createdAt, clientRequestId },
    { id: "a", role: "assistant", text: "Done", createdAt },
  ]));
  view.rerender(chat("alpha", [{ id: "later", role: "assistant", text: "Later", createdAt }]));
  expect(screen.getByText("Pending")).toBeTruthy();
  await act(async () => turn.resolve(done));
  expect(screen.queryByText("Early echo")).toBeNull();
  expect(screen.queryByText("Done")).toBeNull();
  expect(screen.getByText("Later")).toBeTruthy();
});

it("releases only the matched pair's links and retains incomplete, uncertain and text-only matches", () => {
  const createdAt = new Date().toISOString();
  const user: ChatMessage = { id: "local", role: "user", text: "Same", createdAt,
    delivery: "accepted", clientRequestId: "mine" };
  const answer: ChatMessage = { id: "answer", role: "assistant", text: "Done", createdAt };
  const echo: ChatMessage = { id: "recorded", role: "user", text: "Edited", createdAt, clientRequestId: "mine" };
  const reply = { ...answer, id: "reply" };
  const local = [user, answer];
  const links = new Map([["other", "other-recorded"]]);
  const active = reconcileWorkbenchMessages([echo, reply], [user, { ...answer, streaming: true }], links);
  expect(active.retired.size).toBe(0);
  expect(active.links.get(user.id)).toBe(echo.id);
  expect(active.links.get(answer.id)).toBe(reply.id);
  const complete = reconcileWorkbenchMessages([echo, reply], local, active.links);
  expect(complete.retired).toEqual(new Set([user.id, answer.id]));
  expect(complete.links).toEqual(links);
  expect(complete.messages).toEqual([echo, reply]);
  expect(reconcileWorkbenchMessages([echo], local, active.links).retired.size).toBe(0);
  expect(reconcileWorkbenchMessages([echo, { ...reply, streaming: true }], local, active.links).retired.size).toBe(0);
  expect(reconcileWorkbenchMessages([echo, reply], [{ ...user, delivery: "unknown" }], links).retired.size).toBe(0);
  const weak = { ...echo, text: user.text, clientRequestId: undefined };
  expect(reconcileWorkbenchMessages([weak, reply], local, links).retired.size).toBe(0);
});

it("remembers several identified prompts across acceptance and delayed replies without metadata", () => {
  const createdAt = "2026-12-19T00:00:00Z";
  const users: ChatMessage[] = ["first", "second"].map(id => ({
    id, clientRequestId: id, role: "user", text: id, delivery: "accepted", createdAt,
  }));
  const replies: ChatMessage[] = users.map(user => ({
    id: user.id + "-a", role: "assistant", text: "answer " + user.text, createdAt,
  }));
  const local = users.flatMap((user, index) => [user, replies[index]]);
  const echoes = users.map(user => ({ ...user, id: "saved-" + user.id, delivery: undefined }));
  const first = reconcileWorkbenchMessages(echoes, local, new Map());
  const withoutIds = echoes.map(row => ({ ...row, clientRequestId: undefined }));
  const waiting = reconcileWorkbenchMessages(withoutIds, local, first.links, first.earlyEcho);
  expect(waiting.retired.size).toBe(0);
  const saved = withoutIds.flatMap((user, i) => [user, { ...replies[i], id: "saved-" + replies[i].id }]);
  const completed = reconcileWorkbenchMessages(saved, local, waiting.links, waiting.earlyEcho);
  expect(completed.retired).toEqual(new Set(local.map(message => message.id)));
  expect(completed.earlyEcho).toBeUndefined();
  expect(completed.links.size).toBe(0);
});

it("keeps ambiguous, unbounded and mismatched daemon pairs local", () => {
  const createdAt = "2026-12-19T00:00:00Z";
  const user: ChatMessage = { id: "local", role: "user", text: "Repeated", createdAt,
    clientRequestId: "mine", delivery: "accepted", submissionEndedAtMs: Date.parse(createdAt) + 10 };
  const answer: ChatMessage = { id: "local-a", role: "assistant", createdAt, text: "Done" };
  const prompt: ChatMessage = { id: "u", role: "user", text: user.text, createdAt };
  const reply = { ...answer, id: "a" };
  const pair = [user, answer];
  const ambiguous = [prompt, reply, { ...prompt, id: "u2" }, { ...reply, id: "a2" }];
  const first = reconcileWorkbenchMessages(ambiguous, pair, new Map());
  expect(first.links.size).toBe(0);
  expect(first.messages).toHaveLength(6);
  const pinned = reconcileWorkbenchMessages([prompt, reply], pair, new Map());
  expect(pinned.retired.size).toBe(0);
  expect(pinned.links.size).toBe(2);
  const nowAmbiguous = reconcileWorkbenchMessages(ambiguous, pair, pinned.links);
  expect(nowAmbiguous.retired.size).toBe(0);
  expect(nowAmbiguous.links).toEqual(pinned.links);
  expect(reconcileWorkbenchMessages([], pair, nowAmbiguous.links).messages).toEqual(pair);
  expect(reconcileWorkbenchMessages([prompt, { ...reply, text: "Other" }], pair, pinned.links).retired.size).toBe(0);
  const late = { ...prompt, createdAt: "2026-12-19T00:01:00Z" };
  expect(reconcileWorkbenchMessages([late, reply], pair, pinned.links).retired.size).toBe(0);
  const complete = reconcileWorkbenchMessages([prompt, reply], pair, pinned.links);
  expect(complete.retired).toEqual(new Set(["local", "local-a"]));
  expect(complete.links.size).toBe(0);
});

it("keeps the composer live while a turn runs and labels each explicit send honestly", async () => {
  const turn = deferred<typeof done>();
  vi.spyOn(daemon, "sendDaemonWebPrompt").mockResolvedValue(done).mockReturnValueOnce(turn.promise);
  const steer = vi.spyOn(midTurn, "steerThread").mockResolvedValue(queued)
    .mockResolvedValueOnce({ ...queued, status: "steered" });
  render(chat());
  expect(screen.queryByRole("button", { name: "Steer" })).toBeNull();
  submit("First");
  expect(draft().disabled || draft().readOnly).toBe(false);
  const long = "Change course.\nUse the other file.";
  type(long);
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Steer" })); });
  expect(steer).toHaveBeenLastCalledWith("alpha", long, expect.any(String), expect.any(String));
  expect(screen.getByText("Steered")).toBeTruthy();
  expect(draft().value).toBe("");
  type("And\nthis");
  await act(async () => { fireEvent.keyDown(draft(), { key: "Enter", ctrlKey: true }); });
  expect(steer).toHaveBeenCalledTimes(2);
  expect(screen.getAllByText("Steered")).toHaveLength(1);
  expect(screen.getByText("Queued for current turn")).toBeTruthy();
  type("Later");
  fireEvent.click(screen.getByRole("button", { name: "Queue" }));
  expect(steer).toHaveBeenCalledTimes(2);
  expect(screen.getByText("Queued for next turn")).toBeTruthy();
  await act(async () => turn.resolve(done));
});

it("shows why an emergency stop refused a steer and gives the text back", async () => {
  vi.spyOn(daemon, "sendDaemonWebPrompt").mockReturnValue(new Promise(() => {}));
  vi.spyOn(midTurn, "steerThread").mockRejectedValue(new midTurn.SteerError("stopped"));
  render(chat());
  submit("First");
  type("Correction");
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Steer" })); });
  expect(screen.getByText(/Not sent: Emergency stop is on/)).toBeTruthy();
  expect(screen.queryByText("Steered")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Restore to composer" }));
  expect(draft().value).toBe("Correction");
});

it("sends an explicit Steer ahead of messages queued for the next turn, in Steer order", async () => {
  const turn = deferred<typeof done>();
  const receipt = deferred<midTurn.SteerReceipt>();
  const web = vi.spyOn(daemon, "sendDaemonWebPrompt").mockResolvedValue(done).mockReturnValueOnce(turn.promise);
  const steer = vi.spyOn(midTurn, "steerThread").mockResolvedValue(queued).mockReturnValueOnce(receipt.promise);
  render(chat());
  submit("Parent");
  const press = async (value: string, name: string) => {
    type(value);
    await act(async () => { fireEvent.click(screen.getByRole("button", { name })); });
  };
  await press("Later", "Queue");
  await press("Now", "Steer");
  expect(steer).toHaveBeenCalledOnce();
  await press("Then this", "Steer");
  expect(steer).toHaveBeenCalledOnce();
  await act(async () => receipt.resolve(queued));
  expect(steer.mock.calls.map(call => call[1])).toEqual(["Now", "Then this"]);
  expect(web).toHaveBeenCalledOnce();
  expect(screen.getAllByText("Queued for next turn")).toHaveLength(1);
  await act(async () => turn.resolve(done));
  expect(web.mock.calls.map(([request]) => request.prompt)).toEqual(["Parent", "Later"]);
});
