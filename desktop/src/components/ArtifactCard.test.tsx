// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import * as media from "../daemonMedia";
import { mediaRefs, transcriptSegments } from "../transcriptMediaPaths";
import { ArtifactCard, CSV_MAX_COLUMNS, CSV_MAX_ROWS, MessageFiles, parseCsv, RichContent } from "./ArtifactCard";

const ipc = vi.hoisted(() => ({ isTauri: vi.fn(() => true), invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ipc);

afterEach(cleanup);

it("bounds CSV tables and reads quoted cells", () => {
  expect(parseCsv('a,"b,""c"""\n1,2\n').rows).toEqual([["a", 'b,"c"'], ["1", "2"]]);
  const big = Array.from({ length: CSV_MAX_ROWS + 5 }, () => "x,".repeat(CSV_MAX_COLUMNS + 3)).join("\n");
  const { rows, clipped } = parseCsv(big);
  expect([rows.length, rows[0].length, clipped]).toEqual([200, 24, true]);
});

it("marks diff lines, formats JSON and collapses", () => {
  const { container } = render(<ArtifactCard kind="diff" content={"@@ -1 +1 @@\n-old\n+new"} />);
  expect(container.querySelector(".fw-diff-add")?.textContent).toBe("+new\n");
  expect(container.querySelector(".fw-diff-del")?.textContent).toBe("-old\n");
  expect(container.querySelector(".fw-diff-hunk")).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "Diff" }));
  expect(container.querySelector("pre")).toBeNull();
  cleanup();
  const json = render(<ArtifactCard kind="json" content='{"a":1}' />);
  expect(json.container.querySelector("pre")?.textContent).toBe('{\n  "a": 1\n}');
});

it("lifts only closed renderable fences and keeps SVG markup out of the page", () => {
  expect(transcriptSegments("```ts\n```html\n```")).toEqual([{ type: "text", text: "```ts\n```html\n```" }]);
  expect(transcriptSegments("```html\n<p>")).toEqual([{ type: "text", text: "```html\n<p>" }]);
  const { container } = render(<RichContent text={'```svg\n<svg onload="x()"></svg>\n```'} />);
  expect(container.querySelector("svg")).toBeNull();
  expect(container.querySelector("img")?.getAttribute("src")).toMatch(/^data:image\/svg\+xml/);
});

it("finds file references but not web links, fenced paths or bare words", () => {
  const text = "`src/app.ts:12` [doc](reports/a.pdf) https://x.test/a.mp4 clip.mp4\n```\nmedia/no.mp4\n```";
  expect(mediaRefs(text)).toEqual([
    { kind: "code", path: "src/app.ts", line: 12 }, { kind: "pdf", path: "reports/a.pdf" },
  ]);
});

it("shows PDF metadata and download, and never frames the PDF", async () => {
  ipc.invoke.mockResolvedValue({ ok: true, kind: "pdf", mime: "application/pdf", bytes: 2048, filename: "a.pdf", previewable: true, page_count: 3 });
  const { container } = render(<MessageFiles text="[report](reports/a.pdf)" />);
  expect(screen.queryByRole("button", { name: "Show details" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "a.pdf" }));
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Open a.pdf" })); });
  expect(ipc.invoke).toHaveBeenCalledWith("daemon_download_media", { kind: "local", value: "reports/a.pdf", open: true });
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Show details" })); });
  expect(screen.getByText("application/pdf · 2 KiB · 3 pages")).toBeTruthy();
  expect(screen.getByRole("button", { name: "Download a.pdf" })).toBeTruthy();
  expect(container.querySelector("iframe, object, embed")).toBeNull();
});

it("recognizes every canonical preview form and leaves plain html fences as code", () => {
  const blocks = (text: string) => transcriptSegments(text).flatMap(s => (s.type === "block" ? [s] : []));
  for (const lang of ["html-preview", "html-render", "orbis-visual", "orbis_html_preview", "orbis_html_render"]) {
    expect(blocks("```" + lang + "\n<p>x</p>\n```")[0]).toMatchObject({ block: "html", code: "<p>x</p>" });
  }
  expect(blocks("```orbis-visual\n<p>x</p>\n```")[0].title).toBe("Orbis Visual");
  expect(blocks("```html\n<p>x</p>\n```")).toEqual([]);
  expect(blocks("```html\n<!-- orbis_html_preview --><p>x</p>\n```")[0].block).toBe("html");
  expect(blocks("<!-- orbis_html_render -->\n<p>x</p>")[0].block).toBe("html");
  const json = JSON.stringify({ orbis_html_preview: true, html: "<p>x</p>", title: " Chart ", height: 9000 });
  for (const text of [json, "```json\n" + json + "\n```", "```\n" + json + "\n```"]) {
    expect(blocks(text)).toEqual([{ type: "block", block: "html", code: "<p>x</p>", title: "Chart", height: 720 }]);
  }
  expect(mediaRefs(json)).toEqual([]);
  expect(blocks('```json\n{"html":"<p>x</p>"}\n```')[0].block).toBe("json");
});

it("starts long blocks closed and switches a table to raw text", () => {
  render(<ArtifactCard kind="csv" content={"a\n".repeat(31)} />);
  expect(screen.queryByRole("table")).toBeNull();
  cleanup();
  const { container } = render(<ArtifactCard kind="tsv" content={"a\tb,c\n1\t2"} />);
  expect(screen.getAllByRole("columnheader").map(cell => cell.textContent)).toEqual(["a", "b,c"]);
  fireEvent.click(screen.getByRole("button", { name: "Raw" }));
  expect(container.querySelector("pre")?.textContent).toBe("a\tb,c\n1\t2");
});

it("reads a workspace text file through the daemon only when asked", async () => {
  ipc.invoke.mockReset();
  ipc.invoke.mockResolvedValue({ ok: true, content: "a,b\n1,2", binary: false, truncated: true });
  render(<MessageFiles text="[data](workspace://demo/out/data.csv)" />);
  fireEvent.click(screen.getByRole("button", { name: "data.csv" }));
  expect(ipc.invoke).not.toHaveBeenCalled();
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Show contents" })); });
  expect(ipc.invoke).toHaveBeenCalledWith("daemon_read_workspace_file", { value: "workspace://demo/out/data.csv" });
  expect(screen.getByRole("table")).toBeTruthy();
  expect(screen.getByRole("note").textContent).toContain("only the start");
});

describe("path:line contents", () => {
  const scroll = vi.fn();
  async function show(text: string, file: { content: string; truncated?: boolean }) {
    HTMLElement.prototype.scrollIntoView = scroll.mockReset();
    ipc.invoke.mockReset();
    ipc.invoke.mockResolvedValue({ ok: true, binary: false, truncated: false, ...file });
    const view = render(<MessageFiles text={text} />);
    fireEvent.click(screen.getByRole("button", { name: /^app\.ts:/ }));
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Show contents" })); });
    return [...view.container.querySelectorAll(".fw-source-hit")].map(node => node.textContent);
  }
  const lines = (count: number) => Array.from({ length: count }, (_, i) => "line " + (i + 1)).join("\n");

  it("highlights the line, scrolls to it and can show the whole file", async () => {
    expect(await show("`src/app.ts:12`", { content: lines(20) })).toEqual(["line 12\n"]);
    expect(scroll).toHaveBeenCalledTimes(1);
    expect((scroll.mock.contexts[0] as HTMLElement).dataset.line).toBe("12");
    fireEvent.click(screen.getByRole("button", { name: "Show whole file" }));
    expect(document.querySelector(".fw-source-hit")).toBeNull();
  });

  it("highlights a range and draws only the part of a large file around it", async () => {
    expect(await show("`src/app.ts#L3000-L3002`", { content: lines(6000) }))
      .toEqual(["line 3000\n", "line 3001\n", "line 3002\n"]);
    expect(document.querySelectorAll(".fw-source-line").length).toBeLessThan(1100);
    expect(screen.getByText(/Showing lines 2500 to 3500 of 6000/)).toBeTruthy();
  });

  it("says when the line is past the end or in the part the daemon left out", async () => {
    expect(await show("`src/app.ts:99`", { content: "a\nb\n" })).toEqual([]);
    expect(screen.getByText(/past the end of this file, which has 2 lines/)).toBeTruthy();
    expect(scroll).not.toHaveBeenCalled();
    cleanup();
    expect(await show("`src/app.ts:99`", { content: "a\nb\n", truncated: true })).toEqual([]);
    expect(screen.getByText(/past the part of this file that the daemon returned/)).toBeTruthy();
  });
});

it("offers Copy SVG and Download for an inline SVG", async () => {
  const writeText = vi.fn(async () => {});
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  const save = vi.spyOn(media, "saveTextFile").mockImplementation(() => {});
  render(<RichContent text={"```svg\n<svg/>\n```"} />);
  fireEvent.click(screen.getByRole("button", { name: "Enlarge SVG image" }));
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Copy SVG" })); });
  expect(writeText).toHaveBeenCalledWith("<svg/>");
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Download" })); });
  expect(save).toHaveBeenCalledWith("image.svg", "<svg/>", "image/svg+xml");
  save.mockRestore();
  Reflect.deleteProperty(navigator, "clipboard");
});
