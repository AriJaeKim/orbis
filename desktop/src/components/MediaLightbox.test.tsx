// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { saveTextFile } from "../daemonMedia";
import { MediaLightbox, MediaModal } from "./MediaLightbox";
import { MAX_PROBES, MediaPlayers } from "./MediaPlayers";

const ipc = vi.hoisted(() => ({ isTauri: vi.fn(() => true), invoke: vi.fn(async () => "clip.mp4") }));
vi.mock("@tauri-apps/api/core", () => ipc);

afterEach(cleanup);

it("opens as a modal dialog, toggles size, closes on Escape and restores focus", async () => {
  const opener = document.body.appendChild(document.createElement("button"));
  opener.focus();
  const onClose = vi.fn();
  const view = render(<MediaLightbox src="data:image/png;base64,AA==" alt="chart.png" onClose={onClose}
    onDownload={() => "Saved"} />);
  expect(screen.getByRole("dialog", { name: "chart.png" })).toBeTruthy();
  expect(document.activeElement).toBe(screen.getByRole("button", { name: "Close" }));
  fireEvent.click(screen.getByRole("button", { name: "Actual size" }));
  expect(screen.getByRole("img").className).toBe("fw-lightbox-actual");
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Download" })); });
  expect(screen.getByRole("status").textContent).toBe("Saved");
  fireEvent.keyDown(document, { key: "Escape" });
  expect(onClose).toHaveBeenCalledTimes(1);
  view.unmount();
  expect(document.activeElement).toBe(opener);
  opener.remove();
});

it("zooms within bounds, shows dimensions and steps a gallery", () => {
  const onStep = vi.fn();
  render(<MediaLightbox src="data:image/svg+xml,%3Csvg/%3E" alt="a.svg" onClose={() => {}}
    gallery={{ index: 0, count: 3, onStep }} />);
  const image = screen.getByRole("img") as HTMLImageElement;
  Object.defineProperties(image, { naturalWidth: { value: 200 }, naturalHeight: { value: 100 } });
  fireEvent.load(image);
  expect(screen.getByText("200 × 100")).toBeTruthy();
  fireEvent.doubleClick(image);
  expect(image.style.width).toBe("200px");
  for (let i = 0; i < 20; i++) fireEvent.wheel(image, { deltaY: -1 });
  expect(image.style.width).toBe("800px");
  for (let i = 0; i < 20; i++) fireEvent.keyDown(document, { key: "-" });
  expect(image.style.width).toBe("100px");
  fireEvent.click(screen.getByRole("button", { name: "Fit" }));
  expect(image.className).toBe("fw-lightbox-fit");
  fireEvent.keyDown(document, { key: "ArrowRight" });
  fireEvent.click(screen.getByRole("button", { name: "Previous image" }));
  expect(onStep.mock.calls).toEqual([[1], [-1]]);
  expect(screen.getByRole("button", { name: "Copy image" })).toBeTruthy();
  expect(screen.getByRole("button", { name: "Copy SVG" })).toBeTruthy();
});

it("starts several videos closed and labels duration and size", async () => {
  ipc.invoke.mockImplementation(async () => ({
    ok: true, kind: "video", mime: "video/mp4", bytes: 3 * 1024 * 1024, filename: "a.mp4", duration_ms: 65_000,
  }) as never);
  const { container } = await act(async () => render(<MediaPlayers items={[
    { kind: "video", path: "media/a.mp4" }, { kind: "video", path: "media/b.mp4" },
  ]} />));
  expect(container.querySelector("video")).toBeNull();
  expect(screen.getAllByText("1:05")).toHaveLength(2);
  expect(screen.getAllByText("3.0 MiB")).toHaveLength(2);
  fireEvent.click(screen.getByRole("button", { name: "Expand a.mp4" }));
  expect(container.querySelector("video")?.getAttribute("crossorigin")).toBe("anonymous");
});

it("plays media over orbis-media and keeps SVG inside an img element", async () => {
  const { container } = render(<MediaPlayers items={[
    { kind: "video", path: "media/clip.mp4" }, { kind: "audio", path: "media/a.mp3" },
    { kind: "svg", path: "media/logo.svg" },
  ]} />);
  const video = container.querySelector("video")!;
  expect(video.getAttribute("src")).toMatch(/orbis-media.*\/local\?path=media%2Fclip\.mp4$/);
  expect(video.hasAttribute("referrerpolicy")).toBe(false);
  expect(container.querySelector("audio")).toBeTruthy();
  expect(container.querySelector("img")?.getAttribute("src")).toContain("logo.svg");
  expect(container.querySelector("svg, object, embed, iframe")).toBeNull();
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Download clip.mp4" })); });
  expect(ipc.invoke).toHaveBeenCalledWith("daemon_download_media", { kind: "local", value: "media/clip.mp4" });
  fireEvent.error(video);
  expect(screen.getByRole("button", { name: "Retry clip.mp4" })).toBeTruthy();
});

it("keeps a saved text URL alive long enough for the download to start", () => {
  vi.useFakeTimers();
  const revoke = vi.fn();
  vi.stubGlobal("URL", Object.assign(URL, { createObjectURL: () => "blob:x", revokeObjectURL: revoke }));
  const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});
  saveTextFile("a.txt", "a", "text/plain");
  vi.advanceTimersByTime(999);
  expect(revoke).not.toHaveBeenCalled();
  vi.advanceTimersByTime(1);
  expect(revoke).toHaveBeenCalledWith("blob:x");
  click.mockRestore();
  vi.useRealTimers();
});

const pixel = "data:image/png;base64,AA==";

/** jsdom has no PointerEvent, so give fireEvent a mouse event that carries coordinates. */
function pointer(type: string, target: Element, clientX = 0, clientY = 0) {
  fireEvent(target, new MouseEvent(type, { bubbles: true, cancelable: true, button: 0, clientX, clientY }));
}

function openLightbox() {
  const onClose = vi.fn();
  render(<MediaLightbox src={pixel} alt="a.png" onClose={onClose} />);
  const image = screen.getByRole("img");
  const pane = image.parentElement!;
  const capture = vi.fn();
  pane.setPointerCapture = capture;
  return { onClose, image, pane, capture };
}

it("pans a zoomed image without closing when the release click lands on the pane", () => {
  const { onClose, image, pane, capture } = openLightbox();
  fireEvent.click(screen.getByRole("button", { name: "Actual size" }));
  pointer("pointerdown", image, 100, 100);
  pointer("pointermove", image, 60, 90);
  expect(capture).toHaveBeenCalledTimes(1);
  expect([pane.scrollLeft, pane.scrollTop]).toEqual([40, 10]);
  pointer("pointerup", pane, 60, 90);
  fireEvent.click(pane);
  expect(onClose).not.toHaveBeenCalled();
  // A pan that starts on the backdrop does not close either.
  pointer("pointerdown", pane, 0, 0);
  pointer("pointermove", pane, 30, 0);
  pointer("pointerup", pane, 30, 0);
  fireEvent.click(pane);
  expect(onClose).not.toHaveBeenCalled();
  // A plain press on it does.
  pointer("pointerdown", pane, 0, 0);
  pointer("pointerup", pane, 2, 0);
  fireEvent.click(pane);
  expect(onClose).toHaveBeenCalledTimes(1);
});

it("keeps a zoomed click open and lets a double-click return to fit", () => {
  const { onClose, image, capture } = openLightbox();
  fireEvent.doubleClick(image);
  expect(image.className).toBe("fw-lightbox-actual");
  for (let i = 0; i < 2; i++) {
    pointer("pointerdown", image, 10, 10);
    pointer("pointermove", image, 13, 10);
    pointer("pointerup", image, 13, 10);
    fireEvent.click(image);
  }
  fireEvent.doubleClick(image);
  expect(capture).not.toHaveBeenCalled();
  expect(onClose).not.toHaveBeenCalled();
  expect(image.className).toBe("fw-lightbox-fit");
});

it("does not close when a press on the image ends on the backdrop", () => {
  const { onClose, image, pane } = openLightbox();
  pointer("pointerdown", image);
  pointer("pointerup", pane);
  fireEvent.click(pane);
  fireEvent.click(pane.parentElement!);
  expect(onClose).toHaveBeenCalledTimes(1);
});

it("keeps Tab inside the dialog and the app behind it inert", () => {
  const root = document.body.appendChild(document.createElement("div"));
  root.id = "root";
  const behind = root.appendChild(document.createElement("button"));
  const outer = vi.fn();
  const view = render(
    <MediaModal label="outer" onClose={outer}><iframe title="page" /></MediaModal>);
  expect(root.inert).toBe(true);
  const close = screen.getByRole("button", { name: "Close" });
  const frame = screen.getByTitle("page");
  behind.focus();
  fireEvent.keyDown(document, { key: "Tab" });
  expect(document.activeElement).toBe(close);
  (document.activeElement as HTMLElement).blur();
  fireEvent.keyDown(document, { key: "Tab", shiftKey: true });
  expect(document.activeElement).toBe(frame);
  // Tabbing out of the frame sends no key here. Focus lands on the sentinel and goes round.
  act(() => document.querySelector<HTMLElement>("[data-focus-end]")!.focus());
  expect(document.activeElement).toBe(close);

  const inner = vi.fn();
  const nested = render(<MediaModal label="inner" onClose={inner}>x</MediaModal>);
  fireEvent.keyDown(document, { key: "Escape" });
  expect([inner.mock.calls.length, outer.mock.calls.length]).toEqual([1, 0]);
  nested.unmount();
  expect(root.inert).toBe(true);
  view.unmount();
  expect(root.inert).toBeFalsy();
  root.remove();
});

it("reports an image that cannot be decoded and retries it", () => {
  const { image } = openLightbox();
  fireEvent.error(image);
  expect(screen.getByRole("alert").textContent).toContain("unavailable");
  fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(screen.queryByRole("alert")).toBeNull();
  expect(screen.getByRole("img")).not.toBe(image);
});

it("copies and downloads an SVG file, and refuses to copy a partial one", async () => {
  const writeText = vi.fn(async () => {});
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  let truncated = false;
  ipc.invoke.mockImplementation((async (command: string) => command === "daemon_read_workspace_file"
    ? { ok: true, content: "<svg/>", binary: false, truncated } : "logo.svg") as never);
  render(<MediaPlayers items={[{ kind: "svg", path: "media/logo.svg" }]} />);
  fireEvent.click(screen.getByRole("button", { name: "Enlarge logo.svg" }));
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Copy SVG" })); });
  expect(writeText).toHaveBeenCalledWith("<svg/>");
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Download" })); });
  expect(ipc.invoke).toHaveBeenCalledWith("daemon_download_media", { kind: "local", value: "media/logo.svg" });
  truncated = true;
  await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Copy SVG" })); });
  expect(writeText).toHaveBeenCalledTimes(1);
  expect(screen.getByText("Copy failed")).toBeTruthy();
  Reflect.deleteProperty(navigator, "clipboard");
});

it("counts fields and players as Tab stops in the dialog", () => {
  render(<MediaModal label="d" onClose={() => {}}>
    <input aria-label="q" /><select aria-label="s" /><textarea aria-label="t" />
    <audio controls tabIndex={0} aria-label="a" /><video controls tabIndex={0} aria-label="v" />
    <input type="hidden" /><input disabled />
  </MediaModal>);
  const tab = (shiftKey = false) => fireEvent.keyDown(document, { key: "Tab", shiftKey });
  for (const name of ["q", "s", "t", "a"]) {
    const field = screen.getByLabelText(name);
    field.focus();
    // The browser moves on by itself: focus is inside and not at the edge.
    expect(tab()).toBe(true);
    expect(document.activeElement).toBe(field);
  }
  screen.getByLabelText("v").focus();
  expect(tab()).toBe(false);
  expect(document.activeElement).toBe(screen.getByRole("button", { name: "Close" }));
  expect(tab(true)).toBe(false);
  expect(document.activeElement).toBe(screen.getByLabelText("v"));
});

it("probes media only near the viewport, " + MAX_PROBES + " at a time, and skips a player that left", async () => {
  const shows: Array<(entries: Array<{ isIntersecting: boolean }>) => void> = [];
  vi.stubGlobal("IntersectionObserver", class {
    constructor(callback: (typeof shows)[number]) { shows.push(callback); }
    observe() {}
    disconnect() {}
  });
  const waiting: Array<() => void> = [];
  ipc.invoke.mockReset();
  ipc.invoke.mockImplementation((() => new Promise(resolve => {
    waiting.push(() => resolve({ ok: true, kind: "audio", mime: "audio/mpeg", bytes: 2048, filename: "a", duration_ms: 1000 }));
  })) as never);
  const item = (n: number) => ({ kind: "audio" as const, path: "media/" + n + ".mp3" });
  const view = await act(async () => render(<MediaPlayers items={[1, 2, 3, 4, 5].map(item)} />));
  expect(ipc.invoke).not.toHaveBeenCalled();
  await act(async () => shows.slice(0, 4).forEach(show => show([{ isIntersecting: true }])));
  expect(ipc.invoke).toHaveBeenCalledTimes(MAX_PROBES);
  view.rerender(<MediaPlayers items={[1, 2, 4, 5].map(item)} />);
  await act(async () => waiting[0]());
  await act(async () => waiting.slice(1).forEach(done => done()));
  expect((ipc.invoke.mock.calls as unknown[][]).map(([, args]) => (args as { value: string }).value))
    .toEqual(["media/1.mp3", "media/2.mp3", "media/4.mp3"]);
  await act(async () => waiting.forEach(done => done()));
  expect(screen.getAllByText("0:01")).toHaveLength(3);
  vi.unstubAllGlobals();
});

it("numbers the gallery by the image it shows when the list shrinks", () => {
  const svg = (name: string) => ({ kind: "svg" as const, path: "media/" + name });
  const view = render(<MediaPlayers items={[svg("a.svg"), svg("b.svg"), svg("c.svg")]} />);
  fireEvent.click(screen.getByRole("button", { name: "Enlarge c.svg" }));
  expect(screen.getByText("3 / 3")).toBeTruthy();
  view.rerender(<MediaPlayers items={[svg("a.svg"), svg("b.svg")]} />);
  expect(screen.getByRole("dialog", { name: "a.svg" })).toBeTruthy();
  expect(screen.getByText("1 / 2")).toBeTruthy();
});
