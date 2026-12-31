import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  listDaemonThreadSummaries, type DaemonThreadSummary, type DaemonThreadSummaryPage,
} from "./daemonApi";
import { V1_ROUTES } from "./generated/v1-client";

const mocks = vi.hoisted(() => ({ invoke: vi.fn(), isTauri: vi.fn(() => false) }));
vi.mock("@tauri-apps/api/core", () => mocks);

const fetchMock = vi.fn<typeof fetch>();
const row = {
  id: "main-console", title: "夜", role: "main", provider: "codex", model: "test",
  created_at: "2026-12-01T00:00:00Z", updated_at: "2026-12-19T00:00:00Z", message_count: null,
};
const page = { schema_version: 1, threads: [row], next_cursor: null, has_more: false };
const expected: DaemonThreadSummary = { ...row, pinned: false, archived: false, starred: false };
const first = { ...page, next_cursor: "A_2-z", has_more: true };
const legacyPath = V1_ROUTES.getThreads + "?view=summary";
const path = legacyPath + "&include_children=1";
const unsupported = { schema_version: 1, error: { code: "unknown_query_parameter" } };

beforeEach(() => {
  vi.resetAllMocks();
  mocks.isTauri.mockReturnValue(false);
  vi.stubGlobal("window", { location: { protocol: "https:" } });
  vi.stubGlobal("fetch", fetchMock);
});
afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("metadata-only thread bootstrap", () => {
  it("requests exactly one browser page at a time, preserving unknown and zero counts", async () => {
    const last = { ...expected, id: "t2", project_id: "p", pinned: true, message_count: 0 };
    fetchMock.mockResolvedValueOnce(Response.json(first)).mockResolvedValueOnce(Response.json({ ...page, threads: [last] }));
    const result: DaemonThreadSummaryPage = await listDaemonThreadSummaries();
    expect(result).toEqual({ ...first, threads: [expected] });
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(fetchMock).toHaveBeenCalledWith(path, expect.objectContaining({ method: "GET", credentials: "same-origin" }));
    expect(await listDaemonThreadSummaries(result.next_cursor!)).toEqual({ ...page, threads: [last] });
    expect(fetchMock.mock.calls[1][0]).toBe(path + "&cursor=A_2-z");
    expect(mocks.invoke).not.toHaveBeenCalled();
  });

  it("accepts a child-only continuation from the same summary snapshot", async () => {
    const child = {
      id: "delegate:run1", source: "delegate", parent_thread_id: row.id, delegate_id: "run1",
      title: "Review", provider: null, model: null, updated_at: "now",
    };
    fetchMock.mockResolvedValueOnce(Response.json(first))
      .mockResolvedValueOnce(Response.json({ ...page, threads: [child] }));
    const result = await listDaemonThreadSummaries();
    expect((await listDaemonThreadSummaries(result.next_cursor!)).threads).toEqual([child]);
    expect(fetchMock.mock.calls.map(([url]) => url)).toEqual([path, path + "&cursor=A_2-z"]);
  });

  it("retries only the rejected option on older daemons, preserving each page cursor", async () => {
    fetchMock.mockResolvedValueOnce(Response.json(unsupported, { status: 400 }))
      .mockResolvedValueOnce(Response.json(first))
      .mockResolvedValueOnce(Response.json(unsupported, { status: 400 }))
      .mockResolvedValueOnce(Response.json({ ...page, threads: [] }));
    const result = await listDaemonThreadSummaries();
    expect(result.threads).toEqual([expected]);
    expect((await listDaemonThreadSummaries(result.next_cursor!)).has_more).toBe(false);
    expect(fetchMock.mock.calls.map(([url]) => url)).toEqual([
      path, legacyPath, path + "&cursor=A_2-z", legacyPath + "&cursor=A_2-z",
    ]);
  });

  it("stops after one retry even when the legacy summary request also fails", async () => {
    fetchMock.mockResolvedValueOnce(Response.json(unsupported, { status: 400 }))
      .mockResolvedValueOnce(Response.json(unsupported, { status: 400 }));
    await expect(listDaemonThreadSummaries()).rejects.toMatchObject({ code: "http_error", daemon_code: unsupported.error.code });
    expect(fetchMock.mock.calls.map(([url]) => url)).toEqual([path, legacyPath]);
  });

  it("does not downgrade on other errors, malformed rejections, or a successful error-shaped body", async () => {
    const failures = [
      Response.json({ error: { code: "invalid_thread_list_cursor" } }, { status: 400 }),
      Response.json({ code: unsupported.error.code }, { status: 400 }),
      new Response("unknown_query_parameter", { status: 400 }),
      Response.json(unsupported, { status: 503 }),
      Response.json(unsupported),
    ];
    for (const response of failures) {
      fetchMock.mockResolvedValueOnce(response);
      await expect(listDaemonThreadSummaries()).rejects.toMatchObject({ code: response.ok ? "malformed_response" : "http_error" });
    }
    expect(fetchMock.mock.calls.map(([url]) => url)).toEqual(failures.map(() => path));
  });

  it("uses only the summary IPC command and validates the returned metadata", async () => {
    mocks.isTauri.mockReturnValue(true);
    mocks.invoke.mockResolvedValueOnce(first).mockResolvedValueOnce(page).mockResolvedValueOnce({ ...page, threads: [{ ...row, messages: [] }] });
    expect(await listDaemonThreadSummaries()).toEqual({ ...first, threads: [expected] });
    expect(await listDaemonThreadSummaries("A_2-z")).toEqual({ ...page, threads: [expected] });
    expect(mocks.invoke.mock.calls).toEqual([
      ["daemon_list_thread_summaries", { cursor: null }], ["daemon_list_thread_summaries", { cursor: "A_2-z" }],
    ]);
    await expect(listDaemonThreadSummaries()).rejects.toMatchObject({ code: "malformed_response" });
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it("normalizes nullable daemon roles and returns only the declared summary fields", async () => {
    const { role: _role, ...metadata } = expected;
    const wire = { ...metadata, role: null, project_id: null, settled: false, message_count: 17 };
    fetchMock.mockResolvedValueOnce(Response.json({ ...page, threads: [wire] }));
    expect((await listDaemonThreadSummaries()).threads).toEqual([{ ...metadata, project_id: null, message_count: 17 }]);
  });

  it("rejects mismatched schemas, unreadable responses and oversized declared bodies", async () => {
    fetchMock.mockResolvedValueOnce(Response.json({ ...page, schema_version: 2 }))
      .mockResolvedValueOnce(new Response("{"))
      .mockResolvedValueOnce(new Response(JSON.stringify(page), { headers: { "Content-Length": "524289" } }));
    for (const code of ["schema_mismatch", "malformed_response", "response_too_large"]) {
      await expect(listDaemonThreadSummaries()).rejects.toMatchObject({ code });
    }
  });

  it("rejects invalid cursors locally on both paths", async () => {
    for (const native of [false, true]) {
      mocks.isTauri.mockReturnValue(native);
      for (const cursor of ["", "x&view=full", "x=", "x\n", "/", "夜", "x".repeat(4097)]) {
        await expect(listDaemonThreadSummaries(cursor)).rejects.toMatchObject({ code: "invalid_input" });
      }
    }
    expect(fetchMock).not.toHaveBeenCalled();
    expect(mocks.invoke).not.toHaveBeenCalled();
  });

  it("accepts 250 rows and a 4096 character cursor, rejects 251 rows", async () => {
    const threads = Array.from({ length: 250 }, (_, n) => ({ ...row, id: "t" + n }));
    const cursor = "_".repeat(4096);
    fetchMock.mockResolvedValueOnce(Response.json({ ...page, threads }))
      .mockResolvedValueOnce(Response.json({ ...page, threads: [...threads, row] }));
    expect((await listDaemonThreadSummaries(cursor)).threads).toHaveLength(250);
    expect(fetchMock.mock.calls[0][0]).toBe(path + "&cursor=" + cursor);
    await expect(listDaemonThreadSummaries()).rejects.toMatchObject({ code: "malformed_response" });
  });

  it("rejects malformed metadata, legacy records and inconsistent continuation without fallback", async () => {
    const badRows = [
      { archived: 1 }, { pinned: null }, { starred: "false" }, { id: "../x" }, { model: null },
      { messages: [] }, { clear_events: [] }, { message_count: undefined }, { message_count: -1 },
      { message_count: 1.5 }, { message_count: Number.MAX_SAFE_INTEGER + 1 },
    ];
    const badPages = [
      ...badRows.map(fields => ({ ...page, threads: [{ ...row, ...fields }] })),
      { ...page, threads: [row, row] }, { ...page, next_cursor: "x" }, { ...first, next_cursor: null },
      { ...first, next_cursor: "bad=" }, { ...first, threads: [] }, first, { schema_version: 1, threads: [row] },
    ];
    for (const bad of badPages) {
      fetchMock.mockResolvedValueOnce(Response.json(bad));
      await expect(listDaemonThreadSummaries(first.next_cursor)).rejects.toMatchObject({ code: "malformed_response" });
    }
    expect(fetchMock).toHaveBeenCalledTimes(badPages.length);
  });

  it("counts streamed UTF-8 bytes including whitespace and cancels an oversized open response", async () => {
    const json = JSON.stringify(page);
    const bytes = new TextEncoder().encode(json + " ".repeat(512 * 1024 - new TextEncoder().encode(json).length));
    const cancel = vi.fn();
    fetchMock.mockResolvedValueOnce(new Response(bytes)).mockResolvedValueOnce(new Response(new ReadableStream({
      start(controller) { controller.enqueue(bytes); controller.enqueue(new Uint8Array([32])); },
      cancel,
    })));
    expect((await listDaemonThreadSummaries()).threads).toEqual([expected]);
    await expect(listDaemonThreadSummaries()).rejects.toMatchObject({ code: "response_too_large" });
    expect(cancel).toHaveBeenCalledOnce();
  });

  it("times out stalled bodies even after receiving headers", async () => {
    vi.useFakeTimers();
    fetchMock.mockResolvedValueOnce(new Response(new ReadableStream()));
    const check = expect(listDaemonThreadSummaries()).rejects.toMatchObject({ code: "unreachable" });
    await vi.runAllTimersAsync();
    await check;
  });

  it("propagates daemon errors without retrying the unbounded list", async () => {
    fetchMock.mockResolvedValueOnce(Response.json({ error: { code: "cursor_expired" } }, { status: 409 }));
    await expect(listDaemonThreadSummaries("old")).rejects.toMatchObject({ code: "http_error", daemon_code: "cursor_expired" });
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });
});
