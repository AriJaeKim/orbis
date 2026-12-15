// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { LicenseCard } from "./LicenseCard";
import { importFailureResult, LICENSE_CUSTOMER_HIDDEN, LICENSE_IMPORT_MESSAGES, type LicenseFields } from "./licenseModel";

const CUSTOMER = "jane@example.com";
const LICENSE = JSON.stringify({
  schema: 1, customer: CUSTOMER, edition: "commercial", seats: 5, expiry: "2030-01-01T00:00:00Z",
  signature: "ab".repeat(64),
});
const PENDING = /Signature check pending/;

const paste = (onImport: (fields: LicenseFields, text: string) => void | Promise<unknown>) => {
  render(<LicenseCard snapshot={null} nowUnixSecs={0} onImport={onImport} />);
  fireEvent.change(screen.getByLabelText("Paste license.json"), { target: { value: LICENSE } });
  fireEvent.click(screen.getByRole("button", { name: "Check license" }));
};

afterEach(cleanup);

describe("license import: customer redaction", () => {
  it("never renders or hands on the pasted customer", () => {
    const onImport = vi.fn();
    paste(onImport);
    expect(screen.getByText(PENDING)).toBeTruthy();
    expect(document.body.textContent).not.toContain(CUSTOMER);
    expect(document.body.textContent).toContain(LICENSE_CUSTOMER_HIDDEN);
    const [fields, text] = onImport.mock.calls[0];
    expect(fields.customer).toBe(LICENSE_CUSTOMER_HIDDEN);
    expect(text).toBe(LICENSE);
  });
});

describe("license import: the daemon's answer settles the card", () => {
  it("shows a refusal and clears the pending note", async () => {
    paste(() => Promise.reject({ code: "daemon_http_error", message: "The Fleet Watch daemon reported an error." }));
    await waitFor(() => expect(screen.getByRole("alert").textContent).toBe(LICENSE_IMPORT_MESSAGES.import_refused));
    expect(screen.queryByText(PENDING)).toBeNull();
  });

  it("shows a disconnection and clears the pending note", async () => {
    paste(() => Promise.reject({ code: "daemon_unreachable", message: "x" }));
    await waitFor(() => expect(screen.getByRole("alert").textContent).toBe(LICENSE_IMPORT_MESSAGES.import_unreachable));
    expect(screen.queryByText(PENDING)).toBeNull();
  });

  it("clears the pending note once the import is confirmed", async () => {
    paste(() => Promise.resolve());
    await waitFor(() => expect(screen.queryByText(PENDING)).toBeNull());
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("keeps the pending note for a caller that does not report the outcome", () => {
    paste(() => undefined);
    expect(screen.getByText(PENDING)).toBeTruthy();
  });
});

describe("importFailureResult", () => {
  it("maps errors to fixed text and never echoes the error", () => {
    expect(importFailureResult({ code: "offline", message: "secret" })).toMatchObject({ error: "import_unreachable" });
    expect(importFailureResult({ code: "license_import_refused" })).toMatchObject({ error: "import_refused" });
    expect(importFailureResult(new Error("secret"))).toMatchObject({ error: "import_refused" });
    expect(JSON.stringify(importFailureResult({ code: "daemon_http_error", message: "secret" }))).not.toContain("secret");
  });
});
