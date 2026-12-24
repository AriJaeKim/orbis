import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { shouldSteer, steerThread, SteerError, type SteerReceipt } from "./midTurn";
import { V1_ROUTES } from "./generated/v1-client";

const tauri = vi.hoisted(() => ({ invoke: vi.fn(), isTauri: vi.fn(() => false) }));
vi.mock("@tauri-apps/api/core", () => tauri);
const fetchMock = vi.fn<typeof fetch>();
const threadId = "mcp:launch:thread.1";
const requestId = "request-1";
const expectedRequestId = "parent.turn-1";
const message = "Please include\nthe second file.";
const send = () => steerThread(threadId, message, requestId);
const steer = { id: "steer_1", target_id: threadId, requestId, status: "waiting", message: "redacted" };
const reply = {
  schema_version: 1, ok: true, steer, delivery: "active_turn", target_active: true, queued_count: 2,
};
const receipt: SteerReceipt = { status: "queued", threadId, requestId, steerId: "steer_1", queuedCount: 2 };

beforeEach(() => {
  vi.resetAllMocks();
  tauri.isTauri.mockReturnValue(false);
  vi.stubGlobal("window", { location: { protocol: "https:" } });
  vi.stubGlobal("fetch", fetchMock);
});
afterEach(() => vi.unstubAllGlobals());

describe("Auto steer", () => {
  it("counts Unicode code points and requires a single nonblank line without attachments", () => {
    expect(shouldSteer("🙂".repeat(160), false)).toBe(true);
    expect(shouldSteer("x".repeat(161), false)).toBe(false);
    expect(shouldSteer("hi", true)).toBe(false);
    for (const text of ["", " \t ", "x\n", "\rx", "x\r\ny", "x\u0085y", "x\u2028y", "x\u2029y"]) {
      expect(shouldSteer(text, false)).toBe(false);
    }
  });
});

describe("steerThread", () => {
  it.each([undefined, expectedRequestId])("preserves the browser turn binding %s across cookie refresh", async (parent) => {
    fetchMock.mockResolvedValueOnce(new Response(null, { status: 401 }))
      .mockResolvedValueOnce(new Response()).mockResolvedValueOnce(Response.json(reply));
    await expect(steerThread(threadId, message, requestId, parent)).resolves.toEqual(receipt);
    const post = [V1_ROUTES.postPrompt + "/steer", expect.objectContaining({
      method: "POST", credentials: "same-origin",
      body: JSON.stringify({ thread_id: threadId, message, requestId, whenIdle: "reject", expectedRequestId: parent }),
    })];
    expect(fetchMock.mock.calls).toEqual([post, ["/", expect.objectContaining({ method: "GET" })], post]);
    expect(tauri.invoke).not.toHaveBeenCalled();
  });

  it("uses only the Tauri command and returns queue metadata without message text", async () => {
    tauri.isTauri.mockReturnValue(true);
    tauri.invoke.mockResolvedValueOnce(reply);
    await expect(send()).resolves.toEqual(receipt);
    expect(tauri.invoke.mock.calls).toStrictEqual([["daemon_steer_thread", { threadId, message, requestId }]]);
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it.each([["steered", "steered"], ["queued", "queued"], [undefined, "queued"]])(
    "reports delivered_mode %s as %s on both transports", async (delivered_mode, status) => {
      fetchMock.mockResolvedValueOnce(Response.json({ ...reply, delivered_mode }));
      await expect(send()).resolves.toEqual({ ...receipt, status });
      tauri.isTauri.mockReturnValue(true);
      tauri.invoke.mockResolvedValueOnce({ ...reply, delivered_mode });
      await expect(send()).resolves.toEqual({ ...receipt, status });
    });

  it.each([
    ["thread_idle", 409, "idle"], ["prompt_busy", 429, "busy"],
    ["steer_turn_mismatch", 409, "mismatch"], ["thread_prompt_already_running", 409, "busy"],
    ["duplicate_request_id", 409, "conflict"], ["client_request_id_conflict", 409, "conflict"],
    ["steer_queue_full", 429, "queue"], ["steer_queue_unavailable", 503, "queue"],
    ["steer_store_unavailable", 503, "queue"], ["estop_active", 503, "stopped"],
    ["estop_unavailable", 503, "stop_unknown"], ["invalid_request_id", 400, "invalid_input"],
    ["unknown_failure", 500, "delivery_unknown"], ["unknown_conflict", 409, "delivery_unknown"],
  ] as const)("classifies %s on both transports", async (daemonCode, status, code) => {
    const failure = { code, deliveryUnknown: code === "conflict" || code === "delivery_unknown" };
    fetchMock.mockResolvedValueOnce(Response.json({ error: { code: daemonCode } }, { status }));
    await expect(steerThread(threadId, message, requestId, expectedRequestId)).rejects.toMatchObject(failure);
    expect(JSON.parse(String(fetchMock.mock.calls[0][1]?.body))).toMatchObject({ expectedRequestId });
    tauri.isTauri.mockReturnValue(true);
    tauri.invoke.mockRejectedValueOnce({ code: "http_error", daemon_code: daemonCode });
    await expect(steerThread(threadId, message, requestId, expectedRequestId)).rejects.toMatchObject(failure);
    expect(tauri.invoke).toHaveBeenCalledWith("daemon_steer_thread", { threadId, message, requestId, expectedRequestId });
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(tauri.invoke).toHaveBeenCalledTimes(1);
  });

  it("does not claim the emergency stop is on when its state is unknown", () => {
    expect(new SteerError("stopped").message).toBe("Emergency stop is on. Message not sent.");
    expect(new SteerError("stop_unknown").message)
      .toBe("Orbis could not check the emergency stop. Message not sent.");
  });

  it("treats a lost reply as ambiguous without replaying the send or exposing raw errors", async () => {
    fetchMock.mockRejectedValueOnce(new Error("private"));
    await expect(send()).rejects.toMatchObject({ code: "delivery_unknown", deliveryUnknown: true });
    expect(fetchMock).toHaveBeenCalledTimes(1);
    tauri.isTauri.mockReturnValue(true);
    tauri.invoke.mockRejectedValueOnce("private");
    await expect(send()).rejects.toEqual(new SteerError("delivery_unknown"));
    expect(tauri.invoke).toHaveBeenCalledTimes(1);
  });

  it("rejects unbound, invalid and next-turn receipts on either transport", async () => {
    for (const patch of [
      { ok: false }, { schema_version: 2 }, { delivery: "next_turn" }, { target_active: false },
      { queued_count: 0 }, { delivered_mode: "started" }, { delivered_mode: 1 }, { queued_count: 1.5 }, { queued_count: 17 }, { steer: null },
      ...[{ target_id: "other" }, { requestId: "other" }, { requestId: undefined },
        { id: "other" }, { id: "steer_" }, { status: "injected" }].map(fields => ({ steer: { ...steer, ...fields } })),
    ]) {
      const bad = { ...reply, ...patch };
      tauri.isTauri.mockReturnValue(false);
      fetchMock.mockResolvedValueOnce(Response.json(bad));
      await expect(send()).rejects.toMatchObject({ code: "malformed", deliveryUnknown: true });
      tauri.isTauri.mockReturnValue(true);
      tauri.invoke.mockResolvedValueOnce(bad);
      await expect(send()).rejects.toMatchObject({ code: "malformed", deliveryUnknown: true });
    }
  });

  it("rejects invalid IDs, blank text, NUL and byte or serialized size overflow before dispatch", async () => {
    for (const parent of ["", "a:b", "x".repeat(129)]) {
      await expect(steerThread(threadId, message, requestId, parent)).rejects.toMatchObject({ code: "invalid_input" });
    }
    for (const [thread, text, key] of [
      ["..", "hi", "r"], ["t/x", "hi", "r"], ["t", "hi", ""], ["t", "hi", "a:b"],
      ["t", " ", "r"], ["t", "a\0b", "r"], ["t", "é".repeat(2049), "r"], ["t", '"'.repeat(4096), "r"],
    ]) {
      await expect(steerThread(thread, text, key)).rejects.toMatchObject({ code: "invalid_input" });
    }
    expect(fetchMock).not.toHaveBeenCalled();
    expect(tauri.invoke).not.toHaveBeenCalled();
  });
});
