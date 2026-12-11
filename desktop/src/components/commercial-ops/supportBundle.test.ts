import { describe, expect, it, vi } from "vitest";
import { isVerifiedSupportReceipt, requestSupportBundle } from "./storage";
import { buildSupportBundle, type SupportBundleHost } from "./supportBundle";
import { DEFAULT_SUPPORT_ARTIFACTS } from "./types";

const encode = (value: string) => new TextEncoder().encode(value);
const decode = (value: Uint8Array) => new TextDecoder().decode(value);
const requested = DEFAULT_SUPPORT_ARTIFACTS
  .filter(({ id }) => ["daemon-logs", "health-snapshot", "provider-config"].includes(id))
  .map((item) => ({ ...item, included: item.id !== "provider-config" }))
  .reverse();

function fixture(sources: Record<string, string>, rejected?: string, corrupt = false) {
  const readArtifact = vi.fn(async (id: string) => sources[id] ? encode(sources[id]) : null);
  const redactArtifact = vi.fn(async (id: string, bytes: Uint8Array) => {
    if (id === rejected) throw new Error(decode(bytes));
    return bytes;
  });
  // Serialize host inputs to inspect the exact manifest and payload crossing the archive boundary.
  const prepareArchive = vi.fn<SupportBundleHost["prepareArchive"]>(async (entries, manifest) => {
    const bytes = encode(JSON.stringify({ manifest, files: entries.map(({ filename, bytes }) => [filename, decode(bytes)]) }));
    const digest = await crypto.subtle.digest("SHA-256", bytes);
    const sha256 = Array.from(new Uint8Array(digest), (byte) => byte.toString(16).padStart(2, "0")).join("");
    return { bundleName: "support.zip", bytes: corrupt ? encode("different bytes") : bytes, sha256 };
  });
  return { readArtifact, redactArtifact, prepareArchive };
}

describe("partial support bundles", () => {
  it("prioritizes health, records a missing log, and never reads deselected config", async () => {
    const host = fixture({ "health-snapshot": "healthy snapshot", "provider-config": "DESELECTED_MARKER" });
    const output = await buildSupportBundle(requested, host);
    if ("error" in output) throw new Error(output.error);
    expect(host.readArtifact.mock.calls.map(([id]) => id)).toEqual(["health-snapshot", "daemon-logs"]);
    expect(output.receipt).toMatchObject({
      status: "partial",
      includedFiles: ["health-probe.json"],
      sha256Verified: true,
      manifest: [
        { id: "health-snapshot", disposition: "included" },
        { id: "daemon-logs", disposition: "unavailable" },
        { id: "provider-config", disposition: "deselected" },
      ],
    });
    expect(decode(output.archive)).toContain("healthy snapshot");
    expect(decode(output.archive)).not.toContain("DESELECTED_MARKER");
    expect(await requestSupportBundle(requested, () => output.receipt)).toEqual({ receipt: output.receipt });
    expect(isVerifiedSupportReceipt({ ...output.receipt, includedFiles: ["health-probe.json", "provider-config.redacted.json"] }, requested)).toBe(false);
    expect(isVerifiedSupportReceipt({ ...output.receipt, status: "complete", manifest: output.receipt.manifest! }, requested)).toBe(false);
  });

  it("withholds a redaction failure and keeps its raw bytes out of the archive", async () => {
    const host = fixture({ "health-snapshot": "healthy", "daemon-logs": "RAW_MARKER" }, "daemon-logs");
    const output = await buildSupportBundle(requested, host);
    if ("error" in output) throw new Error(output.error);
    expect(output.receipt.manifest).toContainEqual({
      id: "daemon-logs", filename: "daemon-events.tail.log", disposition: "withheld_redaction",
    });
    expect(decode(output.archive)).not.toContain("RAW_MARKER");
    expect(host.prepareArchive.mock.calls[0][0].map(({ filename }) => filename)).toEqual(["health-probe.json"]);
  });

  it("fails closed without usable selected evidence and never prepares an archive", async () => {
    const host = fixture({ "health-snapshot": "RAW_MARKER" }, "health-snapshot");
    const output = await buildSupportBundle(requested, host);
    expect(output).toMatchObject({ error: "No usable selected evidence for the support bundle." });
    expect(host.prepareArchive).not.toHaveBeenCalled();
    expect(JSON.stringify(output)).not.toContain("RAW_MARKER");
  });

  it("reserves the evidence budget for health before considering optional logs", async () => {
    const host = fixture({ "health-snapshot": "h".repeat(200 * 1024), "daemon-logs": "l".repeat(80 * 1024) });
    const output = await buildSupportBundle(requested, host);
    expect(output).toMatchObject({ receipt: { status: "partial", includedFiles: ["health-probe.json"] } });
  });

  it("returns an error when the prepared archive differs from its SHA-256", async () => {
    const host = fixture({ "health-snapshot": "healthy" }, undefined, true);
    expect(await buildSupportBundle(requested, host)).toMatchObject({
      error: "Could not verify the redacted support archive.",
    });
  });
});
