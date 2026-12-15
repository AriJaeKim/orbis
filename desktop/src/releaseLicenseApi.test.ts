import { beforeEach, describe, expect, it, vi } from "vitest";

const tauri = vi.hoisted(() => ({
  invoke: vi.fn<(cmd: string, args?: Record<string, unknown>) => Promise<unknown>>(),
}));
vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => true, invoke: tauri.invoke }));

import {
  importAndReloadLicense, importedLicenseSnapshot, LICENSE_IMPORT_REFUSED, licenseFromDaemon,
} from "./api";
import { deriveLicenseState, LICENSE_CUSTOMER_HIDDEN, type LicenseFields } from "./components/license/licenseModel";

const FUTURE = "2099-01-01T00:00:00Z";
const NOW_SECS = Date.UTC(2026, 11, 15) / 1000;
/// The daemon's `/v1/license` and `/v1/license/import` view, as release_ipc passes it on (no `schema_version`).
const view = (overrides: Record<string, unknown> = {}) => ({
  status: "valid", valid: true, edition: "pro", seats: 3, expiry: FUTURE, perpetual_fallback: true, ...overrides,
});
const BLANK = { edition: null, seats: null, expiry: null };

describe("licenseFromDaemon: the whole reply must be coherent", () => {
  it("shows Commercial Active only for a coherent valid reply", () => {
    const snap = licenseFromDaemon(view());
    expect(snap?.verification).toBe("valid");
    expect(snap?.fields?.customer).toBe(LICENSE_CUSTOMER_HIDDEN);
    expect(deriveLicenseState(snap, NOW_SECS).kind).toBe("commercial_active");
  });

  it("refuses status valid with valid false (future expiry) instead of showing Commercial Active", () => {
    const snap = licenseFromDaemon(view({ valid: false }));
    expect(snap).toBeNull();
    expect(deriveLicenseState(snap, NOW_SECS).kind).not.toBe("commercial_active");
  });

  it.each([
    ["valid missing", view({ valid: undefined })],
    ["valid as a string", view({ valid: "true" })],
    ["valid as 1", view({ valid: 1 })],
    ["expired but valid true", view({ status: "expired", valid: true })],
    ["invalid but valid true", view({ status: "invalid", valid: true, ...BLANK })],
    ["perpetual_fallback missing", view({ perpetual_fallback: undefined })],
    ["perpetual_fallback as a string", view({ perpetual_fallback: "yes" })],
    ["valid without an edition", view({ edition: null })],
    ["valid with a blank edition", view({ edition: " " })],
    ["valid with zero seats", view({ seats: 0 })],
    ["valid with fractional seats", view({ seats: 1.5 })],
    ["valid with an unreadable expiry", view({ expiry: "2099-01-01" })],
    ["expired without fields", view({ status: "expired", valid: false, ...BLANK })],
    ["invalid that still carries fields", view({ status: "invalid", valid: false })],
  ])("refuses a contradictory reply: %s", (_label, reply) => {
    expect(licenseFromDaemon(reply)).toBeNull();
  });

  it("keeps coherent expired and invalid replies", () => {
    expect(licenseFromDaemon(view({ status: "expired", valid: false }))?.verification).toBe("expired");
    expect(licenseFromDaemon(view({ status: "invalid", valid: false, ...BLANK }))).toEqual({
      verification: "invalid", fields: null,
    });
  });
});

describe("importedLicenseSnapshot", () => {
  it("never keeps the pasted customer", () => {
    const fields: LicenseFields = {
      schema: 1, customer: "jane@example.com", edition: "pro", seats: 3, expiry: FUTURE, expiryUnixSecs: 4070908800,
    };
    const snap = importedLicenseSnapshot(fields);
    expect(snap.verification).toBe("unverified");
    expect(snap.fields?.customer).toBe(LICENSE_CUSTOMER_HIDDEN);
    expect(JSON.stringify(snap)).not.toContain("jane@example.com");
  });
});

describe("importAndReloadLicense: the import reply is validated before the reload", () => {
  const replies = (importReply: () => Promise<unknown>, statusReply: unknown = view()) =>
    tauri.invoke.mockImplementation(async (cmd) => {
      if (cmd === "import_license_json") return importReply();
      if (cmd === "get_daemon_license_status") return statusReply;
      throw new Error(`unexpected ${cmd}`);
    });
  const reloads = () => tauri.invoke.mock.calls.filter(([cmd]) => cmd === "get_daemon_license_status").length;

  beforeEach(() => {
    tauri.invoke.mockReset();
  });

  it("reloads the daemon's license after a confirmed import", async () => {
    replies(async () => view());
    const snap = await importAndReloadLicense("{}");
    expect(tauri.invoke).toHaveBeenCalledWith("import_license_json", { licenseJson: "{}" });
    expect(snap?.verification).toBe("valid");
    expect(reloads()).toBe(1);
  });

  it("accepts a confirmed import of an expired license", async () => {
    replies(async () => view({ status: "expired", valid: false }), view({ status: "expired", valid: false }));
    expect((await importAndReloadLicense("{}"))?.verification).toBe("expired");
  });

  it.each([
    ["an empty object", {}],
    ["an ok flag only", { ok: true }],
    ["an imported flag only", { imported: true }],
    ["null", null],
    ["a string", "ok"],
    ["a missing license", view({ status: "missing", valid: false, ...BLANK })],
    ["an invalid license", view({ status: "invalid", valid: false, ...BLANK })],
    ["a contradictory license", view({ valid: false })],
  ])("rejects an unrecognised import reply (%s) without reloading", async (_label, reply) => {
    replies(async () => reply);
    await expect(importAndReloadLicense("{}")).rejects.toBe(LICENSE_IMPORT_REFUSED);
    expect(reloads()).toBe(0);
  });

  it("passes on a refusal or disconnection from the daemon", async () => {
    const refused = { code: "daemon_http_error", message: "The Fleet Watch daemon reported an error." };
    replies(() => Promise.reject(refused));
    await expect(importAndReloadLicense("{}")).rejects.toBe(refused);
    expect(reloads()).toBe(0);
  });
});
