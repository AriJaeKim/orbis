import { describe, expect, it, vi } from "vitest";
import type { McpServerEntry } from "./components/agent-brain/agentBrainState";
import type { ByokProviderConfig } from "./components/commercial-ops/types";
import { ChatSubmissionRejectedError, type ChatSendRequest, type ChatStreamEvent } from "./components/live-chat/types";
import type { HarnessPromptResponse } from "./daemonApi";
import {
  applyAgentBrainDraft, candidateSetHash, DIAGNOSTICS_ARTIFACTS, exportDiagnosticsBundle, pruneIdleWorktrees,
  runHealthProbe, scanIdleWorktrees, sendLiveChatTurn, sha256Hex, testByokConnection,
} from "./panelS4Actions";
import { S4_ROUTES, type Json } from "./panelS4Feeds";

type Call = [method: string, route: string, body?: Json];
/// A fake daemon: each route answers from a queue (or a fixed reply) and every call is recorded.
function fakeDaemon(replies: Record<string, unknown[] | ((body?: Json) => unknown)>) {
  const calls: Call[] = [];
  const read = vi.fn(async (method: string, route: string, body?: Json) => {
    calls.push([method, route, body]);
    const reply = replies[route];
    if (typeof reply === "function") return reply(body) as Json;
    if (!reply?.length) throw new Error(`unexpected ${method} ${route}`);
    return reply.length > 1 ? reply.shift() as Json : reply[0] as Json;
  });
  return { read, calls };
}

const server = (id: string, overrides: Partial<McpServerEntry> = {}): McpServerEntry => ({
  id, name: id, category: "filesystem" as McpServerEntry["category"], transport: "stdio", endpoint: "npx", args: ["x"], tools: [],
  enabled: true, ...overrides,
});
const inventory = (...names: string[]) => ({ servers: names.map((name) => ({ target: "claude", name })) });

describe("applyAgentBrainDraft", () => {
  it("adds only new stdio servers and reports statuses from the re-read inventory", async () => {
    const { read, calls } = fakeDaemon({
      [S4_ROUTES.mcp]: [inventory("old"), inventory("old", "new")],
      [S4_ROUTES.mcpServers]: (body) => ({ ok: true, name: body?.name }),
    });
    const servers = [server("old"), server("new"), server("web", { transport: "http" })];
    expect(await applyAgentBrainDraft({ section: "mcp", servers }, read)).toEqual({ ok: true, mcpStatuses: { old: "standby", new: "standby" } });
    const posts = calls.filter(([method]) => method === "POST");
    expect(posts).toHaveLength(1);
    expect(posts[0][2]).toMatchObject({ name: "new", env: {} });
  });

  it("fails closed when the daemon does not confirm the add or is unreachable", async () => {
    const bad = fakeDaemon({ [S4_ROUTES.mcp]: [inventory()], [S4_ROUTES.mcpServers]: () => ({ ok: true, name: "other" }) });
    expect(await applyAgentBrainDraft({ section: "mcp", servers: [server("new")] }, bad.read)).toEqual({ ok: false });
    const down = fakeDaemon({});
    expect(await applyAgentBrainDraft({ section: "mcp", servers: [] }, down.read)).toEqual({ ok: false });
    expect(await applyAgentBrainDraft({ section: "skills", decisions: [] }, down.read)).toEqual({ ok: false });
    expect(down.read).toHaveBeenCalledTimes(1);
  });
});

describe("sendLiveChatTurn", () => {
  const request = (overrides: Partial<ChatSendRequest> = {}) => {
    const events: ChatStreamEvent[] = [];
    const base: ChatSendRequest = {
      threadId: "t", runId: "r", messageId: "m", prompt: "hi",
      config: { family: "claude", model: "small", effort: "medium", autoDelegate: false, clarify: false, saveToBacklog: false } as unknown as ChatSendRequest["config"],
      attachments: [], signal: new AbortController().signal, onStreamEvent: (event) => events.push(event), ...overrides,
    };
    return { base, events };
  };
  const reply = (content: unknown) => ({ content } as unknown as HarnessPromptResponse);

  it("sends the family as the harness target and streams the reply as one chunk", async () => {
    const { base, events } = request();
    const send = vi.fn(async () => reply("hello"));
    await sendLiveChatTurn(base, send);
    expect(send).toHaveBeenCalledWith({ target: "claude", model: "small", prompt: "hi" });
    expect(events.map((event) => event.type)).toEqual(["accepted", "chunk", "complete"]);
  });

  it("rejects auto routing, attachments and daemon errors before accepting", async () => {
    const send = vi.fn(async () => reply("x"));
    const auto = request({ config: { ...request().base.config, family: "auto" } as ChatSendRequest["config"] });
    await expect(sendLiveChatTurn(auto.base, send)).rejects.toBeInstanceOf(ChatSubmissionRejectedError);
    const files = request({ attachments: [{}] as unknown as ChatSendRequest["attachments"] });
    await expect(sendLiveChatTurn(files.base, send)).rejects.toBeInstanceOf(ChatSubmissionRejectedError);
    expect(send).not.toHaveBeenCalled();
    const failing = request();
    await expect(sendLiveChatTurn(failing.base, async () => { throw new Error("unknown harness target"); }))
      .rejects.toThrow("unknown harness target");
    expect(failing.events).toEqual([]);
  });

  it("emits nothing after an abort and an error for a reply without text", async () => {
    const controller = new AbortController();
    const aborted = request({ signal: controller.signal });
    await sendLiveChatTurn(aborted.base, async () => { controller.abort(); return reply("late"); });
    expect(aborted.events).toEqual([]);
    const empty = request();
    await sendLiveChatTurn(empty.base, async () => reply(null));
    expect(empty.events.map((event) => event.type)).toEqual(["accepted", "error"]);
  });
});

describe("runHealthProbe", () => {
  it("reports daemon IPC ok with the measured latency, or an unreachable failure", async () => {
    const clock = vi.fn().mockReturnValueOnce(1_000).mockReturnValueOnce(1_042);
    const ok = await runHealthProbe(fakeDaemon({ [S4_ROUTES.health]: [{ ok: true, version: "1.2.3" }] }).read, clock);
    expect(ok.subsystems?.[0]).toMatchObject({ id: "daemon-ipc", status: "ok", latencyMs: 42 });
    expect(ok.ipcFailure).toBeUndefined();
    expect(ok.snapshotAgeS).toBeNull();
    const down = await runHealthProbe(fakeDaemon({ [S4_ROUTES.health]: [{ ok: false }] }).read, () => 0);
    expect(down.subsystems?.[0].status).toBe("fail");
    expect(down.ipcFailure?.kind).toBe("unreachable");
  });
});

describe("exportDiagnosticsBundle", () => {
  const zip = Uint8Array.from([80, 75, 3, 4, 1, 2, 3]);
  const base64 = btoa(String.fromCharCode(...zip));
  const exportReply = async (overrides: Json = {}) => ({
    ok: true, sha256: await sha256Hex(zip), zip_base64: base64, zip_bytes: zip.byteLength, redactions: [],
    generated_at: "2026-12-15T12:00:00Z",
    entries: [{ archive_path: "files/config.json", status: "included" }, { archive_path: "files/VERSION", status: "missing" }],
    ...overrides,
  });

  it("saves a verified archive and marks files the daemon could not add as unavailable", async () => {
    const save = vi.fn();
    const result = await exportDiagnosticsBundle(DIAGNOSTICS_ARTIFACTS, fakeDaemon({ [S4_ROUTES.diagnosticsExport]: [await exportReply()] }).read, save);
    expect(result).toMatchObject({ bundleName: "fw-diagnostics-20261215T120000Z.zip", sha256Verified: true, status: "partial", includedFiles: ["files/config.json"] });
    expect(save).toHaveBeenCalledWith("fw-diagnostics-20261215T120000Z.zip", zip);
  });

  it("refuses a partial selection and never saves an archive that fails its checks", async () => {
    const save = vi.fn();
    const partial = DIAGNOSTICS_ARTIFACTS.map((item, i) => ({ ...item, included: i > 0 }));
    expect(await exportDiagnosticsBundle(partial, fakeDaemon({}).read, save)).toHaveProperty("error");
    const tampered = await exportReply({ sha256: "0".repeat(64) });
    expect(await exportDiagnosticsBundle(DIAGNOSTICS_ARTIFACTS, fakeDaemon({ [S4_ROUTES.diagnosticsExport]: [tampered] }).read, save)).toHaveProperty("error");
    const truncated = await exportReply({ zip_bytes: zip.byteLength + 1 });
    expect(await exportDiagnosticsBundle(DIAGNOSTICS_ARTIFACTS, fakeDaemon({ [S4_ROUTES.diagnosticsExport]: [truncated] }).read, save)).toHaveProperty("error");
    expect(await exportDiagnosticsBundle(DIAGNOSTICS_ARTIFACTS, fakeDaemon({ [S4_ROUTES.diagnosticsExport]: [{ ok: true }] }).read, save)).toHaveProperty("error");
    expect(save).not.toHaveBeenCalled();
  });
});

describe("testByokConnection", () => {
  const provider = (id: string) => ({ id } as ByokProviderConfig);

  it("tests only the daemon's Codex API profile for OpenAI", async () => {
    const { read, calls } = fakeDaemon({ [S4_ROUTES.providersTest]: [{ ok: true, message: "reachable" }] });
    expect(await testByokConnection(provider("openai"), read)).toEqual({ ok: true, message: "Daemon Codex API profile: reachable" });
    expect(calls[0][2]).toEqual({ provider: "codex_api" });
    expect((await testByokConnection(provider("anthropic"), read)).ok).toBe(false);
    expect(await testByokConnection(provider("openai"), fakeDaemon({}).read)).toMatchObject({ ok: false });
  });
});

describe("idle worktree sweeper", () => {
  const dryRun = (candidates: string[], extra: Json = {}) => ({
    last_run_ms: 0, removed_count: 0, skipped_active: 1, skipped_dirty: 1, skipped_unpushed: 0, skipped_unknown: 0,
    dry_run: true, candidates, ...extra,
  });
  const approved = { previewId: "p", previewHash: candidateSetHash(["a", "b"]), safeItemIds: ["b", "a"] };

  it("previews the daemon's dry run and refuses worktrees the panel never showed", async () => {
    const { read, calls } = fakeDaemon({ [S4_ROUTES.worktreesPrune]: [dryRun(["b", "a"])] });
    const preview = await scanIdleWorktrees([{ id: "a" }, { id: "b" }], read, () => 0);
    expect(preview).toMatchObject({ previewHash: "a\nb", activeWorktreesProtected: 1, totalReclaimableGb: null });
    expect(calls[0][2]).toEqual({ dry_run: true });
    await expect(scanIdleWorktrees([{ id: "a" }], read, () => 0)).rejects.toThrow(/New idle worktrees/);
  });

  it("prunes only when the fresh dry run and the result match the approved set", async () => {
    const { read, calls } = fakeDaemon({ [S4_ROUTES.worktreesPrune]: (body) => (body?.dry_run === false
      ? dryRun(["a", "b"], { dry_run: false, removed_count: 2 })
      : dryRun(calls.some(([, , b]) => b?.dry_run === false) ? [] : ["a", "b"])) });
    const { outcome, nextTelemetry } = await pruneIdleWorktrees(approved, read, () => 0);
    expect(outcome).toMatchObject({ prunedCount: 2, prunedIds: ["a", "b"], junctionGuardPassed: true, protectedPreservedCount: 2 });
    expect(nextTelemetry.candidates).toEqual([]);
    expect(calls.map(([, , body]) => body?.dry_run)).toEqual([true, false, true]);
  });

  it("does not prune when the set changed, and rejects a result that removed something else", async () => {
    const changed = fakeDaemon({ [S4_ROUTES.worktreesPrune]: [dryRun(["a", "b", "c"])] });
    await expect(pruneIdleWorktrees(approved, changed.read)).rejects.toThrow(/changed/);
    expect(changed.calls).toHaveLength(1);
    await expect(pruneIdleWorktrees({ ...approved, previewHash: "stale" }, fakeDaemon({ [S4_ROUTES.worktreesPrune]: [dryRun(["a", "b"])] }).read))
      .rejects.toThrow(/changed/);
    const wrong = fakeDaemon({ [S4_ROUTES.worktreesPrune]: (body) => (body?.dry_run === false
      ? dryRun(["a"], { dry_run: false, removed_count: 1 }) : dryRun(["a", "b"])) });
    await expect(pruneIdleWorktrees(approved, wrong.read)).rejects.toThrow(/does not match/);
  });
});
