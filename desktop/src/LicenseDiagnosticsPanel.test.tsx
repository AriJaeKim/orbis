import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { ShellError } from "./types";

const tauriMocks = vi.hoisted(() => ({
  isTauri: vi.fn<() => boolean>(() => false),
  invoke: vi.fn<(cmd: string, args?: Record<string, unknown>) => Promise<unknown>>(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: tauriMocks.isTauri,
  invoke: tauriMocks.invoke,
}));

import { OFFLINE } from "./api";
import {
  canActivate, INITIAL_STATE, LicenseDiagnosticsView, type LicenseDiagnosticsState,
} from "./LicenseDiagnosticsPanel";
import {
  activateToken, COMMANDS, DEMO_LICENSE_DETAILS, DEMO_REPORT, DEMO_TOKEN, demoActivate, demoVerify, exportReport,
  licenseDiagApi, MAX_TOKEN_CHARS, screenToken, TOKEN_PREFIX, verifyToken, withDemo, type DiagnosticsReport,
  type LicenseDetails,
} from "./licenseDiagApi";

const b64url = (doc: unknown) =>
  btoa(JSON.stringify(doc)).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");

const GOOD_DOC = { schema: 1, edition: "Team", seats: 3, expiry: "2027-06-30", features: ["pacing", "Bad Feature!"],
  customer: "Acme Corp", signature: "abc123" };

const LIVE_DETAILS: LicenseDetails = {
  status: { enforced: true, mode: "licensed", reason: "license_valid" },
  present: true,
  verified: true,
  verification_reason: "license_valid",
  plan: "Team",
  expiry: "2027-06-30",
  seats: 3,
  features: ["pacing"],
  key_fingerprint: "SHA256:aaaa:bbbb:cccc:dddd:eeee:ffff:0000:1111",
};

const noop = () => {};
const handlers = { onRefresh: noop, onTokenChange: noop, onVerify: noop, onActivate: noop, onExport: noop };
const render = (state: Partial<LicenseDiagnosticsState>, demoToken = false) =>
  renderToStaticMarkup(
    <LicenseDiagnosticsView state={{ ...INITIAL_STATE, ...state }} {...handlers}
                            onUseDemoToken={demoToken ? noop : undefined} />,
  );

beforeEach(() => {
  tauriMocks.isTauri.mockReset().mockReturnValue(false);
  tauriMocks.invoke.mockReset();
});

describe("screenToken", () => {
  it("accepts raw JSON, base64url and the FWL1. prefix, keeping only bounded display fields", () => {
    const want = { ok: true, fields: { plan: "Team", expiry: "2027-06-30", seats: 3, features: ["pacing"] } };
    expect(screenToken(JSON.stringify(GOOD_DOC))).toEqual(want);
    expect(screenToken(b64url(GOOD_DOC))).toEqual(want);
    expect(screenToken(`  ${TOKEN_PREFIX}${b64url(GOOD_DOC)}\n`)).toEqual(want);
  });

  it("never returns the customer or signature", () => {
    const out = JSON.stringify(screenToken(JSON.stringify(GOOD_DOC)));
    expect(out).not.toContain("Acme");
    expect(out).not.toContain("abc123");
  });

  it("rejects empty, oversized and malformed tokens", () => {
    expect(screenToken("   ")).toEqual({ ok: false, reason: "token_empty" });
    expect(screenToken("A".repeat(MAX_TOKEN_CHARS + 1))).toEqual({ ok: false, reason: "token_too_large" });
    expect(screenToken("FWL1.%%%")).toEqual({ ok: false, reason: "token_malformed" });
    expect(screenToken("{not json")).toEqual({ ok: false, reason: "token_malformed" });
    expect(screenToken(JSON.stringify([1, 2]))).toEqual({ ok: false, reason: "token_malformed" });
    expect(screenToken(JSON.stringify({ edition: "Team" }))).toEqual({ ok: false, reason: "token_malformed" });
  });

  it("refuses any token that carries private key material", () => {
    const secret = { reason: "token_contains_secret", ok: false };
    expect(screenToken(JSON.stringify({ ...GOOD_DOC, private_key: "x" }))).toEqual(secret);
    expect(screenToken(JSON.stringify({ ...GOOD_DOC, nested: { Seed: "x" } }))).toEqual(secret);
    expect(screenToken(b64url({ ...GOOD_DOC, note: "-----BEGIN PRIVATE KEY-----" }))).toEqual(secret);
  });
});

describe("demo verification", () => {
  it("accepts only DEMO_TOKEN as signed, deterministically", () => {
    const first = demoVerify(DEMO_TOKEN);
    expect(first).toEqual({ valid: true, reason: "license_valid", plan: "Pro (demo)", expiry: "2027-12-31T00:00:00+00:00",
      seats: 5, features: ["pacing", "providers", "diagnostics"] });
    expect(demoVerify(DEMO_TOKEN)).toEqual(first);
    expect(demoVerify(b64url(GOOD_DOC))).toMatchObject({ valid: false, reason: "demo_signature_not_checked", plan: "Team" });
    expect(demoVerify("nope")).toEqual({ valid: false, reason: "token_malformed", plan: null, expiry: null, seats: null,
      features: [] });
  });

  it("activates only a valid demo token", () => {
    expect(demoActivate(DEMO_TOKEN)).toMatchObject({ activated: true, details: DEMO_LICENSE_DETAILS });
    expect(demoActivate(b64url(GOOD_DOC))).toMatchObject({ activated: false, details: null });
  });
});

describe("bridge", () => {
  it("falls back to flagged demo values only outside Tauri", async () => {
    expect(await verifyToken(DEMO_TOKEN)).toMatchObject({ demo: true, value: { valid: true } });
    expect(await activateToken(DEMO_TOKEN)).toMatchObject({ demo: true, value: { activated: true } });
    expect(await exportReport()).toEqual({ value: DEMO_REPORT, demo: true });
    expect(tauriMocks.invoke).not.toHaveBeenCalled();
  });

  it("rethrows live errors instead of fabricating demo data", async () => {
    tauriMocks.isTauri.mockReturnValue(true);
    const live: ShellError = { code: "script_failed", message: "Diagnostics export failed." };
    tauriMocks.invoke.mockRejectedValue(live);
    await expect(exportReport()).rejects.toEqual(live);
    await expect(verifyToken("x")).rejects.toEqual(live);
    // Even an "offline"-coded error from a live window is not swapped for demo data.
    tauriMocks.invoke.mockRejectedValue(OFFLINE);
    await expect(withDemo(licenseDiagApi.report, () => DEMO_REPORT)).rejects.toEqual(OFFLINE);
  });

  it("calls the typed commands with the token argument", async () => {
    tauriMocks.isTauri.mockReturnValue(true);
    tauriMocks.invoke.mockResolvedValue({ valid: false, reason: "license_invalid" });
    expect(await verifyToken("FWL1.abc")).toEqual({ value: { valid: false, reason: "license_invalid" }, demo: false });
    await activateToken("FWL1.abc");
    await licenseDiagApi.details();
    await exportReport();
    expect(tauriMocks.invoke.mock.calls).toEqual([
      [COMMANDS.verify, { token: "FWL1.abc" }],
      [COMMANDS.activate, { token: "FWL1.abc" }],
      [COMMANDS.details, undefined],
      [COMMANDS.report, undefined],
    ]);
    expect(COMMANDS).toEqual({ details: "get_license_details", verify: "verify_license_token",
      activate: "activate_license_token", report: "export_diagnostics_report" });
  });
});

describe("canActivate", () => {
  const valid = { checkedToken: "tok", check: demoVerify(DEMO_TOKEN), activated: false, demo: true };
  const busy = INITIAL_STATE.busy;
  it("requires a valid check of exactly the current text", () => {
    expect(canActivate({ token: " tok ", tokenResult: valid, busy })).toBe(true);
    expect(canActivate({ token: "tok2", tokenResult: valid, busy })).toBe(false);
    expect(canActivate({ token: "tok", tokenResult: null, busy })).toBe(false);
    expect(canActivate({ token: "tok", tokenResult: { ...valid, check: { ...valid.check, valid: false } }, busy }))
      .toBe(false);
    expect(canActivate({ token: "tok", tokenResult: { ...valid, activated: true }, busy })).toBe(false);
    expect(canActivate({ token: "tok", tokenResult: valid, busy: { ...busy, activate: true } })).toBe(false);
  });
});

describe("LicenseDiagnosticsView", () => {
  it("shows plan, expiry, features and the public key fingerprint, never key material", () => {
    const html = render({ details: { data: LIVE_DETAILS, offline: null, error: null, errorCode: null } });
    for (const text of ["Team", "2027-06-30", "pacing", LIVE_DETAILS.key_fingerprint!, "Verified offline", "Licensed"]) {
      expect(html).toContain(text);
    }
    expect(html).not.toMatch(/BEGIN|PRIVATE KEY/);
    expect(html).not.toContain("Demo data.");
  });

  it("marks offline demo details and offers the demo token", () => {
    const html = render({ details: { data: DEMO_LICENSE_DETAILS, offline: OFFLINE.message, error: null, errorCode: null } },
      true);
    expect(html).toContain("Demo data.");
    expect(html).toContain("Paste demo token");
    expect(render({})).not.toContain("Paste demo token");
  });

  it("shows a load error without inventing details", () => {
    const html = render({ details: { data: null, offline: null, error: "License check failed.", errorCode: "x" } });
    expect(html).toContain("Could not load license details.");
    expect(html).not.toContain("Key fingerprint");
  });

  it("renders the check result but never echoes the pasted token outside the box", () => {
    const token = `${TOKEN_PREFIX}${b64url(GOOD_DOC)}`;
    const check = { valid: false, reason: "license_invalid", plan: "Team", expiry: "2027-06-30", seats: 3, features: [] };
    const html = render({ token, tokenResult: { checkedToken: token, check, activated: false, demo: false } });
    expect(html).toContain("Not valid");
    expect(html).toContain("Team · expires 2027-06-30 · 3 seats");
    // The token appears once: as the textarea's own value.
    expect(html.split(token).length - 1).toBe(1);
    expect(html).toMatch(/<button class="btn primary" disabled="">Activate<\/button>/);
  });

  it("enables Activate after a valid check and clears it after activation", () => {
    const check = demoVerify(DEMO_TOKEN);
    const ready = render({ token: DEMO_TOKEN, tokenResult: { checkedToken: DEMO_TOKEN, check, activated: false, demo: true } });
    expect(ready).toMatch(/<button class="btn primary">Activate<\/button>/);
    expect(ready).toContain("Demo result: no signature was checked.");
    const done = render({ token: "", tokenResult: { checkedToken: "", check, activated: true, demo: true } });
    expect(done).toContain("License activated.");
    expect(done).not.toContain(DEMO_TOKEN);
  });

  it("shows the SHA-256, its check and the redaction summary for an export", () => {
    const html = render({ report: { value: DEMO_REPORT, demo: true } });
    for (const text of [DEMO_REPORT.sha256, "Matches exporter", "6 of 6 files", "daemon/events.tail.jsonl", "truncated",
      DEMO_REPORT.export.file_name, "Demo export: no file was written."]) {
      expect(html).toContain(text);
    }
    const bad: DiagnosticsReport = { ...DEMO_REPORT, sha256_verified: false };
    const live = render({ report: { value: bad, demo: false } });
    expect(live).toContain("Does not match exporter");
    expect(live).not.toContain("Demo export");
  });

  it("shows an export error as an alert", () => {
    expect(render({ reportError: "Diagnostics export failed." }))
      .toMatch(/role="alert" aria-live="polite">Diagnostics export failed\.<\/p>/);
  });
});
