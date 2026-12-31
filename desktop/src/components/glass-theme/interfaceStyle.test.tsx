// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { V1_ROUTES } from "../../generated/v1-client";

const fetchJson = vi.hoisted(() => vi.fn());
const tauri = vi.hoisted(() => ({ live: false }));
vi.mock("../../browserDaemonTransport", () => ({ browserDaemonFetchJson: fetchJson }));
vi.mock("../../api", () => ({ isLiveTauri: () => tauri.live }));

import { InterfaceStylePicker } from "./InterfaceStylePicker";
import {
  INTERFACE_STYLE_STORAGE_KEY,
  applyInterfaceStyle,
  currentInterfaceStyle,
  loadInterfaceStyle,
  saveInterfaceStyle,
  type StoredInterfaceStyle,
} from "./interfaceStyle";
import {
  BUILT_IN_THEMES,
  applyThemeVarsToElement,
  createDefaultThemeStudioState,
  reduceThemeStudioState,
} from "../theme-studio/themeStudioState";

const root = () => document.documentElement.getAttribute("data-interface-style");

describe("interface style picker", () => {
  beforeEach(() => {
    tauri.live = false;
    localStorage.clear();
    document.documentElement.removeAttribute("data-design-theme");
    document.documentElement.removeAttribute("data-interface-style");
    fetchJson.mockReset().mockImplementation(async ({ method, body }) => method === "GET"
      ? { revision: 0, interface_style: "glass" }
      : { revision: body.expected_revision + 1, interface_style: body.interface_style });
  });
  afterEach(cleanup);

  it("offers Glass, Instrument and Material 3, applies the pick and PATCHes the daemon", async () => {
    render(<InterfaceStylePicker />);
    expect(screen.getAllByRole("button").map((b) => b.textContent)).toEqual(["Glass", "Instrument", "Material 3"]);

    fireEvent.click(screen.getByRole("button", { name: "Material 3" }));
    expect(root()).toBe("material");
    expect(screen.getByRole("button", { name: "Material 3" }).getAttribute("aria-pressed")).toBe("true");
    await screen.findByText("Interface style saved.");
    expect(fetchJson).toHaveBeenCalledWith({
      method: "PATCH",
      path: V1_ROUTES.patchUiTheme,
      body: { interface_style: "material", expected_revision: 0 },
    });
  });

  it("keeps Gallery on Web and retains a separate desktop choice", async () => {
    localStorage.setItem(INTERFACE_STYLE_STORAGE_KEY, "instrument");
    fetchJson.mockResolvedValue({ revision: 9, interface_style: "gallery" });
    render(<InterfaceStylePicker />);
    await waitFor(() => expect(fetchJson).toHaveBeenCalledOnce());
    expect(screen.getByText(/Gallery is Web-only/)).toBeTruthy();
    expect(document.documentElement.dataset.designTheme).toBe("instrument");
    expect(root()).toBe("instrument");
    fireEvent.click(screen.getByRole("button", { name: "Material 3" }));
    await screen.findByText(/Saved on this device only/);
    expect(await loadInterfaceStyle()).toBe("material");
    expect(document.documentElement.dataset.designTheme).toBe(root());
    expect(fetchJson.mock.calls.every(([request]) => request.method === "GET")).toBe(true);
  });

  it("restores the daemon's saved style", async () => {
    fetchJson.mockResolvedValue({ revision: 3, interface_style: "material" });
    render(<InterfaceStylePicker />);
    await waitFor(() => expect(root()).toBe("material"));
    expect(screen.getByRole("button", { name: "Material 3" }).getAttribute("aria-pressed")).toBe("true");
  });

  it("keeps the cached style when the daemon was never written or is unreachable", async () => {
    localStorage.setItem(INTERFACE_STYLE_STORAGE_KEY, "material");
    await expect(loadInterfaceStyle()).resolves.toBe("material");
    fetchJson.mockRejectedValue(new Error("offline"));
    await expect(loadInterfaceStyle()).resolves.toBe("material");
  });

  it("does not let a slow daemon read undo a newer pick", async () => {
    let reply: (value: unknown) => void = () => {};
    fetchJson.mockReturnValueOnce(new Promise((resolve) => { reply = resolve; }));
    const loading = loadInterfaceStyle();
    const saving = saveInterfaceStyle("material");
    expect(root()).toBe("material");
    await waitFor(() => expect(fetchJson).toHaveBeenCalledOnce());
    reply({ revision: 2, interface_style: "instrument" });
    await expect(saving).resolves.toBe("daemon");
    await expect(loading).resolves.toBe("material");
  });

  it("does not overwrite Gallery when a desktop pick races the initial read", async () => {
    fetchJson.mockResolvedValue({ revision: 5, interface_style: "gallery" });
    const loading = loadInterfaceStyle();
    await expect(saveInterfaceStyle("instrument")).resolves.toBe("device");
    await expect(loading).resolves.toBe("instrument");
    expect(fetchJson).toHaveBeenCalledTimes(2);
  });

  it("says so when the daemon refuses the save", async () => {
    fetchJson.mockImplementation(async ({ method }) => {
      if (method === "PATCH") throw new Error("refused");
      return { revision: 0, interface_style: "glass" };
    });
    render(<InterfaceStylePicker />);
    fireEvent.click(screen.getByRole("button", { name: "Material 3" }));
    expect((await screen.findByRole("alert")).textContent).toBeTruthy();
    expect(root()).toBe("material");
  });

  it("sends rapid picks in click order and reports only the last result", async () => {
    const sent: string[] = [];
    const settle: Array<{ resolve: (value: unknown) => void; reject: (cause: Error) => void }> = [];
    fetchJson.mockImplementation(({ method, body }) => {
      if (method !== "PATCH") return Promise.resolve({ revision: 0, interface_style: "glass" });
      sent.push(body.interface_style);
      return new Promise((resolve, reject) => { settle.push({ resolve, reject }); });
    });
    render(<InterfaceStylePicker />);
    fireEvent.click(screen.getByRole("button", { name: "Material 3" }));
    fireEvent.click(screen.getByRole("button", { name: "Instrument" }));

    await waitFor(() => expect(sent).toEqual(["material"]));
    settle[0].reject(new Error("refused"));
    await waitFor(() => expect(sent).toEqual(["material", "instrument"]));
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.queryByRole("status")).toBeNull();

    settle[1].resolve({ revision: 1, interface_style: "instrument" });
    await screen.findByText("Interface style saved.");
    expect(screen.queryByRole("alert")).toBeNull();
    expect(root()).toBe("instrument");
  });

  it("rechecks Gallery on each pick and detects the shared scope again after reconnect", async () => {
    fetchJson.mockRejectedValueOnce(Error("offline"))
      .mockResolvedValueOnce({ revision: 4, interface_style: "gallery" })
      .mockResolvedValueOnce({ revision: 5, interface_style: "instrument" })
      .mockResolvedValueOnce({ revision: 6, interface_style: "instrument" });
    render(<InterfaceStylePicker />);
    fireEvent.click(screen.getByRole("button", { name: "Material 3" }));
    await screen.findByText("Saved on this device only.");
    expect(fetchJson.mock.calls.every(([r]) => r.method === "GET")).toBe(true);
    window.dispatchEvent(new Event("online"));
    await waitFor(() => expect(root()).toBe("instrument"));
    fireEvent.click(screen.getByRole("button", { name: "Glass" }));
    await screen.findByText("Interface style saved.");
    expect(fetchJson.mock.calls[fetchJson.mock.calls.length - 1]?.[0].body).toEqual({ interface_style: "glass", expected_revision: 6 });
  });

  it("stores on the device only in the native app", async () => {
    tauri.live = true;
    render(<InterfaceStylePicker />);
    fireEvent.click(screen.getByRole("button", { name: "Material 3" }));
    await screen.findByText(/Saved on this device only/);
    expect(fetchJson).not.toHaveBeenCalled();
    expect(localStorage.getItem(INTERFACE_STYLE_STORAGE_KEY)).toBe("material");
  });

  it("applies all 4 UI styles alongside every theme preset without clearing or overwriting palette vars", () => {
    const styles: readonly StoredInterfaceStyle[] = ["gallery", "instrument", "glass", "material"];
    const protectedPaletteKeys = [
      "--bg",
      "--bg-card",
      "--bg-raised",
      "--panel",
      "--panel-2",
      "--text",
      "--ink",
      "--accent",
      "--accent-ink",
      "--line",
      "--surface",
      "--glass-bg",
      "--fw-canvas",
      "--fw-surface-1",
      "--fw-surface-2",
      "--fw-accent",
      "--fw-text-primary",
      "--gem-bg",
      "--gem-surface",
      "--gem-accent",
      "--ts-bg-card",
      "--ts-ink",
    ] as const;

    const base = createDefaultThemeStudioState();
    const rootEl = document.documentElement;

    for (const preset of BUILT_IN_THEMES) {
      const themeState = reduceThemeStudioState(base, { type: "select_preset", presetId: preset.id });
      const vars = applyThemeVarsToElement(themeState, rootEl);
      const expectedMode = preset.id === "high-contrast" ? "high-contrast" : preset.polarity;

      for (const style of styles) {
        applyInterfaceStyle(style);
        expect(rootEl.getAttribute("data-design-theme")).toBe(style);
        expect(rootEl.getAttribute("data-interface-style")).toBe(style);
        expect(currentInterfaceStyle()).toBe(style);
        expect(rootEl.getAttribute("data-theme-mode")).toBe(expectedMode);

        for (const key of protectedPaletteKeys) {
          expect(rootEl.style.getPropertyValue(key), `${preset.id} + ${style}: ${key}`).toBe(vars[key]);
        }
      }
    }
  });
});
