// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { saveTextFile } from "../daemonMedia";
import { MediaLightbox } from "./MediaLightbox";
import { MediaPlayers } from "./MediaPlayers";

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
