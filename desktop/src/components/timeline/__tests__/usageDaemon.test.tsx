// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { KeepAlive } from "../../../KeepAlive";
import { invoke } from "@tauri-apps/api/core";
import { MaximizeUsageControl, createDefaultMaximizeUsageState } from "../MaximizeUsageControl";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(), isTauri: () => true }));
const ipc = vi.mocked(invoke);
afterEach(() => { cleanup(); ipc.mockReset(); });
const saved = { enabled: false, modules: createDefaultMaximizeUsageState().modules, cache_quote: { model: "tiny" } };
const reply = { toggles: { maximize_usage: saved } };
const master = () => screen.getByRole("switch", { name: /Toggle Maximize Usage/ }) as HTMLButtonElement;

it("hydrates from the daemon without writing the device preference or the daemon on first connect", async () => {
  const storage = { getItem: vi.fn(() => '{"enabled":true}'), setItem: vi.fn() };
  ipc.mockResolvedValueOnce(reply).mockResolvedValueOnce(reply)
    .mockResolvedValueOnce({ toggles: { maximize_usage: { ...saved, enabled: true } } });
  const view = render(<MaximizeUsageControl defaultOpen storage={storage} />);
  expect(master().disabled).toBe(true);
  expect(storage.getItem).not.toHaveBeenCalled();
  expect(master().getAttribute("aria-checked")).toBe("false");
  expect(view.container.querySelector(".ok, .is-on")).toBeNull();
  await waitFor(() => expect(master().disabled).toBe(false));
  expect(master().getAttribute("aria-checked")).toBe("false");
  expect(ipc.mock.calls).toEqual([["daemon_get_toggles"]]);
  expect(storage.setItem).not.toHaveBeenCalled();
  fireEvent.click(master());
  await waitFor(() => expect(master().getAttribute("aria-checked")).toBe("true"));
  expect(ipc).toHaveBeenLastCalledWith("daemon_patch_toggles",
    { payload: { maximize_usage: { ...saved, enabled: true }, expected_maximize_usage: saved } });
  expect(view.container.querySelector(".ok, .is-on, [data-maxu-telemetry-toggle]")).toBeNull();
  expect(view.container.textContent).not.toMatch(/\+\d+%|~\d+%/);
});

it("disables unconfirmed settings and retries with a read, never an automatic write", async () => {
  ipc.mockResolvedValueOnce({ toggles: { maximize_usage: { enabled: true } } })
    .mockResolvedValueOnce(reply).mockResolvedValueOnce(reply).mockResolvedValueOnce(reply);
  render(<MaximizeUsageControl defaultOpen />);
  fireEvent.click(await screen.findByText("Retry daemon"));
  await waitFor(() => expect(master().disabled).toBe(false));
  fireEvent.click(master());
  await screen.findByText("Retry daemon");
  expect(master().disabled).toBe(true);
  expect(ipc.mock.calls.filter(([name]) => name === "daemon_patch_toggles")).toHaveLength(1);
});

it("refuses to overwrite a newer Web edit", async () => {
  ipc.mockResolvedValueOnce(reply).mockResolvedValueOnce({
    toggles: { maximize_usage: { ...saved, modules: { ...saved.modules, kickoff: false } } },
  });
  render(<MaximizeUsageControl defaultOpen />);
  await waitFor(() => expect(master().disabled).toBe(false));
  fireEvent.click(master());
  await screen.findByText("Retry daemon");
  expect(ipc.mock.calls.map(([name]) => name)).toEqual(["daemon_get_toggles", "daemon_get_toggles"]);
});

it("revalidates without writing on reshow and reconnect", async () => {
  ipc.mockResolvedValueOnce(reply).mockResolvedValueOnce({ toggles: { maximize_usage: { ...saved, enabled: true } } })
    .mockResolvedValueOnce(reply);
  const panel = (active: boolean, connected = true) => <KeepAlive active={active}>
    <MaximizeUsageControl defaultOpen connected={connected} />
  </KeepAlive>;
  const view = render(panel(true));
  await waitFor(() => expect(master().disabled).toBe(false));
  view.rerender(panel(false));
  view.rerender(panel(true));
  await waitFor(() => expect(master().getAttribute("aria-checked")).toBe("true"));
  view.rerender(panel(true, false));
  expect(master().disabled).toBe(true);
  view.rerender(panel(true));
  await waitFor(() => expect(master().getAttribute("aria-checked")).toBe("false"));
  expect(ipc.mock.calls.map(([name]) => name)).toEqual(Array(3).fill("daemon_get_toggles"));
});
