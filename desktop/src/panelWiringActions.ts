import type { AgentBrainApplyResult } from "./components/agent-brain/AgentBrainPanel";
import { createDefaultAgentBrainState, WORKSPACE_MODES, type AgentFileEntry } from "./components/agent-brain/agentBrainState";
import type { AgentFileBaselines, AgentFileConflict } from "./components/agent-brain/agentFileSettings";
import type { ConnectorConfig } from "./components/connectors/connectorsModel";
import type { ProSafetyConfig } from "./components/operator-controls/proSafetyState";
import type { HostSweeperPruneRequest } from "./components/pro-power/ProPowerPanel";
import type { StorageSweeperTelemetry, SweeperPruneOutcome } from "./components/pro-power/types";
import type { ConnectProviderId, ConnectProviderObservation, ConnectProviderStatus } from "./components/provider-connect/providerConnectPanelModel";
import type { GuardPreviewEvaluator, GuardPreviewExampleResult, GuardPreviewRequest } from "./components/rule-builder/guardPreviewTypes";
import type { NormalizedRuleDraft } from "./components/rule-builder/ruleBuilderModel";
import { candidateSetHash, sha256Hex } from "./panelS4Actions";
import { asObject, pruneDryRun, s4Json, S4_ROUTES, sweeperTelemetry, type Json } from "./panelS4Feeds";

/// Host write handlers for the remaining wired panels. Like the S4 handlers, each one reports success only when
/// the daemon's reply proves it, and throws or returns a failed result otherwise.

type Read = typeof s4Json;

/// Routes the daemon serves today, beyond the generated v1 client.
export const WIRING_ROUTES = {
  memoryFile: (slot: string) => `/v1/memory-files/${slot}`,
  worktree: (id: string) => `/v1/worktrees/${id}`,
  hooksSafety: "/v1/hooks/safety",
  guardPreview: "/v1/hooks/guard-preview",
  guardRules: "/v1/hooks/guard-rules",
  connectorTest: (id: string) => `/v1/connectors/${id}/test`,
} as const;

// ---- Agent brain: agent files as global agent memory slots ----

const MEMORY_ID = /^[a-z0-9][a-z0-9_-]{0,63}$/;
const RESERVED_MEMORY_IDS = new Set(["shared", "global", "agents", "projects", "locks", "backups", "con", "prn", "aux", "nul"]);
const MAX_MEMORY_FILE_BYTES = 32 * 1024;

/// The daemon's `global__agent__<id>` slot, or null when the id cannot name one.
export function agentMemorySlot(id: string): string | null {
  if (!MEMORY_ID.test(id) || id.includes("__") || RESERVED_MEMORY_IDS.has(id) || /^(com|lpt)[0-9]$/.test(id)) return null;
  return `global__agent__${id}`;
}

const oneLine = (value: string) => value.replace(/[\r\n]+/g, " ").trim();

/// The memory file written for one agent: front matter the harness can read, then the instructions.
export function renderAgentFile(agent: AgentFileEntry): string {
  return [
    "---",
    `name: ${oneLine(agent.name)}`,
    `role: ${oneLine(agent.role)}`,
    `model: ${oneLine(agent.modelPin)}`,
    `workspace: ${oneLine(agent.workspaceMode)}`,
    `source: ${oneLine(agent.filePath)}`,
    "---",
    "",
    agent.instructions.trim(),
    "",
  ].join("\n");
}

const utf8 = (value: string) => new TextEncoder().encode(value);

const AGENT_FILE = /^---\nname: (.*)\nrole: (.*)\nmodel: (.*)\nworkspace: (.*)\nsource: (.*)\n---\n\n([\s\S]*)$/;

/// Shows live memory in the draft's fields. Text this panel did not write is kept whole as the instructions.
function parseAgentFile(draft: AgentFileEntry, content: string): AgentFileEntry {
  const [, name, role, modelPin, workspace, filePath, instructions] = AGENT_FILE.exec(content) ?? [];
  const mode = WORKSPACE_MODES.find(({ id }) => id === workspace);
  return mode ? { ...draft, name, role, modelPin, workspaceMode: mode.id, filePath, instructions: instructions.trim() }
    : { ...draft, instructions: content.trim() };
}

/// Reads every agent's slot, whose hash guards the later save. Live memory replaces an untouched sample. Any other
/// draft that differs may hold unsaved edits, so it is kept and reported as a conflict.
export async function loadAgentFiles(files: readonly AgentFileEntry[], read: Read = s4Json) {
  const samples = new Set(createDefaultAgentBrainState().agentFiles.map(renderAgentFile));
  const baselines: AgentFileBaselines = new Map();
  const conflicts: AgentFileConflict[] = [];
  const loaded = await Promise.all(files.map(async (draft) => {
    const slot = agentMemorySlot(draft.id);
    if (!slot) return draft;
    const live = asObject(asObject(await read("GET", WIRING_ROUTES.memoryFile(slot)), "memory file").memory_file, "memory file");
    if (live.slot_key !== slot || typeof live.exists !== "boolean") throw new Error("Invalid memory file");
    if (!live.exists) {
      baselines.set(draft.id, { sha256: null, rendered: null });
      return draft;
    }
    if (typeof live.content !== "string" || typeof live.sha256 !== "string") throw new Error("Invalid memory file");
    const file = parseAgentFile(draft, live.content);
    const rendered = renderAgentFile(file);
    baselines.set(draft.id, { sha256: live.sha256, rendered });
    const local = renderAgentFile(draft);
    if (local === rendered || samples.has(local)) return file;
    conflicts.push({ host: file, content: live.content });
    return draft;
  }));
  return { files: loaded, baselines, conflicts };
}

/// Saves each edited, enabled agent against the hash read when the panel loaded, so a concurrent edit is reported
/// and never overwritten. An agent without a baseline may only create its slot. Successful saves update `baselines`.
/// Disabled agents are left as they are: the daemon has no delete route for memory files.
export async function applyAgentFiles(
  files: readonly AgentFileEntry[], baselines: AgentFileBaselines, read: Read = s4Json,
): Promise<AgentBrainApplyResult> {
  const conflicts: string[] = [];
  try {
    for (const agent of files.filter((entry) => entry.enabled)) {
      const slot = agentMemorySlot(agent.id);
      const content = renderAgentFile(agent);
      const bytes = utf8(content);
      if (!slot || bytes.byteLength > MAX_MEMORY_FILE_BYTES) return { ok: false };
      const { sha256, rendered } = baselines.get(agent.id) ?? { sha256: null, rendered: null };
      if (rendered === content) continue;
      const body: Json = sha256 === null ? { content, create_only: true } : { content, expected_sha256: sha256 };
      let reply: Json;
      try {
        reply = asObject(await read("PUT", WIRING_ROUTES.memoryFile(slot), body), "memory file save");
      } catch (error) {
        if ((error as { http_status?: number } | null)?.http_status !== 409) throw error;
        conflicts.push(agent.name);
        continue;
      }
      const saved = asObject(reply.memory_file, "memory file save");
      const savedSha = await sha256Hex(bytes);
      if (reply.ok !== true || saved.slot_key !== slot || saved.sha256 !== savedSha) return { ok: false };
      baselines.set(agent.id, { sha256: savedSha, rendered: content });
    }
  } catch {
    return { ok: false };
  }
  return conflicts.length === 0 ? { ok: true } : {
    ok: false,
    message: `Not saved, because the host has a different file: ${conflicts.join(", ")}. `
      + "Your draft is kept; reopen the panel to choose a version.",
  };
}

// ---- Provider connect: the daemon's provider readiness check ----

const DAEMON_PROVIDERS: ReadonlySet<ConnectProviderId> = new Set(["claude", "codex", "codex_api", "gemini", "bonsai", "ollama"]);
const PROVIDER_STATUS: Readonly<Record<string, ConnectProviderStatus>> = {
  connected: "connected",
  auth_required: "needs_sign_in",
  not_installed: "offline",
};

/// Runs `POST /v1/providers/test`. A status the daemon does not report as one of the known values stays unknown.
export async function testProviderConnection(
  providerId: ConnectProviderId, read: Read = s4Json, now: () => number = Date.now,
): Promise<ConnectProviderObservation> {
  if (!DAEMON_PROVIDERS.has(providerId)) throw new Error("The daemon cannot check this provider.");
  const reply = asObject(await read("POST", S4_ROUTES.providersTest, { provider: providerId }), "provider test");
  if (reply.provider !== providerId || typeof reply.ok !== "boolean") throw new Error("Invalid provider test");
  const status = typeof reply.status === "string" ? PROVIDER_STATUS[reply.status] ?? "unknown" : "unknown";
  return { status: reply.ok || status !== "connected" ? status : "unknown", checkedAt: new Date(now()).toISOString() };
}

// ---- Pro power: prune only the approved idle worktrees ----

const WORKTREE_ID = /^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$/;

/// Rescans, requires the idle set to match the approved preview exactly, then removes each approved worktree
/// without force, so the daemon still refuses a dirty one. Nothing outside the approved IDs is touched.
///
/// Right before each `DELETE` it runs one more dry run and stops, deleting nothing further, unless that fresh scan
/// still lists the worktree as an idle prune candidate. This single check narrows the gap between the check and the
/// removal to one request but cannot close it, so the daemon's non-force removal stays the last guard against a
/// worktree that became dirty or active in between.
export async function pruneApprovedWorktrees(
  request: HostSweeperPruneRequest, read: Read = s4Json, now: () => number = Date.now,
): Promise<{ nextTelemetry: StorageSweeperTelemetry; outcome: SweeperPruneOutcome }> {
  const ids = [...new Set(request.safeItemIds)];
  if (ids.length === 0) throw new Error("Select at least one idle worktree to prune.");
  if (ids.some((id) => !WORKTREE_ID.test(id))) throw new Error("A selected worktree cannot be removed individually. Scan again.");
  const fresh = await pruneDryRun(read);
  const idle = new Set(fresh.candidates);
  if (candidateSetHash(fresh.candidates) !== request.previewHash || ids.some((id) => !idle.has(id))) {
    throw new Error("The idle worktrees changed since the scan. Scan again before pruning.");
  }
  const prunedIds: string[] = [];
  for (const id of ids) {
    const recheck = await pruneDryRun(read);
    if (!recheck.candidates.includes(id)) {
      throw new Error(`Removed ${prunedIds.length} of ${ids.length} worktrees. ${id} is no longer idle and clean, so it was kept. Scan again.`);
    }
    const reply = asObject(await read("DELETE", WIRING_ROUTES.worktree(id)), "worktree removal");
    const removal = asObject(reply.worktree, "worktree removal");
    if (removal.id !== id || removal.removed !== true) {
      throw new Error(`Removed ${prunedIds.length} of ${ids.length} worktrees. The daemon did not remove ${id}.`);
    }
    prunedIds.push(id);
  }
  const after = await pruneDryRun(read);
  const nowMs = now();
  return {
    nextTelemetry: sweeperTelemetry(after, nowMs),
    outcome: {
      executionMode: "host",
      previewId: request.previewId,
      previewHash: request.previewHash,
      prunedAtIso: new Date(nowMs).toISOString(),
      prunedIds,
      prunedCount: prunedIds.length,
      reclaimedGb: null,
      protectedPreservedCount: after.skippedActive,
      // The daemon refuses a reparse point or a path outside the worktree root before it removes anything.
      junctionGuardPassed: true,
    },
  };
}

// ---- Pro safety hooks: master switch and per-item switches ----

/// `POST /v1/hooks/safety` with `{master_disable_hooks, enabled_by_id}`; the reply echoes the effective values.
export async function authorizeSafetyChange(draft: ProSafetyConfig, read: Read = s4Json): Promise<ProSafetyConfig | null> {
  const reply = asObject(await read("POST", WIRING_ROUTES.hooksSafety, {
    master_disable_hooks: draft.masterDisableHooks,
    enabled_by_id: { ...draft.enabledById },
  }), "safety change");
  const enabled = reply.enabled_by_id;
  if (reply.ok !== true || typeof reply.master_disable_hooks !== "boolean" || typeof enabled !== "object" || enabled === null) return null;
  return { masterDisableHooks: reply.master_disable_hooks, enabledById: { ...(enabled as Record<string, boolean>) } };
}

// ---- Rule builder: guard preview and approval ----

const DECISIONS = new Set(["allow", "block", "warn", "require_approval"]);

function previewResult(value: unknown): GuardPreviewExampleResult {
  const raw = asObject(value, "guard preview result");
  if (typeof raw.exampleId !== "string" || !DECISIONS.has(String(raw.currentDecision)) ||
      !DECISIONS.has(String(raw.draftDecision)) || typeof raw.changed !== "boolean") {
    throw new Error("Invalid guard preview result");
  }
  return raw as unknown as GuardPreviewExampleResult;
}

/// Read-only evaluation by the daemon's guard runtime. The request body is the `GuardPreviewRequest` itself.
export function daemonGuardPreview(read: Read = s4Json): GuardPreviewEvaluator {
  return {
    evaluate: async (request: GuardPreviewRequest) => {
      const reply = asObject(await read("POST", WIRING_ROUTES.guardPreview, { ...request } as unknown as Json), "guard preview");
      if (!Array.isArray(reply.results)) throw new Error("Invalid guard preview");
      return { results: reply.results.map(previewResult) };
    },
  };
}

/// Adds one approved rule. The daemon must echo the rule id it saved.
export async function approveGuardRule(draft: NormalizedRuleDraft, read: Read = s4Json): Promise<void> {
  const reply = asObject(await read("POST", WIRING_ROUTES.guardRules, { draft: { ...draft } }), "guard rule");
  if (reply.ok !== true || reply.id !== draft.id) throw new Error("The daemon did not save the rule.");
}

// ---- Connectors: daemon connector check ----

/// The daemon checks only the saved connector config and whether its credential env var is set. It makes no
/// network call to the connector, so the result never claims the connector was reached.

export async function testConnector(connector: ConnectorConfig, read: Read = s4Json): Promise<{ ok: boolean; message: string }> {
  if (!WORKTREE_ID.test(connector.id)) return { ok: false, message: "This connector cannot be tested by the host." };
  try {
    const reply = asObject(await read("POST", WIRING_ROUTES.connectorTest(connector.id), {}), "connector test");
    return reply.ok === true
      ? { ok: true, message: "Daemon verified connector config and credential env." }
      : { ok: false, message: "Daemon could not verify connector config and credential env." };
  } catch {
    return { ok: false, message: "The daemon could not test this connector." };
  }
}
