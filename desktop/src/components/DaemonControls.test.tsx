// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { DelegationPolicy, LocalDiagnostics } from "./DaemonControls";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => true, invoke }));

afterEach(() => {
  cleanup();
  invoke.mockReset();
});

it("checks the installed license and saves the native ZIP only on request", async () => {
  render(<LocalDiagnostics />);
  expect(invoke).not.toHaveBeenCalled();
  invoke.mockResolvedValueOnce({ enforced: true, mode: "licensed", reason: "license_valid" });
  fireEvent.click(screen.getByText("Check license"));
  await screen.findByText("Licensed · Enforced · License valid");
  expect(invoke).toHaveBeenCalledWith("get_license_status");
  invoke.mockResolvedValueOnce({ file_name: "report.zip", folder_label: "Downloads", included_count: 3,
    skipped_count: 1, missing_count: 2, zip_bytes: 512 });
  fireEvent.click(screen.getByText("Export diagnostics ZIP"));
  await screen.findByText("Downloads / report.zip · 512 B · 3 included · 1 skipped · 2 missing");
  expect(invoke).toHaveBeenCalledWith("export_diagnostics_bundle");
  invoke.mockRejectedValueOnce({ code: "io", message: "Cannot write archive" });
  fireEvent.click(screen.getByText("Export diagnostics ZIP"));
  await screen.findByText("Cannot write archive");
  expect(screen.queryByText(/report.zip/)).toBeNull();
});

const policy = { max_ram_pct: 85, max_cpu_pct: 80, max_heavy_jobs: 2, anti_pin_spread_penalty: 15,
  peers: { "server.ts.net": { port: 8000 } }, node_weights: { local: 1 }, local_capabilities: ["gpu"] };

async function load() {
  render(<DelegationPolicy />);
  invoke.mockResolvedValueOnce({ policy });
  fireEvent.click(screen.getByText("Load policy"));
  const ram = await screen.findByLabelText("RAM limit (%)");
  expect(invoke).toHaveBeenCalledWith("daemon_get_balance");
  fireEvent.change(ram, { target: { value: "79" } });
}

it("writes the complete policy, preserving configured peers and weights", async () => {
  await load();
  const payload = { ...policy, max_ram_pct: 79, local_capabilities: ["gpu", "build"] };
  fireEvent.change(screen.getByLabelText("Local capabilities"), { target: { value: '["gpu","build"]' } });
  invoke.mockResolvedValueOnce({ policy }).mockResolvedValueOnce({ policy: payload });
  fireEvent.click(screen.getByText("Save delegation policy"));
  await screen.findByText("Saved delegation policy");
  expect(invoke).toHaveBeenLastCalledWith("daemon_put_balance_policy", { payload });
});

it("refuses stale policy updates and reloads the current values", async () => {
  await load();
  invoke.mockResolvedValue({ policy: { ...policy, max_ram_pct: 88 } });
  fireEvent.click(screen.getByText("Save delegation policy"));
  await screen.findByText(/changed elsewhere/);
  expect(invoke).not.toHaveBeenCalledWith("daemon_put_balance_policy", expect.anything());
  fireEvent.click(screen.getByText("Reload policy"));
  await screen.findByDisplayValue("88");
});

it("never offers an empty policy for an unreadable response", async () => {
  invoke.mockResolvedValue({ policy: {} });
  render(<DelegationPolicy />);
  fireEvent.click(screen.getByText("Load policy"));
  await screen.findByText(/incomplete delegation policy/);
  expect(screen.queryByText("Save delegation policy")).toBeNull();
});
