// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const tauri = vi.hoisted(() => ({
  invoke: vi.fn<(cmd: string, args?: Record<string, unknown>) => Promise<unknown>>(),
}));
vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => true, invoke: tauri.invoke }));

import { App } from "./App";
import { LICENSE_IMPORT_MESSAGES } from "./components/license";

const CUSTOMER = "jane@example.com";
const LICENSE = JSON.stringify({
  schema: 1, customer: CUSTOMER, edition: "commercial", seats: 5, expiry: "2099-01-01T00:00:00Z",
  signature: "ab".repeat(64),
});
const MISSING = { status: "missing", valid: false, edition: null, seats: null, expiry: null, perpetual_fallback: true };
const VALID = { status: "valid", valid: true, edition: "commercial", seats: 5, expiry: "2099-01-01T00:00:00Z",
  perpetual_fallback: true };

const card = () => screen.getByRole("heading", { name: "License & Edition" }).closest("section") as HTMLElement;

function importInApp(importReply: () => Promise<unknown>, statusAfter: unknown = MISSING) {
  let imported = false;
  tauri.invoke.mockImplementation(async (cmd) => {
    if (cmd === "import_license_json") {
      imported = true;
      return importReply();
    }
    if (cmd === "get_daemon_license_status") return imported ? statusAfter : MISSING;
    throw { code: "offline", message: "not wired in this test" };
  });
  render(<App initialView="diagnostics" />);
  fireEvent.change(within(card()).getByLabelText("Paste license.json"), { target: { value: LICENSE } });
  fireEvent.click(within(card()).getByRole("button", { name: "Check license" }));
}

beforeEach(() => {
  window.localStorage.clear();
  window.localStorage.setItem("fw_desktop_onboarding_v1", JSON.stringify({ completed: true, skipped: false, mode: "vibe" }));
  tauri.invoke.mockReset();
});
afterEach(cleanup);

describe("App license import", () => {
  it("surfaces a daemon refusal and drops the unverified pending preview", async () => {
    importInApp(() => Promise.reject({ code: "daemon_http_error", message: "The Fleet Watch daemon reported an error." }));
    await waitFor(() =>
      expect(within(card()).getByRole("alert").textContent).toBe(LICENSE_IMPORT_MESSAGES.import_refused));
    expect(card().textContent).not.toMatch(/Signature check pending/);
    expect(card().getAttribute("data-license-state")).toBe("personal_fallback");
    expect(card().textContent).not.toContain(CUSTOMER);
  });

  it("surfaces a disconnection", async () => {
    importInApp(() => Promise.reject({ code: "daemon_absent", message: "The Fleet Watch daemon is not running." }));
    await waitFor(() =>
      expect(within(card()).getByRole("alert").textContent).toBe(LICENSE_IMPORT_MESSAGES.import_unreachable));
    expect(card().getAttribute("data-license-state")).toBe("personal_fallback");
  });

  it("surfaces an unrecognised import reply instead of trusting it", async () => {
    importInApp(async () => ({ ok: true }));
    await waitFor(() =>
      expect(within(card()).getByRole("alert").textContent).toBe(LICENSE_IMPORT_MESSAGES.import_refused));
    expect(card().getAttribute("data-license-state")).not.toBe("commercial_active");
  });

  it("shows the daemon's license after a confirmed import, never the pasted customer", async () => {
    importInApp(async () => VALID, VALID);
    await waitFor(() => expect(card().getAttribute("data-license-state")).toBe("commercial_active"));
    expect(card().textContent).not.toMatch(/Signature check pending/);
    expect(card().textContent).not.toContain(CUSTOMER);
  });
});
