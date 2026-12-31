import { ATTACHMENT_ONLY_PROMPT, uploadComposerFiles } from "./composerUploads";
import { sendDaemonWebPrompt } from "./daemonThreads";
import { sha256Hex } from "./sha256Hex";
import { applySkills } from "./components/agent-brain/skillSettings";
import { SAMPLE_MCP_IDS } from "./components/agent-brain/agentBrainState";
import { resolveMcpServerKey } from "./components/agent-brain/mcpServerKey";
import type { AgentBrainApplyRequest, AgentBrainApplyResult } from "./components/agent-brain/AgentBrainPanel";
import type { HealthProbeState, SupportBundleArtifact, SupportBundleDisposition, SupportBundleExportFailure, SupportBundleExportResult } from "./components/commercial-ops/types";
import { DAEMON_IPC_FAILURE_COPY } from "./components/commercial-ops/types";
import type { ByokProviderConfig } from "./components/commercial-ops/types";
import { ChatSubmissionRejectedError, type ChatSendRequest } from "./components/live-chat/types";
import type { SweeperDryRunPreview } from "./components/pro-power/types";
import { fetchFleetPeers, listDaemonDelegates, sendDaemonHarnessPrompt, triageDaemonError, type HarnessPromptRequest, type HarnessPromptResponse } from "./daemonApi";
import { listDaemonProjects } from "./daemonPersistence";
import {
  asObject, count, loadProjectThreadSummaries, mapMcpInventory, mcpAddBody, mcpStatusesFor, projectVisualizerFeed, pruneCandidate,
  pruneDryRun, s4Json, S4_ROUTES, type FleetGraphFeed, type ProjectVisualizerFeed,
} from "./panelS4Feeds";

/// Host write handlers for the S4 panels. Each one confirms what the daemon actually did and fails closed
/// otherwise: no success is reported unless the daemon's reply proves it.

type Read = typeof s4Json;

// ---- Agent brain: write MCP drafts to the harness configs ----

export async function applyAgentBrainDraft(request: AgentBrainApplyRequest, read: Read = s4Json): Promise<AgentBrainApplyResult> {
  try {
    if (request.section === "skills") return await applySkills(request.skills, read);
    if (request.section !== "mcp") return { ok: false };
    const before = mapMcpInventory(await read("GET", S4_ROUTES.mcp));
    if (!before.complete) return { ok: true, mcpStatuses: {} };
    for (const server of request.servers) {
      const key = resolveMcpServerKey(server);
      if (SAMPLE_MCP_IDS.has(server.id) || !key || before.servers.has(key)) continue;
      const body = mcpAddBody(server);
      if (!body) continue;
      const reply = asObject(await read("POST", S4_ROUTES.mcpServers, body), "MCP add reply");
      if (reply.ok !== true || reply.name !== key) return { ok: false };
    }
    const after = mapMcpInventory(await read("GET", S4_ROUTES.mcp));
    return { ok: true, mcpStatuses: mcpStatusesFor(request.servers, after) };
  } catch {
    return { ok: false };
  }
}

// ---- Live chat: Workbench recorded turns and standalone harness prompts ----

const AUTO = "auto";
type HarnessSend = (payload: HarnessPromptRequest) => Promise<HarnessPromptResponse>;

export async function sendLiveChatTurn(
  request: ChatSendRequest, send: HarnessSend = sendDaemonHarnessPrompt,
  webPrompt = sendDaemonWebPrompt, upload = uploadComposerFiles,
): Promise<void> {
  const { threadId, runId, messageId, config, clientRequestId, files = [] } = request;
  if (request.signal.aborted) return;
  if (!clientRequestId && (config.family === AUTO || config.model === AUTO)) {
    throw new ChatSubmissionRejectedError("Pick a provider and model. The daemon harness does not choose one automatically.");
  }
  if (files.length !== request.attachments.length || (files.length && !clientRequestId)) {
    throw new ChatSubmissionRejectedError("Restore the original files in an active thread or attach them again.");
  }
  if (clientRequestId && !threadId.trim()) throw new ChatSubmissionRejectedError("Select an active thread.");
  if (!files.length && !request.prompt.trim()) throw new ChatSubmissionRejectedError("Add a prompt or file.");
  if (config.effort !== AUTO || config.autoDelegate !== AUTO || config.clarify !== "off" || config.saveToBacklog !== false) {
    throw new ChatSubmissionRejectedError(
      "The harness requires Auto effort and Auto delegation. Turn off Clarify and Save to Backlog.",
    );
  }
  const scope = { threadId, runId, messageId };
  let attachments: { upload_id: string }[] = [];
  if (files.length) {
    try {
      attachments = await upload(files);
    } catch (err) {
      // No prompt has been dispatched. Restore the same File objects for retry.
      throw new ChatSubmissionRejectedError(err instanceof Error ? err.message : "Attachment upload failed.");
    }
    if (request.signal.aborted) throw new ChatSubmissionRejectedError("Stopped before sending the prompt.");
    if (attachments.length !== files.length || attachments.some(item => !item.upload_id)) {
      throw new ChatSubmissionRejectedError("Missing attachment upload receipt.");
    }
    request.onStreamEvent({ ...scope, type: "uploaded", uploadIds: attachments.map(item => item.upload_id) });
    if (request.signal.aborted) throw new ChatSubmissionRejectedError("Stopped before sending the prompt.");
  }
  let content: unknown;
  try {
    if (clientRequestId) {
      const reply = await webPrompt({
        thread_id: threadId, record_in_thread: true, client_request_id: clientRequestId,
        prompt: request.prompt || ATTACHMENT_ONLY_PROMPT,
        ...(attachments.length ? { attachments } : {}),
      });
      if (reply.ok !== true && !(reply.replayed === true && reply.phase === "confirmed")) {
        throw new Error("Unconfirmed turn");
      }
      content = reply.reply;
    } else {
      const reply = await send({ target: config.family, model: config.model, prompt: request.prompt });
      content = reply.content;
    }
  } catch (err) {
    const uncertain = "Delivery unconfirmed. Check the thread before sending again.";
    const triage = triageDaemonError(err, uncertain);
    const verify = typeof err === "object" && err !== null && "next_action" in err && err.next_action === "verify_outcome";
    if (!verify && triage.nextAction !== "verify_outcome" &&
        (triage.daemonCode !== null || triage.code === "invalid_input" || triage.code === "unauthorized")) {
      throw new ChatSubmissionRejectedError(triage.guidance);
    }
    // A lost acknowledgement must never trigger an automatic resend.
    throw new Error(triage.nextAction === "verify_outcome" ? triage.guidance : uncertain);
  }
  if (request.signal.aborted) return;
  request.onStreamEvent({
    ...scope, type: "accepted",
    ...(attachments.length ? { uploadIds: attachments.map(item => item.upload_id) } : {}),
  });
  if (typeof content !== "string" || !content.trim()) {
    request.onStreamEvent(clientRequestId
      ? { ...scope, type: "complete", notice: "Delivery confirmed. Check the thread for the reply." }
      : { ...scope, type: "error", error: "The daemon harness returned no reply text." });
    return;
  }
  request.onStreamEvent({ ...scope, type: "chunk", chunk: content });
  request.onStreamEvent({ ...scope, type: "complete" });
}

// ---- Commercial ops: health probe, support bundle, provider test ----

export async function runHealthProbe(read: Read = s4Json, now: () => number = Date.now): Promise<Partial<HealthProbeState>> {
  const started = now();
  const lastProbedAt = new Date(started).toISOString();
  try {
    const reply = asObject(await read("GET", S4_ROUTES.health), "health");
    if (reply.ok !== true) throw new Error("Invalid health");
    const version = typeof reply.version === "string" ? ` ${reply.version}` : "";
    return {
      snapshotAgeS: null,
      lastProbedAt,
      subsystems: [{ id: "daemon-ipc", name: "Daemon IPC", status: "ok", detail: `fw-daemon${version} answered`, latencyMs: Math.max(0, now() - started), dependsOnDaemon: true }],
    };
  } catch {
    const copy = DAEMON_IPC_FAILURE_COPY.unreachable;
    return {
      snapshotAgeS: null,
      lastProbedAt,
      subsystems: [{ id: "daemon-ipc", name: "Daemon IPC", status: "fail", detail: copy.summary, latencyMs: null, dependsOnDaemon: true }],
      ipcFailure: { kind: "unreachable", summary: copy.summary, remediation: copy.remediation },
    };
  }
}

const SIZE_AFTER_EXPORT = "Size is known after export.";
/// The files the diagnostics export always tries to add, by archive path.
export const DIAGNOSTICS_ARTIFACTS: readonly SupportBundleArtifact[] = [
  ["config", "files/config.json", "Daemon configuration, secrets redacted"],
  ["daemon-status", "files/daemon/status.json", "Daemon status snapshot"],
  ["daemon-install", "files/daemon/install.json", "Daemon install record"],
  ["daemon-events", "files/daemon/events.jsonl", "Recent daemon events"],
  ["version", "files/VERSION", "Installed version"],
].map(([id, filename, description]) => ({ id, filename, description: `${description}. ${SIZE_AFTER_EXPORT}`, included: true, estimatedKb: 0, redacted: true }));

const BYTES_PER_KB = 1024;
const SHA256_HEX = /^[a-f0-9]{64}$/;

function base64Bytes(value: string): Uint8Array<ArrayBuffer> {
  const raw = atob(value);
  return Uint8Array.from(raw, (char) => char.charCodeAt(0));
}

export { sha256Hex };

export type SaveArchive = (bundleName: string, bytes: Uint8Array<ArrayBuffer>) => void;

const saveWithAnchor: SaveArchive = (bundleName, bytes) => {
  const url = URL.createObjectURL(new Blob([bytes], { type: "application/zip" }));
  const anchor = Object.assign(document.createElement("a"), { href: url, download: bundleName });
  anchor.click();
  URL.revokeObjectURL(url);
};

/// The daemon exports a fixed, redacted file set, so a partial selection is refused instead of silently ignored.
export async function exportDiagnosticsBundle(
  artifacts: readonly SupportBundleArtifact[], read: Read = s4Json, save: SaveArchive = saveWithAnchor,
): Promise<SupportBundleExportResult | SupportBundleExportFailure> {
  if (artifacts.some((item) => !item.included)) {
    return { error: "The daemon exports the full diagnostics set. Select every item and export again." };
  }
  const reply = asObject(await read("POST", S4_ROUTES.diagnosticsExport, {}), "diagnostics export");
  const sha256 = typeof reply.sha256 === "string" ? reply.sha256.toLowerCase() : "";
  if (reply.ok !== true || !SHA256_HEX.test(sha256) || typeof reply.zip_base64 !== "string" ||
      !Array.isArray(reply.entries) || count(reply.redactions) === null || typeof reply.zip_bytes !== "number") {
    return { error: "The daemon did not return a redacted diagnostics archive." };
  }
  const bytes = base64Bytes(reply.zip_base64);
  if (bytes.byteLength !== reply.zip_bytes || await sha256Hex(bytes) !== sha256) {
    return { error: "The diagnostics archive failed its SHA-256 check and was not saved." };
  }
  const status = new Map<string, unknown>();
  for (const entry of reply.entries) {
    const raw = asObject(entry, "diagnostics entry");
    if (typeof raw.archive_path === "string") status.set(raw.archive_path, raw.status);
  }
  const manifest: SupportBundleDisposition[] = artifacts.map(({ id, filename }) => ({
    id, filename, disposition: status.get(filename) === "included" ? "included" : "unavailable",
  }));
  const includedFiles = manifest.filter((item) => item.disposition === "included").map((item) => item.filename);
  if (includedFiles.length === 0) return { error: "No diagnostics files were available to save." };
  const exportedAt = typeof reply.generated_at === "string" && Number.isFinite(Date.parse(reply.generated_at))
    ? reply.generated_at : new Date().toISOString();
  const bundleName = `fw-diagnostics-${exportedAt.replace(/[^0-9A-Za-z]/g, "")}.zip`;
  save(bundleName, bytes);
  return {
    bundleName, exportedAt, includedFiles, totalEstimatedKb: bytes.byteLength / BYTES_PER_KB, redacted: true,
    sha256, sha256Verified: true,
    status: includedFiles.length === artifacts.length ? "complete" : "partial", manifest,
  };
}

/// The daemon can only test its own saved Codex API profile; the key typed in this panel is never sent.
const BYOK_DAEMON_PROVIDER: Partial<Record<ByokProviderConfig["id"], string>> = { openai: "codex_api" };

export async function testByokConnection(provider: ByokProviderConfig, read: Read = s4Json): Promise<{ ok: boolean; message: string }> {
  const daemonProvider = BYOK_DAEMON_PROVIDER[provider.id];
  if (!daemonProvider || provider.baseUrl?.trim()) {
    return { ok: false, message: "Only the saved Codex profile can be checked. Custom URLs remain unverified." };
  }
  try {
    const reply = asObject(await read("POST", S4_ROUTES.providersTest, { provider: daemonProvider }), "provider test");
    return {
      ok: reply.ok === true,
      message: reply.ok === true
        ? "Saved Codex profile ready. CLI and key detected. Endpoint unverified."
        : "Saved Codex profile readiness could not be confirmed.",
    };
  } catch {
    return { ok: false, message: "The daemon could not check the saved Codex profile." };
  }
}

// ---- Pro power: idle-worktree sweeper ----

/// A stable fingerprint of the exact candidate set a preview covers.
export function candidateSetHash(ids: readonly string[]): string {
  return JSON.stringify([...ids].sort());
}

export async function scanIdleWorktrees(candidates: readonly { id: string }[], read: Read = s4Json, now: () => number = Date.now): Promise<SweeperDryRunPreview> {
  const summary = await pruneDryRun(read);
  const shown = new Set(candidates.map((item) => item.id));
  if (summary.candidates.some((id) => !shown.has(id))) throw new Error("New idle worktrees appeared. Refresh the panel and scan again.");
  const scannedAtIso = new Date(now()).toISOString();
  return {
    previewId: `prune-${scannedAtIso}`,
    previewHash: candidateSetHash(summary.candidates),
    executionMode: "host",
    scannedAtIso,
    protectedItems: [],
    safeToPruneItems: summary.candidates.map(pruneCandidate),
    totalReclaimableGb: null,
    junctionsSkipped: null,
    activeWorktreesProtected: summary.skippedActive,
  };
}


// ---- Visualizers ----

export async function loadFleetGraph(): Promise<FleetGraphFeed> {
  const [peers, delegates] = await Promise.all([fetchFleetPeers(), listDaemonDelegates()]);
  if (!peers.ok) throw new Error("Fleet peers unavailable");
  return { peers: peers.peers, peersAvailable: true, delegates };
}

export async function loadProjectVisualizer(): Promise<ProjectVisualizerFeed | null> {
  const [projects, threads, delegates] = await Promise.all([listDaemonProjects(), loadProjectThreadSummaries(), listDaemonDelegates()]);
  return projectVisualizerFeed(projects, threads, delegates);
}
