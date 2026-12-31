// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { ApprovalCard, ApprovalCheckInput, ApprovalOutcome, ApprovalQuestion, ApprovalSecretMetadata, ApprovalSection } from "../../generated/v1-approvals";
import { V1_ROUTES } from "../../generated/v1-client";
import { OwnerApiError, ownerApi, parseT3Section, type OwnerApi } from "../../humanApprovals";
import { T3ThreadReader } from "../../t3ThreadReader";
import { T3ThreadTranscript } from "../T3ThreadTranscript";
import { OwnerRequests } from "./ApprovalInboxPanel";
import { buildAnswers } from "./approvalInteractionModel";
import { BACKOFF_MS, InteractionStore, POLL_MS, interactionStore, ownerPendingLabel } from "./useInteractions";

const T3_ID = `t3r-${"a".repeat(48)}`;
const SECRET_ID = `sec_${"b".repeat(32)}`;
const UUID_V4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

const card = (patch: Partial<ApprovalCard> = {}): ApprovalCard => ({
  id: T3_ID, revision: "1".repeat(64), action_sha256: "2".repeat(64), thread_id: "thread-1", run_id: "run-1",
  project_id: "project-1", requested_by: "codex", requested_at: "2026-12-29T00:00:00Z", state: "pending",
  body: { kind: "approval", title: "Run tests", action: "npm test", target: "desktop", scope: "Once", effect: "Reads files",
    allowed: ["accept", "decline"] },
  ...patch,
});
const question = (patch: Partial<ApprovalQuestion>): ApprovalQuestion => ({
  id: "q1", text: "Which branch?", mode: "single", required: true, allow_text: false,
  options: [{ id: "o1", label: "dev", description: "" }, { id: "o2", label: "staging", description: "" }], ...patch,
});
const secret: ApprovalSecretMetadata = {
  request_id: SECRET_ID, label: "Test key", hint: "From the vault", delivery: "file",
  created_at: "2026-12-29T00:00:00Z", expires_at: "2026-12-29T01:00:00Z",
};
const section = (items: ApprovalCard[], patch: Partial<ApprovalSection> = {}): ApprovalSection =>
  ({ status: "ok", truncated: false, items, ...patch });
const receipt = (id: string, input: ApprovalCheckInput, status: ApprovalOutcome) => ({
  schema_version: 1, ok: status === "recorded", id, revision: input.revision, action_sha256: input.action_sha256,
  attemptId: input.attemptId, status,
});

function fakeApi(items: ApprovalCard[], secrets: ApprovalSecretMetadata[] = []) {
  return {
    signIn: vi.fn<OwnerApi["signIn"]>(async () => {}),
    signOut: vi.fn<OwnerApi["signOut"]>(async () => {}),
    t3Requests: vi.fn<OwnerApi["t3Requests"]>(async () => section(items)),
    respond: vi.fn<OwnerApi["respond"]>(async (id, input) => receipt(id, input, "recorded")),
    check: vi.fn<OwnerApi["check"]>(async (id, input) => receipt(id, input, "recorded")),
    secrets: vi.fn<OwnerApi["secrets"]>(async () => secrets),
    submitSecret: vi.fn<OwnerApi["submitSecret"]>(async id =>
      ({ schema_version: 1, ok: true, request_id: id, status: "submitted" })),
    cancelSecret: vi.fn<OwnerApi["cancelSecret"]>(async id =>
      ({ schema_version: 1, ok: true, request_id: id, status: "cancelled" })),
  };
}

async function open(api: ReturnType<typeof fakeApi>) {
  const store = new InteractionStore(api);
  await act(async () => { render(<OwnerRequests store={store} />); });
  return store;
}
const button = (name: string | RegExp) => screen.getByRole("button", { name }) as HTMLButtonElement;
const click = (name: string | RegExp) => act(async () => { fireEvent.click(button(name)); });
const approve = async () => { await click("Approve once"); await click("Confirm: Approve once"); };

const tick = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
const setHidden = (hidden: boolean) => act(async () => {
  Object.defineProperty(document, "hidden", { configurable: true, value: hidden });
  document.dispatchEvent(new Event("visibilitychange"));
});

beforeEach(() => { vi.useFakeTimers(); });
afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  Reflect.deleteProperty(document, "hidden");
});

it("sends one approval after an explicit confirmation", async () => {
  const api = fakeApi([card()]);
  await open(api);
  expect(screen.getByText("npm test")).toBeTruthy();
  expect(screen.queryByRole("button", { name: "Cancel request" })).toBeNull();
  await click("Approve once");
  expect(api.respond).not.toHaveBeenCalled();
  await click("Confirm: Approve once");
  expect(api.respond).toHaveBeenCalledTimes(1);
  const [id, input] = api.respond.mock.calls[0];
  expect(id).toBe(T3_ID);
  expect(input).toEqual({
    revision: "1".repeat(64), action_sha256: "2".repeat(64), attemptId: expect.stringMatching(UUID_V4),
    reply: { kind: "approval", decision: "accept" },
  });
  expect(screen.getByRole("status").textContent).toBe("Recorded.");
  expect(button("Approve once").disabled).toBe(true);
});

it("sends typed answers once every required question is answered", async () => {
  const questions = [question({}), question({ id: "q2", text: "Notes", mode: "text", options: [], required: false })];
  const api = fakeApi([card({ body: { kind: "question", questions } })]);
  await open(api);
  await click("Send answers");
  expect(screen.getByRole("alert").textContent).toContain("Answer required");
  fireEvent.click(screen.getByRole("radio", { name: "staging" }));
  fireEvent.change(screen.getByRole("textbox", { name: "Notes" }), { target: { value: "after lunch" } });
  await click("Send answers");
  expect(api.respond.mock.calls.map(call => call[1].reply)).toEqual([{ kind: "question", answers: [
    { kind: "single", question_id: "q1", option_id: "o2" }, { kind: "text", question_id: "q2", text: "after lunch" },
  ] }]);
});

it("refuses answers the question does not allow", () => {
  const draft = (options: string[], text = "") => ({ q1: { options, text } });
  expect(buildAnswers([question({})], draft([], "typed")).ok).toBe(false);
  expect(buildAnswers([question({})], draft(["other"])).ok).toBe(false);
  expect(buildAnswers([question({ required: false })], {}).ok).toBe(false);
  expect(buildAnswers([question({ allow_text: true })], draft([], "x".repeat(2001))).ok).toBe(false);
  expect(buildAnswers([question({ mode: "multiple" })], draft(["o1", "o2"]))).toEqual({
    ok: true, answers: [{ kind: "multiple", question_id: "q1", option_ids: ["o1", "o2"] }],
  });
});

it("shows a T3 secret as read-only", async () => {
  await open(fakeApi([card({ body: { kind: "secret", label: "Deploy key", hint: "", delivery: "t3_only" } })]));
  const item = within(screen.getByRole("list", { name: "T3 requests" }));
  expect(item.getByText("Waiting in T3")).toBeTruthy();
  expect(item.getByText("Complete in T3")).toBeTruthy();
  expect(item.queryByRole("button")).toBeNull();
});

it("submits a native secret from a masked field and keeps no copy", async () => {
  const api = fakeApi([], [secret]);
  await open(api);
  await click("Enter secret: Test key");
  const field = screen.getByLabelText("Secret value") as HTMLInputElement;
  expect(field.type).toBe("password");
  expect(document.activeElement).toBe(field);
  fireEvent.change(field, { target: { value: "s3cret" } });
  await click("Submit secret");
  expect(api.submitSecret.mock.calls).toEqual([[SECRET_ID, "s3cret"]]);
  expect(field.value).toBe("");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(document.body.innerHTML).not.toContain("s3cret");
});

it("clears the secret field on Escape without sending", async () => {
  const api = fakeApi([], [secret]);
  await open(api);
  await click("Enter secret: Test key");
  const field = screen.getByLabelText("Secret value") as HTMLInputElement;
  fireEvent.change(field, { target: { value: "s3cret" } });
  fireEvent.keyDown(field, { key: "Escape" });
  expect(field.value).toBe("");
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(api.submitSecret).not.toHaveBeenCalled();
});

it.each([
  ["a 202 receipt", async (id: string, input: ApprovalCheckInput) => receipt(id, input, "unconfirmed")],
  ["a lost reply", async () => { throw new OwnerApiError("no_reply", null, true); }],
  ["an unknown server error", async () => { throw new OwnerApiError("refused", 500, true); }],
])("after %s only checks the saved attempt", async (_name, reply) => {
  const api = fakeApi([card()]);
  api.respond.mockImplementation(reply);
  await open(api);
  await approve();
  expect(button("Approve once").disabled).toBe(true);
  // Reading the list again must not unlock the card.
  await click("Refresh");
  expect(button("Approve once").disabled).toBe(true);
  await click("Check status");
  const { reply: _reply, ...attempt } = api.respond.mock.calls[0][1];
  expect(api.check.mock.calls).toEqual([[T3_ID, attempt]]);
  expect(api.respond).toHaveBeenCalledTimes(1);
  expect(screen.getByRole("status").textContent).toBe("Recorded.");
});

it("reports t3_rpc_unavailable without sending again", async () => {
  const api = fakeApi([card()]);
  api.respond.mockRejectedValue(new OwnerApiError("t3_rpc_unavailable", 503, true));
  await open(api);
  await approve();
  expect(screen.getByRole("alert").textContent)
    .toBe("T3 reply channel unavailable. Complete in T3 or retry when T3 reconnects.");
  await click("Refresh");
  expect(api.respond).toHaveBeenCalledTimes(1);
  expect(api.check).not.toHaveBeenCalled();
});

it("lets the owner try again after reply_busy, with a new attempt", async () => {
  const api = fakeApi([card()]);
  api.respond.mockRejectedValueOnce(new OwnerApiError("reply_busy", 429, true));
  await open(api);
  await approve();
  expect(screen.getByRole("alert").textContent).toBe("Another reply is in flight. Wait, then try again.");
  expect(screen.queryByRole("button", { name: "Check status" })).toBeNull();
  expect(button("Approve once").disabled).toBe(false);
  await approve();
  const [first, second] = api.respond.mock.calls.map(call => call[1].attemptId);
  expect(second).not.toBe(first);
  expect(api.check).not.toHaveBeenCalled();
  expect(screen.getByRole("status").textContent).toBe("Recorded.");
});

it.each([
  ["unconfirmed", true, "An earlier reply is not confirmed. Review the request in T3."],
  ["pending", false, null],
] as const)("drops a conflicting attempt and follows the listed state: %s", async (state, locked, text) => {
  const api = fakeApi([card()]);
  api.respond.mockRejectedValue(new OwnerApiError("attempt_conflict", 409, true));
  await open(api);
  await approve();
  expect(button("Approve once").disabled).toBe(true);
  expect(screen.queryByRole("button", { name: "Check status" })).toBeNull();
  api.t3Requests.mockResolvedValue(section([card({ state })]));
  await tick(POLL_MS);
  expect(button("Approve once").disabled).toBe(locked);
  expect(screen.queryByRole("status")?.textContent ?? null).toBe(text);
  expect(screen.queryByRole("button", { name: "Check status" })).toBeNull();
  expect(api.check).not.toHaveBeenCalled();
});

it("does not cancel a secret from a list that failed", async () => {
  const api = fakeApi([], [secret]);
  const store = await open(api);
  api.secrets.mockRejectedValue(new OwnerApiError("no_reply", null, true));
  await tick(POLL_MS);
  expect(button("Enter secret: Test key").disabled).toBe(true);
  expect(button("Cancel request: Test key").disabled).toBe(true);
  await act(async () => { await store.cancelSecret(SECRET_ID); });
  expect(api.cancelSecret).not.toHaveBeenCalled();
});

it("clears a typed secret when the window is hidden", async () => {
  const api = fakeApi([], [secret]);
  await open(api);
  await click("Enter secret: Test key");
  const field = screen.getByLabelText("Secret value") as HTMLInputElement;
  fireEvent.change(field, { target: { value: "s3cret" } });
  await setHidden(true);
  expect(field.value).toBe("");
  await setHidden(false);
  expect((screen.getByLabelText("Secret value") as HTMLInputElement).value).toBe("");
  expect(api.submitSecret).not.toHaveBeenCalled();
});

it("stops replies on replies_stopped but still lets a secret be cancelled", async () => {
  const api = fakeApi([card()], [secret]);
  api.respond.mockRejectedValue(new OwnerApiError("replies_stopped", 503, true));
  await open(api);
  await approve();
  expect(screen.getAllByText("Replies paused by Emergency Stop. Clear ESTOP to resume.").length).toBeGreaterThan(0);
  expect(button("Approve once").disabled).toBe(true);
  expect(button("Enter secret: Test key").disabled).toBe(true);
  await act(async () => { await vi.advanceTimersByTimeAsync(POLL_MS); });
  expect(button("Approve once").disabled).toBe(true);
  await click("Cancel request: Test key");
  expect(api.cancelSecret).toHaveBeenCalledTimes(1);
  await click("Refresh");
  expect(button("Approve once").disabled).toBe(false);
});

it("shows needs_enrollment as unknown, never as zero", async () => {
  const api = fakeApi([]);
  api.t3Requests.mockResolvedValue(section([], { status: "needs_enrollment" }));
  const store = await open(api);
  expect(screen.getByText("Confirm ownership on this computer to answer T3 requests.")).toBeTruthy();
  expect(screen.queryByText("No open T3 requests.")).toBeNull();
  expect(ownerPendingLabel(store.getSnapshot())).toBe("Unknown");
});

it("hides requests when the session ends and does not replay after sign-in", async () => {
  const api = fakeApi([card()], [secret]);
  api.respond.mockRejectedValue(new OwnerApiError("owner_session_ended", 401, true));
  await open(api);
  await approve();
  expect(screen.queryByText("npm test")).toBeNull();
  expect(screen.queryByText("Test key")).toBeNull();
  fireEvent.change(screen.getByLabelText("Username"), { target: { value: "owner" } });
  const password = screen.getByLabelText("Password") as HTMLInputElement;
  fireEvent.change(password, { target: { value: "pass" } });
  await click("Sign in");
  expect(api.signIn.mock.calls).toEqual([["owner", "pass"]]);
  expect(password.value).toBe("");
  expect(screen.getByText("npm test")).toBeTruthy();
  expect(api.respond).toHaveBeenCalledTimes(1);
});

it("does not show the cards again from a read that began before the session ended", async () => {
  const api = fakeApi([card()], [secret]);
  await open(api);
  let finish = () => {};
  api.t3Requests.mockImplementationOnce(() => new Promise(resolve => { finish = () => resolve(section([card()])); }));
  await tick(POLL_MS);
  api.respond.mockRejectedValue(new OwnerApiError("unauthorized", 401, true));
  await approve();
  expect(screen.queryByText("npm test")).toBeNull();
  await act(async () => finish());
  expect(screen.queryByText("npm test")).toBeNull();
  expect(screen.queryByText("Test key")).toBeNull();
  expect(screen.getByRole("form", { name: "Owner sign-in" })).toBeTruthy();
});

it("keeps a new session when a reply from the old one is refused late", async () => {
  const api = fakeApi([card()]);
  let refuse = () => {};
  api.respond.mockImplementation(() =>
    new Promise((_resolve, reject) => { refuse = () => reject(new OwnerApiError("owner_session_ended", 401, true)); }));
  const store = await open(api);
  await approve();
  await act(async () => { await store.signIn("owner", "pass"); });
  await act(async () => refuse());
  expect(screen.getByText("npm test")).toBeTruthy();
  expect(store.getSnapshot().signInNeeded).toBe(false);
});

it("says the password was wrong when sign-in returns 401", async () => {
  const api = fakeApi([]);
  api.t3Requests.mockResolvedValue(null);
  api.signIn.mockRejectedValue(new OwnerApiError("unauthorized", 401, true));
  await open(api);
  fireEvent.change(screen.getByLabelText("Username"), { target: { value: "owner" } });
  fireEvent.change(screen.getByLabelText("Password"), { target: { value: "bad" } });
  await click("Sign in");
  expect(screen.getByText("Wrong username or password.")).toBeTruthy();
});

it("treats a new revision as a new request and keeps the last cards read-only offline", async () => {
  const api = fakeApi([card()]);
  api.respond.mockRejectedValue(new OwnerApiError("stale_request", 409, true));
  await open(api);
  await approve();
  expect(screen.getByRole("alert").textContent).toContain("Request changed or moved");
  api.t3Requests.mockResolvedValue(section([card({ revision: "3".repeat(64) })], { truncated: true }));
  await act(async () => { await vi.advanceTimersByTimeAsync(POLL_MS); });
  expect(button("Approve once").disabled).toBe(false);
  expect(screen.getByText(/More requests in T3/)).toBeTruthy();
  api.t3Requests.mockResolvedValue(section([], { status: "offline" }));
  await act(async () => { await vi.advanceTimersByTimeAsync(POLL_MS); });
  expect(button("Approve once").disabled).toBe(true);
  const reads = api.t3Requests.mock.calls.length;
  await act(async () => { await vi.advanceTimersByTimeAsync(BACKOFF_MS - 1); });
  expect(api.t3Requests).toHaveBeenCalledTimes(reads);
});

it("locks the inbox and the open thread together", async () => {
  vi.useRealTimers();
  vi.spyOn(ownerApi, "t3Requests").mockResolvedValue(section([card(), card({ id: `t3r-${"c".repeat(48)}`, thread_id: "other" })]));
  vi.spyOn(ownerApi, "secrets").mockResolvedValue([]);
  let finish = () => {};
  const respond = vi.spyOn(ownerApi, "respond").mockImplementation((id, input) =>
    new Promise(resolve => { finish = () => resolve(receipt(id, input, "recorded")); }));
  const reader = new T3ThreadReader(async () => ({ messages: [], next_before_id: null }));
  render(<><OwnerRequests store={interactionStore} /><T3ThreadTranscript threadId="t3:thread-1" reader={reader} /></>);
  const thread = within(await screen.findByRole("region", { name: "Requests in this thread" }));
  const inbox = within(screen.getByRole("list", { name: "T3 requests" }));
  expect(thread.getAllByRole("button", { name: "Approve once" })).toHaveLength(1);
  // Arm both copies, then click both before React renders again.
  fireEvent.click(thread.getByRole("button", { name: "Approve once" }));
  fireEvent.click(inbox.getAllByRole("button", { name: "Approve once" })[0]);
  const confirm = screen.getAllByRole("button", { name: "Confirm: Approve once" });
  expect(confirm).toHaveLength(2);
  act(() => { for (const copy of confirm) copy.click(); });
  expect(respond).toHaveBeenCalledTimes(1);
  expect((thread.getByRole("button", { name: "Approve once" }) as HTMLButtonElement).disabled).toBe(true);
  expect((inbox.getAllByRole("button", { name: "Approve once" })[0] as HTMLButtonElement).disabled).toBe(true);
  await act(async () => finish());
  expect(screen.getAllByText("Recorded.")).toHaveLength(2);
});

it("drops cards it cannot read and says the list is incomplete", () => {
  const parse = (items: unknown[]) => parseT3Section({ schema_version: 1, ok: true, t3: { status: "ok", truncated: false, items } });
  expect(parse([card()])).toEqual(section([card()]));
  expect(parse([card(), card({ revision: "3".repeat(64) })])).toEqual(section([card()], { truncated: true }));
  expect(parse([card(), card({ id: "apr-1" })])).toEqual(section([card()], { truncated: true }));
  expect(parse([{ ...card(), body: { kind: "approval", allowed: ["always"] } }])).toEqual(section([], { truncated: true }));
  expect(parseT3Section({ schema_version: 1, ok: true })).toBeNull();
});

it("uses the browser session without a bearer and never retries", async () => {
  const fetcher = vi.fn(async (_path: string, _init: RequestInit) => new Response(JSON.stringify({
    schema_version: 1, ok: false, error: { code: "reply_busy" },
  }), { status: 429 }));
  vi.stubGlobal("fetch", fetcher);
  const input = {
    revision: "1".repeat(64), action_sha256: "2".repeat(64), attemptId: "11111111-1111-4111-8111-111111111111",
    reply: { kind: "approval", decision: "accept" } as const,
  };
  await expect(ownerApi.respond(T3_ID, input)).rejects.toMatchObject({ code: "reply_busy", status: 429, sent: true });
  await expect(ownerApi.respond("apr-1", input)).rejects.toMatchObject({ code: "invalid_input", sent: false });
  expect(fetcher).toHaveBeenCalledTimes(1);
  const [path, init] = fetcher.mock.calls[0];
  expect(path).toBe(V1_ROUTES.postApprovalsIdRespond.replace("{id}", T3_ID));
  expect(init).toMatchObject({ method: "POST", credentials: "same-origin", redirect: "error", cache: "no-store" });
  expect(Object.keys(init.headers as object)).toEqual(["Accept", "Content-Type"]);
});

it("uses the typed native commands in the desktop app", async () => {
  const fetcher = vi.fn();
  vi.stubGlobal("fetch", fetcher);
  vi.stubGlobal("isTauri", true);
  const calls: [string, unknown][] = [];
  mockIPC((command, args) => {
    calls.push([command, args]);
    if (command === "owner_login") return { authenticated: true };
    throw { code: "owner_session_required", status: null, sent: false };
  });
  try {
    await ownerApi.signIn("owner", "pass");
    await expect(ownerApi.t3Requests()).rejects.toMatchObject({ code: "owner_session_required", sent: false });
    await expect(ownerApi.submitSecret(SECRET_ID, "v")).rejects.toMatchObject({ sent: false });
    expect(calls).toEqual([
      ["owner_login", { username: "owner", password: "pass" }],
      ["owner_list_approvals", {}],
      ["owner_submit_secret", { id: SECRET_ID, value: "v" }],
    ]);
    expect(fetcher).not.toHaveBeenCalled();
  } finally {
    clearMocks();
  }
});
