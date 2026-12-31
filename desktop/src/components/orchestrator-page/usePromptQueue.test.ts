// @vitest-environment jsdom
import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import * as midTurn from "../../midTurn";
import type { SendPromptHandler } from "./orchestratorPageModel";
import { usePromptQueue } from "./usePromptQueue";

const controls = { clarify: false, delegate: { mode: "smart", streams: "auto" } } as const;
const receipt = { status: "queued", threadId: "a", requestId: "r", steerId: "s", queuedCount: 1 } as const;
function deferred<T>() {
  let resolve!: (result: T) => void;
  const promise = new Promise<T>(finish => { resolve = finish; });
  return { promise, resolve };
}
function setup() {
  const parent = deferred<Awaited<ReturnType<SendPromptHandler>>>();
  const handler = vi.fn<SendPromptHandler>().mockReturnValueOnce(parent.promise).mockResolvedValue({ accepted: true });
  const view = renderHook((connected: boolean) => usePromptQueue("a", connected ? handler : undefined, true),
    { initialProps: true });
  const submit = (text: string, files: File[] = []) => act(() => {
    view.result.current.onDraftChange(text);
    view.result.current.onFilesChange(files);
    view.result.current.submit(controls);
  });
  submit("parent");
  const identify = () => handler.mock.calls[0][0].onRequestId!("local-id");
  const sent = () => handler.mock.calls.map(([r]) => r.text);
  return { ...view, handler, parent, submit, identify, sent };
}

beforeEach(() => {
  sessionStorage.clear();
  vi.spyOn(midTurn, "steerThread").mockRejectedValue(new Error("Unexpected steer"));
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it("waits for the local ID while another turn is busy, then holds dependents on parent failure", async () => {
  const { submit, identify, parent, result, sent } = setup();
  vi.mocked(midTurn.steerThread).mockRejectedValueOnce(new midTurn.SteerError("mismatch"));
  submit("correction");
  submit("last");
  expect(midTurn.steerThread).not.toHaveBeenCalled();
  await act(async () => identify());
  expect(midTurn.steerThread).toHaveBeenCalledExactlyOnceWith("a", "correction", expect.any(String), "local-id");
  expect(sent()).toEqual(["parent"]);
  await act(async () => parent.resolve({ accepted: false, error: "External turn busy" }));
  expect(result.current.failure?.reason).toBe("External turn busy");
  expect(sent()).toEqual(["parent"]);
  expect(midTurn.steerThread).toHaveBeenCalledOnce();
  await act(async () => result.current.failure!.dismiss());
  expect(sent()).toEqual(["parent", "correction", "last"]);
});

it("does not steer or restore a confirmed turn while history is still loading", async () => {
  const { submit, parent, handler, identify, sent, result } = setup();
  act(() => {
    identify();
    handler.mock.calls[0][0].onRecorded!();
  });
  submit("Next");
  act(() => result.current.onDraftChange("Keep typing"));
  expect(midTurn.steerThread).not.toHaveBeenCalled();
  await act(async () => parent.resolve({ accepted: false, error: "History unavailable" }));
  expect(sent()).toEqual(["parent", "Next"]);
  expect(result.current.draft).toBe("Keep typing");
  expect(result.current.failure).toBeUndefined();
  expect(result.current.error).toBeUndefined();
});

it("does not steer without a recorded ID, even on a busy thread", async () => {
  const { submit, parent, sent } = setup();
  submit("short");
  await act(async () => parent.resolve({ accepted: true }));
  expect(sent()).toEqual(["parent", "short"]);
  expect(midTurn.steerThread).not.toHaveBeenCalled();
});

it.each(["idle", "mismatch"] as const)("waits for a late %s before starting subsequent turns in order", async code => {
  const { submit, parent, identify, sent } = setup();
  const response = deferred<void>();
  vi.mocked(midTurn.steerThread).mockImplementationOnce(async () => {
    await response.promise;
    throw new midTurn.SteerError(code);
  });
  identify();
  submit("short");
  submit("next");
  await act(async () => parent.resolve({ accepted: true }));
  expect(sent()).toEqual(["parent"]);
  expect(midTurn.steerThread).toHaveBeenCalledOnce();
  await act(async () => response.resolve());
  expect(sent()).toEqual(["parent", "short", "next"]);
});

it("serializes steers and stops at a file even with a known parent ID", async () => {
  const { submit, parent, identify, sent } = setup();
  const response = deferred<midTurn.SteerReceipt>();
  vi.mocked(midTurn.steerThread).mockReturnValueOnce(response.promise).mockResolvedValueOnce(receipt);
  identify();
  submit("first");
  submit("second");
  submit("image", [new File(["x"], "x.png", { type: "image/png" })]);
  submit("last");
  expect(midTurn.steerThread).toHaveBeenCalledOnce();
  await act(async () => response.resolve(receipt));
  const calls = vi.mocked(midTurn.steerThread).mock.calls;
  expect(calls.map(([, text, , id]) => [text, id])).toEqual([["first", "local-id"], ["second", "local-id"]]);
  expect(calls[0][2]).not.toBe(calls[1][2]);
  await act(async () => parent.resolve({ accepted: true }));
  expect(sent()).toEqual(["parent", "image", "last"]);
});

it.each(["busy", "delivery_unknown"] as const)("holds %s through parent completion without replay", async code => {
  const { submit, parent, identify, result, sent } = setup();
  const error = new midTurn.SteerError(code);
  vi.mocked(midTurn.steerThread).mockRejectedValueOnce(error);
  identify();
  submit("correction");
  submit("last");
  await act(async () => parent.resolve({ accepted: true }));
  expect(result.current.failure?.reason).toBe(error.message);
  expect(result.current.failure?.retry).toBeUndefined();
  expect(midTurn.steerThread).toHaveBeenCalledOnce();
  expect(sent()).toEqual(["parent"]);
});

it("keeps the failed parent at the head when a steer receipt arrives after failure", async () => {
  const { submit, parent, identify, result, sent } = setup();
  const response = deferred<midTurn.SteerReceipt>();
  vi.mocked(midTurn.steerThread).mockReturnValueOnce(response.promise);
  identify();
  submit("in flight");
  submit("later");
  await act(async () => parent.resolve({ accepted: false }));
  await act(async () => response.resolve(receipt));
  expect(result.current.failure?.text).toBe("parent");
  expect(sent()).toEqual(["parent"]);
  expect(midTurn.steerThread).toHaveBeenCalledOnce();
  await act(async () => result.current.failure!.dismiss());
  expect(sent()).toEqual(["parent", "later"]);
});

it("stops a held prompt at the POST boundary even after reconnect", async () => {
  const { submit, parent, identify, rerender, result, sent } = setup();
  submit("correction");
  rerender(false);
  rerender(true);
  expect(identify).toThrow(/Disconnected/);
  await act(async () => parent.resolve({ accepted: false }));
  expect(result.current.failure?.text).toBe("parent");
  expect(sent()).toEqual(["parent"]);
  expect(midTurn.steerThread).not.toHaveBeenCalled();
});
