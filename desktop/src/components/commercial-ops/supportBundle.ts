import { isVerifiedSupportReceipt } from "./storage";
import type {
  SupportBundleArtifact,
  SupportBundleDisposition,
  SupportBundleExportFailure,
  SupportBundleExportResult,
  SupportBundleManifest,
} from "./types";

const PRIORITY = ["health-snapshot", "turn-meter", "routing-receipts", "daemon-logs"];
const MAX_EVIDENCE_BYTES = 256 * 1024;

interface ArchiveEntry {
  filename: string;
  bytes: Uint8Array;
}

export interface SupportBundleHost {
  readArtifact(id: string, maxBytes: number): Promise<Uint8Array | null>;
  redactArtifact(id: string, bytes: Uint8Array): Promise<Uint8Array | null>;
  /** Prepare a ZIP from only these entries and the manifest. The caller can publish it after verification. */
  prepareArchive(entries: ArchiveEntry[], manifest: SupportBundleManifest): Promise<{
    bundleName: string;
    bytes: Uint8Array;
    sha256: string;
  }>;
}

export async function buildSupportBundle(
  requested: readonly SupportBundleArtifact[],
  host: SupportBundleHost,
): Promise<{ receipt: SupportBundleExportResult; archive: Uint8Array } | SupportBundleExportFailure> {
  const artifacts = requested.map((artifact) => ({ ...artifact }));
  if (new Set(artifacts.map(({ id }) => id)).size !== artifacts.length ||
      new Set(artifacts.map(({ filename }) => filename.toLowerCase())).size !== artifacts.length ||
      artifacts.some(({ filename }) => !/^[a-z0-9][a-z0-9._-]*$/i.test(filename) ||
        filename.toLowerCase() === "manifest.json")) {
    return { error: "Invalid support bundle artifact list." };
  }

  const ordered = [
    ...PRIORITY.flatMap((id) => artifacts.filter((artifact) => artifact.id === id)),
    ...artifacts.filter(({ id }) => !PRIORITY.includes(id)),
  ];
  const entries: ArchiveEntry[] = [];
  const manifest: SupportBundleDisposition[] = [];
  let remaining = MAX_EVIDENCE_BYTES;
  for (const { id, filename, included } of ordered) {
    const entry: SupportBundleDisposition = { id, filename, disposition: included ? "unavailable" : "deselected" };
    manifest.push(entry);
    if (!included || !remaining) continue;
    const raw = await host.readArtifact(id, MAX_EVIDENCE_BYTES).catch(() => null);
    if (!raw?.byteLength || raw.byteLength > MAX_EVIDENCE_BYTES) continue;
    const redacted = await host.redactArtifact(id, raw).catch(() => null);
    if (!redacted?.byteLength) {
      entry.disposition = "withheld_redaction";
      continue;
    }
    if (redacted.byteLength > remaining) continue;
    entries.push({ filename, bytes: Uint8Array.from(redacted) });
    remaining -= redacted.byteLength;
    entry.disposition = "included";
  }

  if (!entries.length) return { error: "No usable selected evidence for the support bundle.", manifest };
  const status = manifest.some(({ disposition }) =>
    disposition === "unavailable" || disposition === "withheld_redaction") ? "partial" : "complete";
  const includedFiles = entries.map(({ filename }) => filename);
  try {
    const prepared = await host.prepareArchive(entries, { status, artifacts: manifest.map((entry) => ({ ...entry })) });
    const archive = Uint8Array.from(prepared.bytes);
    const digest = await globalThis.crypto.subtle.digest("SHA-256", archive);
    const sha256 = Array.from(new Uint8Array(digest), (byte) => byte.toString(16).padStart(2, "0")).join("");
    const receipt: SupportBundleExportResult = {
      bundleName: prepared.bundleName,
      exportedAt: new Date().toISOString(),
      includedFiles,
      totalEstimatedKb: (MAX_EVIDENCE_BYTES - remaining) / 1024,
      redacted: true,
      sha256,
      sha256Verified: archive.byteLength > 0 && sha256 === prepared.sha256.toLowerCase(),
      status,
      manifest,
    };
    if (isVerifiedSupportReceipt(receipt, artifacts)) return { receipt, archive };
  } catch {
    // Archive preparation and hashing failures must not expose diagnostics.
  }
  return { error: "Could not verify the redacted support archive.", manifest };
}
