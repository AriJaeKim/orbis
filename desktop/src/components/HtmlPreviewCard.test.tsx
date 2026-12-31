// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { HtmlPreviewCard, MAX_PREPARES } from "./HtmlPreviewCard";

const ipc = vi.hoisted(() => ({ isTauri: vi.fn(() => true), invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ipc);

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
});

const html = "<h1>hi</h1><script>parent.postMessage(1,'*')</script>";

/** The daemon accepts the document and returns it as `source`. */
const accept = async (_command: string, args: { html?: string }) =>
  ({ ok: true, sandbox: "allow-scripts", source: args.html });

it("sandboxes the frame without same-origin and switches views and widths", async () => {
  ipc.invoke.mockImplementation(accept);
  const { container } = await act(async () => render(<HtmlPreviewCard html={html} />));
  expect(ipc.invoke).toHaveBeenCalledWith("daemon_prepare_html_preview", {
    html: expect.stringMatching(/^<!doctype html>.*<body><h1>hi<\/h1>/), title: "HTML preview",
  });
  const frame = container.querySelector("iframe")!;
  expect(frame.getAttribute("sandbox")).toBe("allow-scripts");
  expect(frame.getAttribute("referrerpolicy")).toBe("no-referrer");
  expect(frame.getAttribute("loading")).toBe("lazy");
  expect(frame.getAttribute("srcdoc")).toContain("connect-src 'none'");
  expect(screen.getByText(/Scripts do not run/)).toBeTruthy();
  fireEvent.click(screen.getByRole("button", { name: "390px" }));
  expect(container.querySelector("iframe")!.style.width).toBe("390px");
  fireEvent.click(screen.getByRole("button", { name: "Source" }));
  expect(container.querySelector("iframe")).toBeNull();
  expect(container.querySelector("pre")!.textContent).toBe(html);
  fireEvent.click(screen.getByRole("button", { name: "Preview" }));
  fireEvent.click(screen.getByRole("button", { name: "Fullscreen" }));
  expect(screen.getByRole("dialog")).toBeTruthy();
  expect(document.querySelectorAll("iframe")).toHaveLength(1);
  fireEvent.keyDown(document, { key: "Escape" });
  fireEvent.click(screen.getByRole("button", { name: "Collapse" }));
  expect(document.querySelector("iframe")).toBeNull();
});

it("shows nothing for inline HTML the daemon refuses, and says why", async () => {
  for (const [error, message] of [
    [{ daemon_code: "viewport_height_not_allowed", http_status: 400 }, "vh units"],
    [{ http_status: 400 }, "daemon refused"],
    [{ http_status: 413 }, "too large"],
    [{ http_status: 403 }, "file policy"],
    [{ code: "unreachable" }, "unavailable"],
  ] as const) {
    ipc.invoke.mockRejectedValue(error);
    const { container } = await act(async () => render(<HtmlPreviewCard html="<p>x</p>" />));
    expect(container.querySelector("iframe")).toBeNull();
    expect(screen.getByRole("status").textContent).toContain(message);
    cleanup();
  }
});

it("renders a file the daemon read that is larger than the inline cap", async () => {
  const source = "<!doctype html><html><body>" + "a".repeat(2 * 1024 * 1024) + "</body></html>";
  ipc.invoke.mockResolvedValue({ ok: true, sandbox: "allow-scripts", source });
  const { container } = await act(async () => render(<HtmlPreviewCard path="output/big.html" />));
  expect(container.querySelector("iframe")!.getAttribute("srcdoc")!.length).toBeGreaterThan(2 * 1024 * 1024);
});

it("reads a file preview through the daemon, rewraps it, and reloads", async () => {
  ipc.invoke.mockResolvedValue({ ok: true, sandbox: "allow-scripts", source: "<p>file</p>", srcdoc: "<p>ignored</p>" });
  const { container } = await act(async () => render(<HtmlPreviewCard title="page.html" path="output/page.html" />));
  expect(ipc.invoke).toHaveBeenCalledWith("daemon_prepare_html_preview", { path: "output/page.html", title: "page.html" });
  expect(container.querySelector("iframe")!.getAttribute("srcdoc")).toContain("Content-Security-Policy");
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Reload" })); });
  expect(ipc.invoke).toHaveBeenCalledTimes(2);
});

it("shows nothing executable when the daemon refuses or weakens the sandbox", async () => {
  ipc.invoke.mockResolvedValue({ ok: true, sandbox: "allow-scripts allow-same-origin", source: "<p>x</p>" });
  const { container } = await act(async () => render(<HtmlPreviewCard path="output/page.html" />));
  expect(container.querySelector("iframe")).toBeNull();
  expect(screen.getByRole("status").textContent).toContain("unavailable");
});

it("opens only web links reported by its own frame", async () => {
  ipc.invoke.mockImplementation(accept);
  const { container } = await act(async () => render(<HtmlPreviewCard html="<p>x</p>" />));
  const own = container.querySelector("iframe")!.contentWindow;
  const send = (source: MessageEventSource | null, data: unknown) =>
    window.dispatchEvent(new MessageEvent("message", { source, data }));
  const link = (href: unknown) => ({ type: "orbis-preview-link", href });
  const opened = () => ipc.invoke.mock.calls.filter(([command]) => command === "open_external_url");
  for (const href of ["javascript:alert(1)", "data:text/html,x", "vbscript:x", "file:///C:/a.txt", "blob:x", "/a", 7]) {
    send(own, link(href));
  }
  send(own, { type: "other", href: "https://example.com/" });
  send(own, null);
  send(window, link("https://example.com/"));
  send(null, link("https://example.com/"));
  expect(opened()).toEqual([]);
  send(own, link("https://example.com/a"));
  expect(opened()).toEqual([["open_external_url", { url: "https://example.com/a" }]]);
});

it("prepares at most " + MAX_PREPARES + " previews at a time and skips one that left", async () => {
  const waiting: Array<() => void> = [];
  ipc.invoke.mockImplementation((_command: string, args: { html: string }) => new Promise(resolve => {
    waiting.push(() => resolve({ ok: true, sandbox: "allow-scripts", source: args.html }));
  }));
  const card = (n: number) => <HtmlPreviewCard key={n} html={"<p>" + n + "</p>"} title={"p" + n} />;
  const view = await act(async () => render(<>{[1, 2, 3, 4].map(card)}</>));
  expect(ipc.invoke).toHaveBeenCalledTimes(MAX_PREPARES);
  view.rerender(<>{[1, 2, 4].map(card)}</>);
  await act(async () => { waiting[0](); });
  expect(ipc.invoke.mock.calls.map(([, args]) => args.title)).toEqual(["p1", "p2", "p4"]);
  await act(async () => { waiting.slice(1).forEach(done => done()); });
  expect(view.container.querySelectorAll("iframe")).toHaveLength(3);
});

it("prepares nothing until the card is near the viewport", async () => {
  let show = (_entries: Array<{ isIntersecting: boolean }>) => {};
  vi.stubGlobal("IntersectionObserver", class {
    constructor(callback: typeof show) { show = callback; }
    observe() {}
    disconnect() {}
  });
  ipc.invoke.mockImplementation(accept);
  const { container } = await act(async () => render(<HtmlPreviewCard html="<p>x</p>" />));
  await act(async () => show([{ isIntersecting: false }]));
  expect(ipc.invoke).not.toHaveBeenCalled();
  await act(async () => show([{ isIntersecting: true }]));
  expect(ipc.invoke).toHaveBeenCalledTimes(1);
  expect(container.querySelector("iframe")).toBeTruthy();
  vi.unstubAllGlobals();
});
