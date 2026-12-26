// @vitest-environment jsdom
import { Suspense } from "react";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import * as daemon from "../../daemonThreads";
import { findWorkbenchPanel, WorkbenchPanelHost } from "../../panelWorkbench/panelRegistry";
import { WorkbenchChatContext } from "./WorkbenchChatContext";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

function chat(id: string | null, live = true, archived = false, messages: daemon.DaemonThreadMessage[] = []) {
  const thread: daemon.DaemonThreadRecord | null = id ? {
    id, title: "Selected " + id, archived, provider: "auto", model: "auto",
    created_at: "2026-12-19T00:00:00Z", updated_at: "2026-12-19T00:00:00Z", messages,
  } : null;
  return (
    <WorkbenchChatContext.Provider value={{ thread, live }}>
      <Suspense fallback={null}>
        <WorkbenchPanelHost panel={findWorkbenchPanel("live-chat")!} />
      </Suspense>
    </WorkbenchChatContext.Provider>
  );
}

const photo = () => new File(["image"], "screen.png", { type: "image/png" });
const receipt = { upload_id: "att-image", name: "screen.png", mime: "image/png", bytes: 5 };
const send = () => fireEvent.click(screen.getByRole("button", { name: "Send" }));
const draft = () => screen.getByLabelText("Prompt") as HTMLTextAreaElement;
const attach = () => fireEvent.paste(draft(), { clipboardData: { files: [photo()] } });

it("hydrates during a pending send and reconciles the recorded turn across page refreshes and switches", async () => {
  let finish!: () => void;
  const web = vi.spyOn(daemon, "sendDaemonWebPrompt").mockImplementation(() =>
    new Promise(resolve => { finish = () => resolve({ ok: true, reply: "New reply" }); }));
  const view = render(chat("alpha"));
  await screen.findByLabelText("Prompt");
  fireEvent.change(draft(), { target: { value: "Repeat" } });
  send();
  const rows = () => Array.from(screen.getByRole("log").querySelectorAll("article"));
  const history: daemon.DaemonThreadMessage[] = [
    { id: "old", role: "user", content: "Repeat", created_at: "2020-01-01T00:00:00Z" },
    { id: "old-a", role: "assistant", content: "Old reply", created_at: "2020-01-01T00:00:01Z" },
  ];
  view.rerender(chat("alpha", true, false, history));
  expect(rows()).toHaveLength(4);
  expect(rows()[1].textContent).toContain("Old reply");
  expect(rows()[3].textContent).toContain("Streaming");
  const created_at = new Date().toISOString();
  const current: daemon.DaemonThreadMessage[] = [...history, { id: "new", role: "user", content: "Repeat", created_at }];
  view.rerender(chat("alpha", true, false, current));
  expect(rows()).toHaveLength(4);
  await act(async () => finish());
  expect(rows()[3].textContent).toContain("New reply");
  const reply: daemon.DaemonThreadMessage = { id: "new-a", role: "assistant", content: "New reply", created_at };
  const refreshed: daemon.DaemonThreadMessage[] = [...current, reply, reply,
    { id: "later", role: "assistant", content: "Elsewhere", created_at }];
  view.rerender(chat("alpha", true, false, refreshed));
  view.rerender(chat("alpha", true, false, [...refreshed]));
  expect(rows()).toHaveLength(5);
  expect(rows()[4].textContent).toContain("Elsewhere");
  view.rerender(chat("alpha", true, false, [...refreshed, { ...reply, content: "Corrected" }]));
  expect(rows()).toHaveLength(5);
  expect(rows()[3].textContent).toContain("Corrected");
  view.rerender(chat("beta", true, false, [{ ...reply, content: "Beta" }]));
  expect(rows()).toHaveLength(1);
  expect(rows()[0].textContent).toContain("Beta");
  view.rerender(chat("alpha", true, false, refreshed));
  expect(rows()).toHaveLength(5);
  expect(web).toHaveBeenCalledTimes(1);
});

it("retires a uniquely pinned daemon turn without request metadata when the workbench page rolls", async () => {
  let resolve!: (reply: { ok: boolean; reply: string }) => void;
  const web = vi.spyOn(daemon, "sendDaemonWebPrompt").mockImplementation(() => new Promise(done => { resolve = done; }));
  const view = render(chat("alpha"));
  fireEvent.change(await screen.findByLabelText("Prompt"), { target: { value: "Question" } });
  send();
  const created_at = new Date().toISOString();
  const prompt: daemon.DaemonThreadMessage = { id: "saved", role: "user", content: "Question", created_at };
  const answer: daemon.DaemonThreadMessage = { id: "reply", role: "assistant", content: "Saved answer", created_at };
  await act(async () => resolve({ ok: true, reply: answer.content }));
  fireEvent.change(draft(), { target: { value: "Draft" } });
  view.rerender(chat("alpha", true, false, [prompt]));
  expect(screen.getByText(answer.content)).toBeTruthy();
  view.rerender(chat("alpha", true, false, [prompt, answer]));
  expect(screen.getAllByText(answer.content)).toHaveLength(1);
  view.rerender(chat("alpha", true, false, [{ ...answer, id: "later", content: "Later" }]));
  expect(screen.getByText("Later")).toBeTruthy();
  expect(screen.queryByText(prompt.content)).toBeNull();
  expect(screen.queryByText(answer.content)).toBeNull();
  expect(draft().value).toBe("Draft");
  expect(web).toHaveBeenCalledOnce();
});

it("keeps the original image and file chip when an attachment-only turn is hydrated", async () => {
  vi.spyOn(daemon, "uploadDaemonAttachment").mockResolvedValue({ ...receipt, upload_id: "att-photo.png" });
  const read = vi.spyOn(daemon, "readDaemonImage").mockResolvedValue("data:image/png;base64,aW1hZ2U=");
  vi.spyOn(daemon, "sendDaemonWebPrompt").mockResolvedValue({ ok: true, reply: "Received" });
  const view = render(chat("alpha"));
  await screen.findByLabelText("Prompt");
  attach();
  send();
  const image = await screen.findByAltText("att-photo.png");
  const created_at = "2020-01-01T00:00:00Z";
  const history: daemon.DaemonThreadMessage[] = [
    { id: "old", role: "system", content: "Older", created_at },
    { id: "photo", role: "user", content: "Review the attached files.", created_at,
      metadata: { upload_ids: ["att-photo.png"] } },
    { id: "reply", role: "assistant", content: "Received", created_at },
  ];
  view.rerender(chat("alpha", true, false, history));
  view.rerender(chat("alpha", true, false, history.map(row => ({ ...row, metadata: null }))));
  expect(screen.getByRole("log").querySelectorAll("article")).toHaveLength(3);
  expect(screen.getByLabelText("Message attachments").textContent).toContain("screen.png");
  expect(screen.getByAltText("att-photo.png")).toBe(image);
  expect(read).toHaveBeenCalledTimes(1);
});

it("keeps an unconfirmed submission restorable after its recorded prompt appears", async () => {
  const web = vi.spyOn(daemon, "sendDaemonWebPrompt").mockRejectedValue(new Error("lost response"));
  const view = render(chat("alpha"));
  await screen.findByLabelText("Prompt");
  fireEvent.change(draft(), { target: { value: "Verify" } });
  send();
  const created_at = new Date().toISOString();
  await screen.findByRole("button", { name: "Restore for retry" });
  view.rerender(chat("alpha", true, false, [
    { id: "old", role: "system", content: "History", created_at },
    { id: "echo", role: "user", content: "Verify", created_at },
  ]));
  expect(screen.getByRole("log").querySelectorAll("article")).toHaveLength(2);
  expect(screen.getByRole("alert").textContent).toContain("unconfirmed");
  fireEvent.click(screen.getByRole("button", { name: "Restore for retry" }));
  expect(draft().value).toBe("Verify");
  expect(web).toHaveBeenCalledTimes(1);
});

it("never treats an already visible identical prompt as a new send, even with a future timestamp", async () => {
  let finish!: () => void;
  vi.spyOn(daemon, "sendDaemonWebPrompt").mockImplementation(() =>
    new Promise(resolve => { finish = () => resolve({ ok: true, reply: "Done" }); }));
  const prior: daemon.DaemonThreadMessage = {
    id: "prior", role: "user", content: "Again", created_at: "2099-01-01T00:00:00Z",
  };
  const view = render(chat("alpha", true, false, [prior]));
  await screen.findByLabelText("Prompt");
  fireEvent.change(draft(), { target: { value: "Again" } });
  send();
  expect(screen.getByRole("log").querySelectorAll("article")).toHaveLength(3);
  await act(async () => finish());
  view.rerender(chat("alpha", true, false, [{ ...prior, content: "Updated history" }]));
  expect(screen.getByRole("log").textContent).toContain("Updated history");
  expect(screen.getByRole("log").textContent).toContain("Done");
});

it("retains a rejected upload and its restore action when history arrives", async () => {
  vi.spyOn(daemon, "uploadDaemonAttachment").mockRejectedValue(new Error("upload offline"));
  const web = vi.spyOn(daemon, "sendDaemonWebPrompt").mockRejectedValue(new Error("unexpected send"));
  const view = render(chat("alpha"));
  await screen.findByLabelText("Prompt");
  attach();
  send();
  await screen.findByRole("button", { name: "Restore to composer" });
  view.rerender(chat("alpha", true, false, [
    { id: "prior", role: "assistant", content: "History", created_at: "2020-01-01T00:00:00Z" },
  ]));
  expect(screen.getByRole("log").textContent).toContain("History");
  expect(screen.getByRole("alert").textContent).toContain("upload offline");
  fireEvent.click(screen.getByRole("button", { name: "Restore to composer" }));
  expect(await screen.findByAltText("screen.png")).toBeTruthy();
  expect(web).not.toHaveBeenCalled();
});

it("reuses the original upload and request after acknowledgement loss, without an automatic retry", async () => {
  const upload = vi.spyOn(daemon, "uploadDaemonAttachment").mockResolvedValue(receipt);
  const web = vi.spyOn(daemon, "sendDaemonWebPrompt")
    .mockRejectedValueOnce(new Error("lost response"))
    .mockResolvedValue({ ok: true, reply: "Received" });
  render(chat("alpha"));
  await screen.findByLabelText("Prompt");
  attach();
  expect(await screen.findByAltText("screen.png")).toBeTruthy();
  send();
  expect(screen.getByLabelText("Message attachments")).toBeTruthy();
  expect(screen.queryByLabelText("Attached files")).toBeNull();
  fireEvent.click(await screen.findByRole("button", { name: "Restore for retry" }));
  expect(await screen.findByAltText("screen.png")).toBeTruthy();
  expect(web).toHaveBeenCalledTimes(1);
  expect(web.mock.calls[0][0]).toEqual({
    thread_id: "alpha", record_in_thread: true, client_request_id: expect.any(String),
    attachments: [{ upload_id: "att-image" }], prompt: "Review the attached files.",
  });
  send();
  await waitFor(() => expect(screen.getByRole("log").textContent).toContain("Received"));
  expect(upload).toHaveBeenCalledExactlyOnceWith("data:image/png;base64,aW1hZ2U=", "screen.png");
  expect(web.mock.calls[1]).toEqual(web.mock.calls[0]);
  expect(screen.getAllByLabelText("Message attachments")).toHaveLength(1);
  expect(screen.queryByLabelText("Attached files")).toBeNull();
});

it("restores a document after upload failure and gives a changed draft a new request", async () => {
  const upload = vi.spyOn(daemon, "uploadDaemonAttachment")
    .mockRejectedValueOnce(new Error("offline"))
    .mockResolvedValue({ upload_id: "att-doc", name: "notes.txt", mime: "text/plain", bytes: 3 });
  const web = vi.spyOn(daemon, "sendDaemonWebPrompt")
    .mockResolvedValueOnce({ replayed: true, phase: "submitted" })
    .mockResolvedValue({ ok: true, reply: "Saved" });
  render(chat("alpha"));
  await screen.findByLabelText("Prompt");
  fireEvent.drop(draft(), { dataTransfer: { files: [new File(["doc"], "notes.txt")] } });
  fireEvent.change(draft(), { target: { value: "Read" } });
  send();
  fireEvent.click(await screen.findByRole("button", { name: "Restore to composer" }));
  expect(web).not.toHaveBeenCalled();
  expect(draft().value).toBe("Read");
  expect(screen.getByLabelText("Remove notes.txt")).toBeTruthy();
  send();
  fireEvent.click(await screen.findByRole("button", { name: "Restore for retry" }));
  fireEvent.change(draft(), { target: { value: "Edited" } });
  send();
  await waitFor(() => expect(web).toHaveBeenCalledTimes(2));
  expect(upload).toHaveBeenCalledTimes(2);
  expect(web.mock.calls[1][0].client_request_id).not.toBe(web.mock.calls[0][0].client_request_id);
  expect(web.mock.calls[1][0]).toMatchObject({ prompt: "Edited", attachments: [{ upload_id: "att-doc" }] });
});

it("protects a newer draft on uncertain delivery and treats a replacement photo as a new turn", async () => {
  const upload = vi.spyOn(daemon, "uploadDaemonAttachment")
    .mockResolvedValueOnce(receipt)
    .mockResolvedValue({ ...receipt, upload_id: "att-replaced" });
  const web = vi.spyOn(daemon, "sendDaemonWebPrompt")
    .mockRejectedValueOnce(new Error("timeout"))
    .mockResolvedValue({ ok: true, reply: "Received" });
  render(chat("alpha"));
  await screen.findByLabelText("Prompt");
  attach();
  send();
  fireEvent.change(draft(), { target: { value: "Keep this draft" } });
  const restore = await screen.findByRole("button", { name: "Restore for retry" });
  fireEvent.click(restore);
  expect(draft().value).toBe("Keep this draft");
  expect(screen.queryByLabelText("Attached files")).toBeNull();
  fireEvent.change(draft(), { target: { value: "" } });
  fireEvent.click(restore);
  fireEvent.click(screen.getByLabelText("Remove screen.png"));
  attach();
  send();
  await waitFor(() => expect(web).toHaveBeenCalledTimes(2));
  expect(upload).toHaveBeenCalledTimes(2);
  expect(web.mock.calls[1][0].client_request_id).not.toBe(web.mock.calls[0][0].client_request_id);
  expect(web.mock.calls[1][0].attachments).toEqual([{ upload_id: "att-replaced" }]);
});

it("keeps offline and archived drafts local and drops a late upload on thread switch", async () => {
  let finish!: (value: typeof receipt) => void;
  const upload = vi.spyOn(daemon, "uploadDaemonAttachment").mockImplementation(
    () => new Promise(resolve => { finish = resolve; }),
  );
  const web = vi.spyOn(daemon, "sendDaemonWebPrompt").mockResolvedValue({ ok: true, reply: "Done" });
  const view = render(chat(null));
  await screen.findByLabelText("Prompt");
  for (const mode of [chat(null), chat("alpha", false), chat("alpha", true, true)]) {
    view.rerender(mode);
    fireEvent.change(draft(), { target: { value: "Local" } });
    expect((screen.getByRole("button", { name: "Send" }) as HTMLButtonElement).disabled).toBe(true);
    fireEvent.keyDown(draft(), { key: "Enter" });
  }
  expect(web).not.toHaveBeenCalled();
  view.rerender(chat("alpha"));
  attach();
  send();
  await waitFor(() => expect(upload).toHaveBeenCalledTimes(1));
  view.rerender(chat("beta"));
  await act(async () => finish(receipt));
  expect(web).not.toHaveBeenCalled();
  expect(draft().value).toBe("");
  expect(screen.queryByLabelText("Message attachments")).toBeNull();
  fireEvent.change(draft(), { target: { value: "New" } });
  send();
  await waitFor(() => expect(web).toHaveBeenCalledTimes(1));
  expect(web.mock.calls[0][0]).toMatchObject({ thread_id: "beta", prompt: "New" });
  expect(web.mock.calls[0][0]).not.toHaveProperty("attachments");
});
