import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { LicenseCard, LicenseImportPanel } from "./LicenseCard";
import {
  deriveLicenseState,
  LICENSE_CUSTOMER_HIDDEN,
  LICENSE_IMPORT_MESSAGES,
  MAX_JSON_DEPTH,
  MAX_LICENSE_BYTES,
  parseExpiry,
  parseStrictJson,
  screenLicenseText,
  verifyLicenseViaDaemon,
  VERIFY_LICENSE_COMMAND,
  type LicenseFields,
  type LicenseImportError,
} from "./licenseModel";

const SIGNATURE = "ab".repeat(64);
const EXPIRY = "2030-01-01T00:00:00Z";
const EXPIRY_SECS = Date.UTC(2030, 0, 1) / 1000;
const BEFORE = EXPIRY_SECS - 1;
const AFTER = EXPIRY_SECS + 1;

const license = (overrides: Record<string, unknown> = {}) =>
  JSON.stringify({
    schema: 1,
    customer: "Acme Studio",
    edition: "commercial",
    seats: 5,
    expiry: EXPIRY,
    signature: SIGNATURE,
    ...overrides,
  });

const FIELDS: LicenseFields = {
  schema: 1,
  customer: "Acme Studio",
  edition: "commercial",
  seats: 5,
  expiry: EXPIRY,
  expiryUnixSecs: EXPIRY_SECS,
};

const errorOf = (text: string): LicenseImportError | "ok" => {
  const r = screenLicenseText(text);
  return r.ok ? "ok" : r.error;
};

describe("deriveLicenseState", () => {
  it("maps every verifier outcome and never locks local features", () => {
    const cases = [
      [null, BEFORE, "personal_fallback", "Personal / Perpetual Fallback"],
      [{ fields: FIELDS, verification: "valid" }, BEFORE, "commercial_active", "Commercial Active"],
      [{ fields: FIELDS, verification: "expired" }, BEFORE, "updates_expired_fallback", "Updates Expired — Perpetual Fallback Active"],
      [{ fields: FIELDS, verification: "valid" }, AFTER, "updates_expired_fallback", "Updates Expired — Perpetual Fallback Active"],
      [{ fields: FIELDS, verification: "invalid" }, BEFORE, "unverified_invalid", "Unverified / Invalid"],
      [{ fields: FIELDS, verification: "unverified" }, BEFORE, "unverified_invalid", "Unverified / Invalid"],
      [{ fields: null, verification: "valid" }, BEFORE, "unverified_invalid", "Unverified / Invalid"],
    ] as const;
    for (const [snapshot, now, kind, label] of cases) {
      const state = deriveLicenseState(snapshot, now);
      expect(state.kind).toBe(kind);
      expect(state.label).toBe(label);
      expect(state.localFeaturesAvailable).toBe(true);
      expect(state.updatesIncluded).toBe(kind === "commercial_active");
    }
  });

  it("treats the exact expiry second as expired, like license.rs (now >= expiry)", () => {
    expect(deriveLicenseState({ fields: FIELDS, verification: "valid" }, EXPIRY_SECS).kind).toBe(
      "updates_expired_fallback",
    );
  });
});

describe("screenLicenseText", () => {
  it("accepts a minted-shape license as unverified, keeping no signature", () => {
    const r = screenLicenseText(license({ note: "extra fields are signed too" }));
    expect(r).toEqual({ ok: true, verification: "unverified", fields: FIELDS });
    expect(JSON.stringify(r)).not.toContain(SIGNATURE);
  });

  it("accepts a UTF-8 BOM and whitespace inside the signature hex", () => {
    expect(errorOf(`﻿${license()}`)).toBe("ok");
    expect(errorOf(license({ signature: `${SIGNATURE.slice(0, 64)}\n ${SIGNATURE.slice(64)}` }))).toBe("ok");
  });

  it("rejects each malformed field in license.rs order", () => {
    const unsupportedSchema = 2;
    const cases: Array<[string, LicenseImportError]> = [
      ["", "empty"],
      ["   ", "empty"],
      ["{", "malformed_json"],
      ['{"schema":1,}', "malformed_json"],
      [`${license()} trailing`, "malformed_json"],
      ['{"schema":1,"schema":1}', "malformed_json"],
      ["NaN", "malformed_json"],
      ["[1]", "not_an_object"],
      ['"text"', "not_an_object"],
      [license({ schema: unsupportedSchema }), "bad_schema"],
      [license({ schema: "1" }), "bad_schema"],
      [license({ schema: 1.0 }).replace('"schema":1', '"schema":1.0'), "bad_schema"],
      [license({ seats: 0 }), "bad_seats"],
      [license({ seats: -1 }), "bad_seats"],
      [license({ seats: 2.5 }), "bad_seats"],
      [license({ seats: "5" }), "bad_seats"],
      [license().replace('"seats":5', '"seats":1e1'), "bad_seats"],
      [license().replace('"seats":5', '"seats":99999999999999999999'), "bad_seats"],
      [license({ customer: "  " }), "bad_customer"],
      [license({ customer: "\u001c" }), "bad_customer"],
      [license({ edition: 7 }), "bad_edition"],
      [license({ expiry: null }), "bad_expiry"],
      [license({ signature: "" }), "bad_signature_field"],
      [license({ expiry: "2030-01-01" }), "bad_expiry_format"],
      [license({ expiry: "2030-02-30T00:00:00Z" }), "bad_expiry_format"],
      [license({ expiry: "2030-01-01T24:00:00Z" }), "bad_expiry_format"],
      [license({ expiry: "0000-01-01T00:00:00Z" }), "bad_expiry_format"],
      [license({ expiry: "2030-01-01T00:00:00+00:00" }), "bad_expiry_format"],
      [license({ signature: "ab".repeat(63) }), "bad_signature_encoding"],
      [license({ signature: "zz".repeat(64) }), "bad_signature_encoding"],
    ];
    for (const [text, error] of cases) expect([text, errorOf(text)]).toEqual([text, error]);
  });

  it("rejects payloads over MAX_LICENSE_BYTES measured in UTF-8 bytes", () => {
    const base = license({ pad: "" });
    const fits = license({ pad: "x".repeat(MAX_LICENSE_BYTES - base.length) });
    expect(new TextEncoder().encode(fits).length).toBe(MAX_LICENSE_BYTES);
    expect(errorOf(fits)).toBe("ok");
    expect(errorOf(license({ pad: "x".repeat(MAX_LICENSE_BYTES - base.length + 1) }))).toBe("too_large");
    // 3-byte characters: under the limit in UTF-16 units, over it in bytes.
    expect(errorOf(license({ pad: "€".repeat(MAX_LICENSE_BYTES / 2) }))).toBe("too_large");
  });

  it("refuses pasted signing keys without echoing them", () => {
    const secret = "-----BEGIN PRIVATE KEY-----\nMC4CAQAwBQYDK2VwBCIEIDEADBEEF\n-----END PRIVATE KEY-----";
    const results = [screenLicenseText(secret), screenLicenseText(license({ private_key: "DEADBEEF" }))];
    for (const r of results) {
      expect(r.ok).toBe(false);
      if (!r.ok) expect(r.error).toBe("private_key");
      expect(JSON.stringify(r)).not.toMatch(/DEADBEEF/);
    }
  });

  it("never echoes the pasted text in any error message", () => {
    const marker = "SENTINEL_9f2c";
    const inputs = [`{${marker}`, `[\"${marker}\"]`, license({ seats: marker }), license({ signature: marker })];
    for (const input of inputs) {
      const r = screenLicenseText(input);
      expect(r.ok).toBe(false);
      expect(JSON.stringify(r)).not.toContain(marker);
    }
    for (const message of Object.values(LICENSE_IMPORT_MESSAGES)) expect(message).not.toContain("{");
  });
});

describe("parseStrictJson", () => {
  it("bounds nesting depth at fw-core MAX_DEPTH", () => {
    const nest = (depth: number) => "[".repeat(depth) + "]".repeat(depth);
    expect(() => parseStrictJson(nest(MAX_JSON_DEPTH))).not.toThrow();
    expect(() => parseStrictJson(nest(MAX_JSON_DEPTH + 1))).toThrow();
  });

  it("rejects non-JSON tokens and duplicate keys after unescaping", () => {
    for (const bad of ["'a'", "01", "+1", "1.", "tru", "nul", '{"a":1,"\\u0061":2}', '"\u0001"', "{} {}"]) {
      expect(() => parseStrictJson(bad), bad).toThrow();
    }
    expect(parseStrictJson('{"__proto__":{"x":1}}')).toHaveProperty("__proto__");
  });
});

describe("parseExpiry", () => {
  it("matches the minted UTC instant, including leap days", () => {
    expect(parseExpiry(EXPIRY)).toBe(EXPIRY_SECS);
    expect(parseExpiry("2028-02-29T12:34:56Z")).toBe(Date.UTC(2028, 1, 29, 12, 34, 56) / 1000);
    expect(parseExpiry("2029-02-29T00:00:00Z")).toBeNull();
    // chrono: 0001-01-01T00:00:00Z is -62135596800 (Date.UTC would map year 1 to 1901).
    expect(parseExpiry("0001-01-01T00:00:00Z")).toBe(-62135596800);
  });
});

describe("LicenseCard markup", () => {
  it("labels the card and announces the state politely", () => {
    const html = renderToStaticMarkup(
      <LicenseCard snapshot={{ fields: FIELDS, verification: "valid" }} nowUnixSecs={BEFORE} />,
    );
    expect(html).toMatch(/<section[^>]*aria-labelledby="([^"]+)"[^>]*data-license-state="commercial_active"/);
    const labelledBy = /aria-labelledby="([^"]+)"/.exec(html)?.[1];
    expect(html).toContain(`<h2 id="${labelledBy}">`);
    expect(html).toMatch(/role="status" aria-live="polite"[^>]*>Commercial Active</);
    expect(html).toContain("Local features: available");
    expect(html).toContain("Updates: included");
    expect(html).toContain('<time dateTime="2030-01-01T00:00:00Z">2030-01-01 00:00 UTC</time>');
    expect(html).not.toContain(SIGNATURE);
  });

  it("keeps local features available when updates expired", () => {
    const html = renderToStaticMarkup(
      <LicenseCard snapshot={{ fields: FIELDS, verification: "expired" }} nowUnixSecs={AFTER} />,
    );
    expect(html).toContain("Updates Expired — Perpetual Fallback Active");
    expect(html).toContain("Local features: available");
    expect(html).toContain("Updates: not included");
  });

  it("shows the personal fallback with no license and a labelled import field", () => {
    const html = renderToStaticMarkup(<LicenseCard snapshot={null} nowUnixSecs={BEFORE} />);
    expect(html).toContain("Personal / Perpetual Fallback");
    expect(html).not.toContain("<dl");
    const inputId = /<textarea[^>]*\sid="([^"]+)"/.exec(html)?.[1];
    expect(html).toContain(`<label for="${inputId}">Paste license.json</label>`);
    expect(html).toContain('aria-invalid="false"');
    expect(html).toContain('spellcheck="false"');
    expect(html).not.toContain('role="alert"');
  });

  it("announces an import error as an alert linked to the field, without the pasted text", () => {
    const draft = '{"schema":1,"customer":"SENTINEL_77"';
    const html = renderToStaticMarkup(
      <LicenseImportPanel draft="" result={screenLicenseText(draft)} onDraftChange={() => {}} onSubmit={() => {}} />,
    );
    const alertId = /<p id="([^"]+)" role="alert"/.exec(html)?.[1];
    expect(alertId).toBeTruthy();
    expect(html).toMatch(new RegExp(`aria-describedby="[^"]*${alertId}"`));
    expect(html).toContain('aria-invalid="true"');
    expect(html).toContain(LICENSE_IMPORT_MESSAGES.malformed_json.replace(/'/g, "&#x27;"));
    expect(html).not.toContain("SENTINEL_77");
  });

  it("shows a screened license as pending signature check", () => {
    const html = renderToStaticMarkup(
      <LicenseImportPanel draft="" result={screenLicenseText(license())} onDraftChange={() => {}} onSubmit={() => {}} />,
    );
    expect(html).toContain("Signature check pending");
    expect(html).toContain('aria-label="Screened license"');
    expect(html).not.toContain(SIGNATURE);
    expect(html).not.toContain("Acme Studio");
    expect(html).toContain(LICENSE_CUSTOMER_HIDDEN);
  });
});

describe("verifyLicenseViaDaemon", () => {
  it.each(["valid", "expired", "invalid"] as const)("passes through a %s verdict", async (verdict) => {
    const fetcher = vi.fn().mockResolvedValue({ verification: verdict });
    const snap = await verifyLicenseViaDaemon(license(), fetcher);
    expect(fetcher).toHaveBeenCalledWith(VERIFY_LICENSE_COMMAND, { licenseText: license() });
    expect(snap.verification).toBe(verdict);
    expect(snap.fields?.customer).toBe("Acme Studio");
  });

  it("accepts a bare string verdict", async () => {
    expect((await verifyLicenseViaDaemon(license(), async () => "valid")).verification).toBe("valid");
  });

  it("marks a file that fails screening invalid without calling the daemon", async () => {
    const fetcher = vi.fn();
    const snap = await verifyLicenseViaDaemon("not json", fetcher);
    expect(snap).toEqual({ fields: null, verification: "invalid" });
    expect(fetcher).not.toHaveBeenCalled();
  });

  it("fails closed to unverified when the daemon is unreachable, never locking local features", async () => {
    const snap = await verifyLicenseViaDaemon(license(), () => Promise.reject(new Error("network down")));
    expect(snap.verification).toBe("unverified");
    const state = deriveLicenseState(snap, BEFORE);
    expect(state.kind).toBe("unverified_invalid");
    expect(state.localFeaturesAvailable).toBe(true);
  });

  it("treats an unrecognised reply as unverified", async () => {
    for (const reply of [null, 42, { verification: "bogus" }, {}]) {
      expect((await verifyLicenseViaDaemon(license(), async () => reply)).verification).toBe("unverified");
    }
  });
});

describe("hardening", () => {
  it("fails closed to unverified_invalid on NaN timestamps or unexpected verification strings", () => {
    const nan = deriveLicenseState({ fields: FIELDS, verification: "valid" }, Number.NaN);
    expect(nan.kind).toBe("unverified_invalid");
    expect(nan.localFeaturesAvailable).toBe(true);
    const badExpiry = deriveLicenseState(
      { fields: { ...FIELDS, expiryUnixSecs: Number.NaN }, verification: "valid" },
      BEFORE,
    );
    expect(badExpiry.kind).toBe("unverified_invalid");
    const odd = deriveLicenseState({ fields: FIELDS, verification: "VALID" as never }, BEFORE);
    expect(odd.kind).toBe("unverified_invalid");
    expect(odd.localFeaturesAvailable).toBe(true);
  });

  it("rejects Unicode-escaped secret keys and PEM values in parsed JSON", () => {
    const inject = (frag: string) => license().replace('"customer"', frag + ',"customer"');
    expect(errorOf(inject('"\\u0070rivate_key":"x"'))).toBe("private_key");
    expect(errorOf(inject('"\\u0073igning_key":"x"'))).toBe("private_key");
    expect(errorOf(inject('"note":["-----BEGIN \\u0050RIVATE KEY-----"]'))).toBe("private_key");
    expect(errorOf(license({ passphrase: "p" }))).toBe("private_key");
  });

  it("labels unverified fields as Unverified license and never renders their customer", () => {
    for (const verification of ["unverified", "invalid"] as const) {
      const html = renderToStaticMarkup(
        <LicenseCard snapshot={{ fields: { ...FIELDS, customer: "jane@example.com" }, verification }} nowUnixSecs={BEFORE} />,
      );
      expect(html).toContain('aria-label="Unverified license"');
      expect(html).not.toContain("jane@example.com");
      expect(html).toContain(LICENSE_CUSTOMER_HIDDEN);
    }
  });

  it("escapes hostile text in an installed license", () => {
    const hostile: LicenseFields = { ...FIELDS, customer: "<script>alert(1)</script>" };
    const html = renderToStaticMarkup(
      <LicenseCard snapshot={{ fields: hostile, verification: "valid" }} nowUnixSecs={BEFORE} />,
    );
    expect(html).toContain('aria-label="Installed license"');
    expect(html).not.toContain("<script>");
    expect(html).toContain("&lt;script&gt;");
  });
});
