import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { readDaemonImage, sendDaemonWebPrompt, uploadDaemonAttachment } from "./daemonThreads";
import { MAX_IMAGE_BYTES, readRasterResponse, type DaemonImageSource } from "./daemonMedia";
import { V1_ROUTES } from "./generated/v1-client";
import { imageSources } from "./transcriptImagePaths";

const ipc = vi.hoisted(() => ({ isTauri: vi.fn(), invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ipc);

const png = Uint8Array.of(137, 80, 78, 71, 13, 10, 26, 10);
const dataUrl = "data:image/png;base64,iVBORw0KGgo=";
const receipt = { upload_id: "att-abc.png", bytes: png.length, name: "", mime: "image/png" };
const local = { kind: "local", value: "workspace://demo/output/雪 & sun.png" } as const;
const t3 = { kind: "t3", value: "img-abc_12" } as const;
const image = () => new Response(png, { headers: { "Content-Type": "image/png" } });

describe("daemon media", () => {
  const fetchMock = vi.fn<typeof fetch>();

  beforeEach(() => {
    ipc.isTauri.mockReturnValue(false);
    vi.stubGlobal("window", { location: { protocol: "https:" } });
    vi.stubGlobal("fetch", fetchMock);
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
    vi.resetAllMocks();
  });

  it("keeps the upload receipt and sends only its ID in a browser prompt", async () => {
    fetchMock.mockResolvedValueOnce(Response.json({ ...receipt, ok: true, schema_version: 1 }))
      .mockResolvedValueOnce(Response.json({ ok: true }));
    const upload = await uploadDaemonAttachment(dataUrl);
    expect(upload).toEqual(receipt);
    expect(JSON.parse(String(fetchMock.mock.calls[0][1]?.body))).toEqual({ data_url: dataUrl });
    await sendDaemonWebPrompt({ prompt: "read", attachments: [{ upload_id: upload.upload_id }] });
    expect(JSON.parse(String(fetchMock.mock.calls[1][1]?.body))).toEqual({
      provider: "auto", prompt: "read", attachments: [{ upload_id: receipt.upload_id }],
    });
    expect(ipc.invoke).not.toHaveBeenCalled();
  });

  it("encodes the local path once and refreshes a denied session once", async () => {
    fetchMock.mockResolvedValueOnce(new Response(null, { status: 401 }))
      .mockResolvedValueOnce(new Response()).mockResolvedValueOnce(image());
    expect(await readDaemonImage(local)).toBe(dataUrl);
    const path = V1_ROUTES.getMediaLocal + "?path=" + encodeURIComponent(local.value);
    expect(fetchMock.mock.calls.map(([url]) => url)).toEqual([path, "/", path]);
    for (const [, init] of fetchMock.mock.calls) {
      expect(init).toMatchObject({
        method: "GET", credentials: "same-origin", mode: "same-origin", redirect: "error", cache: "no-store",
      });
    }
  });

  it("preserves a literal percent in a Windows filename through browser and IPC reads", async () => {
    const text = [
      "See `C:\\work\\100% done.png`",
      "`C:\\work\\100% done%2F..%2Fbad.png`", "`C:\\work\\100% done%2520bad.png`",
    ].join("\n");
    const sources = imageSources(text).map(([, source]) => source);
    expect(sources).toEqual([{ kind: "local", value: "C:/work/100% done.png" }]);
    fetchMock.mockResolvedValueOnce(image());
    expect(await readDaemonImage(sources[0])).toBe(dataUrl);
    expect(fetchMock.mock.calls[0][0]).toBe(V1_ROUTES.getMediaLocal + "?path=C%3A%2Fwork%2F100%25%20done.png");
    ipc.isTauri.mockReturnValue(true);
    ipc.invoke.mockResolvedValueOnce(dataUrl);
    expect(await readDaemonImage(sources[0])).toBe(dataUrl);
    expect(ipc.invoke).toHaveBeenCalledWith("daemon_read_image", sources[0]);
  });

  it("binds T3 IDs and managed uploads only to their daemon routes", async () => {
    fetchMock.mockResolvedValueOnce(image()).mockResolvedValueOnce(image());
    const route = V1_ROUTES.getIntegrationsT3AttachmentsId.replace("{id}", t3.value);
    const [[, source]] = imageSources("![view](" + route + ")");
    expect(await readDaemonImage(source)).toBe(dataUrl);
    const value = ["", "v1", "uploads", receipt.upload_id].join("/");
    expect(await readDaemonImage({ kind: "local", value })).toBe(dataUrl);
    expect(fetchMock.mock.calls.map(([url]) => url)).toEqual([
      route,
      V1_ROUTES.getMediaLocal + "?path=%2Fv1%2Fuploads%2Fatt-abc.png",
    ]);
  });

  it("uses only IPC in Tauri even with an HTTPS origin", async () => {
    ipc.isTauri.mockReturnValue(true);
    ipc.invoke.mockResolvedValueOnce(receipt).mockResolvedValueOnce({ ...receipt, name: "a.png" })
      .mockResolvedValueOnce(dataUrl).mockResolvedValueOnce(dataUrl);
    expect(await uploadDaemonAttachment(dataUrl)).toEqual(receipt);
    expect((await uploadDaemonAttachment(dataUrl, "a.png")).name).toBe("a.png");
    expect(await readDaemonImage(local)).toBe(dataUrl);
    expect(await readDaemonImage(t3)).toBe(dataUrl);
    expect(ipc.invoke.mock.calls).toEqual([
      ["daemon_upload_attachment", { dataUrl, name: null }],
      ["daemon_upload_attachment", { dataUrl, name: "a.png" }],
      ["daemon_read_image", local], ["daemon_read_image", t3],
    ]);
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it.each([false, true])("rejects invalid references before dispatch (Tauri %s)", async tauri => {
    ipc.isTauri.mockReturnValue(tauri);
    const bad: DaemonImageSource[] = [
      ...["https://example.invalid/a.png", "//server/a.png", "file:///a.png", "../a.png",
        "a\\..\\b.png", "output/a.svg", V1_ROUTES.getMediaLocal + "/a.png", "%2e%2e/a.png", "a.png?x=b.png",
      ].map(value => ({ kind: "local" as const, value })),
      ...["", "a".repeat(257), "/id", "a.png", "x?y", "_id"].map(value => ({ kind: "t3" as const, value })),
      { kind: "url", value: "a.png" } as unknown as DaemonImageSource,
    ];
    for (const source of bad) await expect(readDaemonImage(source)).rejects.toMatchObject({ code: "invalid_input" });
    expect(ipc.invoke).not.toHaveBeenCalled();
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it.each([false, true])("rejects malformed receipts (Tauri %s)", async tauri => {
    ipc.isTauri.mockReturnValue(tauri);
    for (const raw of [{ upload_id: receipt.upload_id }, { ...receipt, bytes: -1 }, { ...receipt, upload_id: "att-../b" },
      { ...receipt, mime: "image/tiff" }, { ...receipt, name: "private/file.png" }]) {
      if (tauri) ipc.invoke.mockResolvedValueOnce(raw);
      else fetchMock.mockResolvedValueOnce(Response.json(raw));
      await expect(uploadDaemonAttachment(dataUrl)).rejects.toMatchObject({ code: "malformed_response" });
    }
  });

  it.each([
    ["image/jpeg", "\xff\xd8\xff"], ["image/gif", "GIF89a"], ["image/webp", "RIFF....WEBP"],
  ])("returns matching %s data URLs for browser and IPC", async (mime, header) => {
    const url = "data:" + mime + ";base64," + btoa(header);
    const bytes = Uint8Array.from(header, c => c.charCodeAt(0));
    fetchMock.mockResolvedValueOnce(new Response(bytes, { headers: { "Content-Type": mime } }));
    expect(await readDaemonImage(t3)).toBe(url);
    ipc.isTauri.mockReturnValue(true);
    ipc.invoke.mockResolvedValueOnce(url);
    expect(await readDaemonImage(t3)).toBe(url);
  });

  it("rejects non-raster, malformed and oversized IPC results", async () => {
    ipc.isTauri.mockReturnValue(true);
    for (const raw of ["https://example.invalid/a.png", "data:image/svg+xml;base64,PHN2Zz4=",
      dataUrl.replace("png", "gif"), dataUrl + "!!!!", "data:image/png;base64," + "A".repeat(MAX_IMAGE_BYTES * 4 / 3 + 4)]) {
      ipc.invoke.mockResolvedValueOnce(raw);
      await expect(readDaemonImage(t3)).rejects.toMatchObject({ code: "malformed_response" });
    }
  });

  it("checks status, MIME, image signature and declared length before returning data", async () => {
    fetchMock.mockResolvedValueOnce(new Response(null, { status: 403 }));
    await expect(readDaemonImage(t3)).rejects.toMatchObject({ code: "http_error" });
    for (const response of [
      new Response("<svg/>", { headers: { "Content-Type": "image/svg+xml" } }),
      new Response("<svg/>", { headers: { "Content-Type": "image/png" } }),
      new Response(png, { headers: { "Content-Type": "image/gif" } }),
      new Response(png, { status: 206, headers: { "Content-Type": "image/png" } }),
      new Response(png, { headers: { "Content-Type": "image/png", "Content-Length": "42" } }),
      new Response(png, { headers: { "Content-Type": "image/png", "Content-Length": String(MAX_IMAGE_BYTES + 1) } }),
    ]) {
      fetchMock.mockResolvedValueOnce(response);
      await expect(readDaemonImage(t3)).rejects.toMatchObject({ code: "malformed_response" });
    }
  });

  it("bounds chunked responses even if Content-Length is missing", async () => {
    const cancel = vi.fn();
    const stream = new ReadableStream({
      start(controller) { controller.enqueue(png); controller.enqueue(new Uint8Array(MAX_IMAGE_BYTES)); },
      cancel,
    });
    fetchMock.mockResolvedValueOnce(new Response(stream, { headers: { "Content-Type": "image/png" } }));
    await expect(readDaemonImage(t3)).rejects.toMatchObject({ code: "malformed_response" });
    expect(cancel).toHaveBeenCalledOnce();
  });

  it("cancels a stalled body without returning a partial image", async () => {
    vi.useFakeTimers();
    const stream = new ReadableStream({ start(controller) { controller.enqueue(png); } });
    const response = new Response(stream, { headers: { "Content-Type": "image/png" } });
    const result = expect(readRasterResponse(response, 100)).rejects.toMatchObject({ code: "unreachable" });
    await vi.advanceTimersByTimeAsync(100);
    await result;
  });
});

it("detects SVG markup behind comments without backtracking blowup", async () => {
  const { isSvgMarkup } = await import("./daemonMedia");
  expect(isSvgMarkup('<?xml version="1.0"?><!-- a - b --><!---->\n<!DOCTYPE svg><svg>')).toBe(true);
  expect(isSvgMarkup("<!-- <svg> --><p>")).toBe(false);
  expect(isSvgMarkup("<!--" + "--><!--".repeat(5000))).toBe(false);
});
