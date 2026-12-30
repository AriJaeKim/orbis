// @vitest-environment jsdom
import { StrictMode } from "react";
import { act, cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { readDaemonImage } from "../daemonThreads";
import { threadMessagesToStreamEntries } from "../prompterStream";
import { MANAGED_UPLOAD_PREFIX } from "../daemonMedia";
import { V1_ROUTES } from "../generated/v1-client";
import { imageSources } from "../transcriptImagePaths";
import { ChatMessageContent } from "./ChatMessageContent";
import { clearTranscriptImageCache, TranscriptImages } from "./TranscriptImages";
import { indexedImages } from "../threadTranscript";

vi.mock("../daemonThreads", () => ({ readDaemonImage: vi.fn() }));
const read = vi.mocked(readDaemonImage);
const png = "data:image/png;base64,iVBORw0KGgo=";
const disclosure = { disclosureKey: "one", streaming: false, hidden: false, toggle: vi.fn() };

afterEach(() => {
  cleanup();
  clearTranscriptImageCache();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  read.mockReset();
});

it("resolves generated output paths once, keeping unsafe paths and fenced examples inert", () => {
  const text = [
    "**Output directory:**", "`C:\\work\\set%20(2)\\`", "1. [front](<angles/front view.png>)",
    "Attached file: sub/actual.jpg", "See `sub\\side.gif` and \"right.webp\".",
    "file:///C:/work/set%20(2)/sub/side.gif", V1_ROUTES.getMediaLocal + "?path=output%2Fportrait.png",
    "workspace://demo/portrait.png", "%USERPROFILE%/views/avatar.jpg",
    "![bad](file://host/path.png)", "[bad](%2F%2Fexample.org/path.png)", "[bad](sub/%2e%2e/bad.png)",
    "![bad](" + V1_ROUTES.getProviders + "/private.png)", "![bad](uploads/not-an-id.png)", "![bad](image.svg)", "`x%2520y.png`",
    "~~~", "output/code.png", "~~~", "ignored.png",
  ].join("\n");
  expect(imageSources(text).map(([, source]) => source.value)).toEqual([
    "C:/work/set (2)/angles/front view.png", "C:/work/set (2)/sub/actual.jpg",
    "C:/work/set (2)/sub/side.gif", "C:/work/set (2)/right.webp", "output/portrait.png",
    "workspace://demo/portrait.png", "%USERPROFILE%/views/avatar.jpg",
  ]);
});

it("renders extensionless T3 Markdown alone and deduplicates it against indexed images", async () => {
  const route = (id: string) => V1_ROUTES.getIntegrationsT3AttachmentsId.replace("{id}", id);
  const text = "![view](" + route("pic_1") + ")";
  const source = { kind: "t3", value: "pic_1" } as const;
  read.mockResolvedValue(png);
  const view = render(<ChatMessageContent kind="orchestrator" disclosure={disclosure} text={text} />);
  expect((await view.findByRole("img")).getAttribute("src")).toBe(png);
  const invalid = ["", "_id", "x.png", "x/y", "%61", "id?x", "id#x", "a".repeat(257)]
    .map(id => "![bad](" + route(id) + ")");
  const more = [text, ...invalid, "![remote](https://example.org" + route("other") + ")",
    "~~~", "![ignored](" + route("ignored") + ")", "~~~"].join("\n");
  view.rerender(<ChatMessageContent kind="orchestrator" disclosure={disclosure} text={more} images={[source]} />);
  await act(async () => {});
  expect(read.mock.calls).toEqual([[source]]);
  expect(view.getAllByRole("img")).toHaveLength(1);
});

function trackVisibility() {
  const observed = new Map<Element, (visible: boolean) => void>();
  vi.stubGlobal("IntersectionObserver", class {
    target!: Element;
    readonly intersect: (visible: boolean) => void;
    constructor(callback: (entries: { isIntersecting: boolean }[]) => void) {
      this.intersect = visible => callback([{ isIntersecting: visible }]);
    }
    observe(target: Element) {
      this.target = target;
      observed.set(target, this.intersect);
    }
    disconnect() { observed.delete(this.target); }
  });
  return observed;
}

it("loads only near the viewport and retains cached previews across scroll exit and re-entry", async () => {
  const observed = trackVisibility();
  read.mockResolvedValue(png);
  const view = render(<TranscriptImages text="output/viewport.png" />);
  const intersect = observed.get(view.getByRole("group").children[0])!;
  await act(async () => {});
  expect(read).not.toHaveBeenCalled();
  await act(async () => intersect(true));
  expect(view.getByRole("img").getAttribute("src")).toBe(png);
  await act(async () => intersect(false));
  expect(view.getByRole("img").getAttribute("src")).toBe(png);
  await act(async () => intersect(true));
  expect(read).toHaveBeenCalledTimes(1);
  view.unmount();
  expect(observed.size).toBe(0);
});

it("deduplicates indexed images and legacy upload aliases across fresh snapshots", async () => {
  read.mockResolvedValue(png);
  const legacy = MANAGED_UPLOAD_PREFIX.replace("/v1", "/api");
  const content = "Source\n![attached](" + legacy + "att-one.png)\nAttached file: uploads/att-one.png";
  const row = () => {
    const message = {
      id: "m", created_at: "", content, role: "user" as const,
      metadata: { upload_ids: ["att-one.png", "att-two.jpg", "../att-x.png", "att-text.txt"] },
      attachments: [
        { type: "image", id: "t3_01", url: "https://example.org/private.png" },
        { type: "image", id: "t3_01" }, { type: "file", id: "x" }, { type: "image", id: "../x" },
      ],
    };
    const [entry] = threadMessagesToStreamEntries({
      id: "t3:thread", provider: "t3", title: "", model: "", created_at: "", updated_at: "", messages: [message],
    });
    expect(entry.text).toBe(content);
    return <StrictMode><ChatMessageContent {...entry} disclosure={disclosure} /></StrictMode>;
  };
  const view = render(row());
  await waitFor(() => expect(view.getAllByRole("img")).toHaveLength(3));
  const first = view.getAllByRole("img")[0];
  view.rerender(row());
  await act(async () => {});
  expect(view.getAllByRole("img")[0]).toBe(first);
  expect(read.mock.calls).toEqual([
    [{ kind: "local", value: MANAGED_UPLOAD_PREFIX + "att-one.png" }],
    [{ kind: "local", value: MANAGED_UPLOAD_PREFIX + "att-two.jpg" }],
    [{ kind: "t3", value: "t3_01" }],
  ]);
  expect(view.container.innerHTML).not.toContain("example.org");
  expect(view.container.textContent).toContain(content);
});

it("keeps generated images within disclosure, preserves copy and leaves remote image syntax inert", async () => {
  read.mockResolvedValue(png);
  const writeText = vi.fn().mockResolvedValue(undefined);
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  const text = [
    "Output directory: `C:/work/views/`", "- `front.png`", "![side](side%20view.webp)",
    "[duplicate](C:/work/views/front.png)", "![bad](https://example.org/bad.png)",
    "![bad](//example.org/bad.png)", "![bad](../bad.png)", "![bad](data:image/png;base64,abc)",
    "```", "output/ignored.jpg", "```",
  ].join("\n");
  const row = (hidden: boolean) => <ChatMessageContent kind="orchestrator" text={text}
    disclosure={{ ...disclosure, hidden }} />;
  const view = render(row(true));
  await act(async () => {});
  expect(read).not.toHaveBeenCalled();
  view.rerender(row(false));
  await waitFor(() => expect(view.getAllByRole("img")).toHaveLength(2));
  expect(read.mock.calls).toEqual([
    [{ kind: "local", value: "C:/work/views/front.png" }],
    [{ kind: "local", value: "C:/work/views/side view.webp" }],
  ]);
  expect(view.queryByRole("link")).toBeNull();
  fireEvent.click(view.container.querySelector(".orch-copy-btn")!);
  expect(writeText).toHaveBeenCalledWith(text);
  view.rerender(row(true));
  expect(view.container.querySelector("img")).toBeNull();
});

it("reveals successive batches on scroll and reads only intersecting frames", async () => {
  const observed = trackVisibility();
  read.mockResolvedValue(png);
  const text = Array.from({ length: 17 }, (_, i) => "output/" + i + ".png").join("\n");
  const view = render(<TranscriptImages text={text} />);
  const group = view.getByRole("group");
  const reveal = async () => {
    const button = view.getByRole("button", { name: "Show more images" });
    await act(async () => observed.get(button)!(true));
  };
  expect(group.children).toHaveLength(9);
  await reveal();
  expect(group.children).toHaveLength(17);
  expect(read).not.toHaveBeenCalled();
  await act(async () => observed.get(group.children[8])!(true));
  await reveal();
  expect(view.queryByRole("button", { name: "Show more images" })).toBeNull();
  await act(async () => observed.get(group.children[16])!(true));
  expect(read.mock.calls).toEqual([
    [{ kind: "local", value: "output/8.png" }], [{ kind: "local", value: "output/16.png" }],
  ]);
  view.unmount();
  expect(observed.size).toBe(0);
});

it("limits concurrent reads, cancels queued work and rejects late results after a switch", async () => {
  const complete: Array<(value: string) => void> = [];
  read.mockImplementation(() => new Promise(resolve => complete.push(resolve)));
  const text = Array.from({ length: 10 }, (_, i) => "output/" + i + ".png").join("\n");
  const view = render(<TranscriptImages text={text} />);
  await waitFor(() => expect(complete).toHaveLength(3));
  fireEvent.click(view.getByText("Show more images"));
  expect(view.queryByText("Show more images")).toBeNull();
  expect(complete).toHaveLength(3);
  view.rerender(<TranscriptImages text="output/new.png" />);
  await act(async () => { complete.slice().forEach(resolve => resolve(png)); });
  expect(view.queryByRole("img")).toBeNull();
  expect(read).toHaveBeenCalledTimes(4);
  expect(read).toHaveBeenLastCalledWith({ kind: "local", value: "output/new.png" });
  await act(async () => complete[3](png));
  expect(view.getByRole("img").getAttribute("src")).toBe(png);
});

it("does not restart a failed read on refresh and requires explicit retry after transport or decode failure", async () => {
  read.mockRejectedValueOnce(new Error("offline")).mockResolvedValueOnce("https://example.org/bad.png")
    .mockResolvedValue(png);
  const row = (text: string) => <TranscriptImages text={text + "\noutput/sample.png"} />;
  const view = render(row("first"));
  const retry = () => view.findByRole("button", { name: "Retry image sample.png" });
  await retry();
  view.rerender(row("updated"));
  expect(read).toHaveBeenCalledTimes(1);
  fireEvent.click(await retry());
  await retry();
  expect(view.queryByRole("img")).toBeNull();
  fireEvent.click(await retry());
  fireEvent.error(await view.findByRole("img"));
  fireEvent.click(await retry());
  expect((await view.findByRole("img")).getAttribute("src")).toBe(png);
  expect(read).toHaveBeenCalledTimes(4);
});

it("parses validated image_refs in indexedImages and deduplicates against attachments and uploads", () => {
  const t3Prefix = V1_ROUTES.getIntegrationsT3AttachmentsId.replace("{id}", "");
  const mediaPrefix = V1_ROUTES.getMediaLocal + "?path=";
  const legacyUploadPrefix = MANAGED_UPLOAD_PREFIX.replace("/v1", "/api");
  const result = indexedImages({
    metadata: { upload_ids: ["att-one.png"] },
    attachments: [{ type: "image", id: "t3_dup" }],
    image_refs: [
      t3Prefix + "t3_dup",
      t3Prefix + "t3_new",
      mediaPrefix + encodeURIComponent("media/report.png"),
      mediaPrefix + encodeURIComponent(MANAGED_UPLOAD_PREFIX + "att-one.png"),
      mediaPrefix + encodeURIComponent(legacyUploadPrefix + "att-two.webp"),
      mediaPrefix + encodeURIComponent("C:/private/secret.png"),
      mediaPrefix + encodeURIComponent("media/../escape.png"),
      mediaPrefix + "media%2Fbad.png&extra=1",
      "https://example.org/remote.png",
      t3Prefix + "bad?id",
    ],
  });
  expect(result).toEqual([
    { kind: "local", value: MANAGED_UPLOAD_PREFIX + "att-one.png" },
    { kind: "t3", value: "t3_dup" },
    { kind: "t3", value: "t3_new" },
    { kind: "local", value: "media/report.png" },
    { kind: "local", value: MANAGED_UPLOAD_PREFIX + "att-two.webp" },
  ]);
});

it("deduplicates in-flight reads by (kind, value) and reuses the bounded LRU cache across remounts", async () => {
  let resolveRead!: (value: string) => void;
  read.mockImplementationOnce(() => new Promise(resolve => { resolveRead = resolve; }));
  const first = render(<TranscriptImages text="output/shared.png" />);
  const second = render(<TranscriptImages text="output/shared.png" />);
  await waitFor(() => expect(read).toHaveBeenCalledTimes(1));
  await act(async () => resolveRead(png));
  expect(first.container.querySelector("img")?.getAttribute("src")).toBe(png);
  expect(second.container.querySelector("img")?.getAttribute("src")).toBe(png);
  first.unmount();
  second.unmount();
  const third = render(<TranscriptImages text="output/shared.png" />);
  expect(third.container.querySelector("img")?.getAttribute("src")).toBe(png);
  expect(read).toHaveBeenCalledTimes(1);
});

it("retries transient daemon image errors with bounded exponential backoff", async () => {
  vi.useFakeTimers();
  read
    .mockRejectedValueOnce(new Error("offline 1"))
    .mockRejectedValueOnce(new Error("offline 2"))
    .mockResolvedValueOnce(png);
  const view = render(<TranscriptImages text="output/retry-exp.png" />);
  await act(async () => { await Promise.resolve(); await Promise.resolve(); });
  expect(read).toHaveBeenCalledTimes(1);
  expect(view.getByRole("button", { name: "Retry image retry-exp.png" })).toBeTruthy();
  await act(async () => { await vi.advanceTimersByTimeAsync(500); });
  expect(read).toHaveBeenCalledTimes(2);
  await act(async () => { await vi.advanceTimersByTimeAsync(1500); });
  expect(read).toHaveBeenCalledTimes(3);
  expect(view.getByRole("img").getAttribute("src")).toBe(png);
});

it("shows a gallery image that failed to load, retries it and still steps", async () => {
  read.mockImplementation(async source => {
    if (source.value.endsWith("b.png")) throw Object.assign(new Error("gone"), { http_status: 404 });
    return png;
  });
  const { getByRole, findByRole, queryByRole } = render(
    <TranscriptImages text={"![a](output/a.png)\n![b](output/b.png)\n![c](output/c.png)"} />);
  fireEvent.click(await findByRole("button", { name: "Enlarge a.png" }));
  fireEvent.click(getByRole("button", { name: "Next image" }));
  expect((await findByRole("alert")).textContent).toContain("unavailable");
  fireEvent.click(getByRole("button", { name: "Next image" }));
  expect(getByRole("dialog", { name: "c.png" }).querySelector("img")).toBeTruthy();
  expect(queryByRole("alert")).toBeNull();
  fireEvent.click(getByRole("button", { name: "Previous image" }));
  await findByRole("alert");
  read.mockResolvedValue(png);
  fireEvent.click(getByRole("button", { name: "Retry" }));
  await waitFor(() => expect(getByRole("dialog", { name: "b.png" }).querySelector("img")).toBeTruthy());
  expect(queryByRole("alert")).toBeNull();
});
