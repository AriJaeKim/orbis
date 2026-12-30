// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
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
