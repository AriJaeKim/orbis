// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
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
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Show details" })); });
  expect(screen.getByText("application/pdf · 2 KiB · 3 pages")).toBeTruthy();
  expect(screen.getByRole("button", { name: "Download a.pdf" })).toBeTruthy();
  expect(container.querySelector("iframe, object, embed")).toBeNull();
});
