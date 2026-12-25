import { describe, expect, it, vi } from "vitest";
import { V1_ROUTES } from "./generated/v1-client";
import {
  agentBrainReducer, createDefaultAgentBrainState, loadHostAgentBrainState, validateMcpDraft, type McpServerEntry,
} from "./components/agent-brain/agentBrainState";
import { deriveMcpServerId, mcpApplyCaveat } from "./components/agent-brain/mcpServerKey";
import { isValidHostSweeperPreview } from "./components/pro-power/proPowerState";
import type { ByokProviderConfig } from "./components/commercial-ops/types";
import { ChatSubmissionRejectedError, type ChatSendRequest, type ChatStreamEvent } from "./components/live-chat/types";
import type { HarnessPromptResponse } from "./daemonApi";
import {
  applyAgentBrainDraft, candidateSetHash, DIAGNOSTICS_ARTIFACTS, exportDiagnosticsBundle,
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
const inventory = (...names: string[]) => ({
  servers: names.flatMap((name) => ["claude", "codex"].map((target) => ({ target, name, transport: "stdio" }))),
  errors: [],
});

describe("applyAgentBrainDraft", () => {
  it("leaves demo entries and saved drafts out of an untouched apply", async () => {
    const samples = createDefaultAgentBrainState().mcpServers;
    expect(loadHostAgentBrainState(null).mcpServers).toEqual([]);
    const saved = { version: 1, mcpServers: [...samples, server("saved", { category: "custom" })] };
    const restored = loadHostAgentBrainState({ getItem: () => JSON.stringify(saved), setItem: vi.fn() });
    expect(restored.mcpServers.map(({ id, enabled }) => [id, enabled])).toEqual([["saved", false]]);
    const { read, calls } = fakeDaemon({ [S4_ROUTES.mcp]: [inventory()] });
    await applyAgentBrainDraft({ section: "mcp", servers: [...samples, ...restored.mcpServers] }, read);
    expect(calls.every(([method]) => method === "GET")).toBe(true);
  });

  it("does not upsert when a target is unreadable or already holds a partial configuration", async () => {
    for (const before of [
      { servers: [], errors: [{ target: "codex", code: "invalid_provider_config" }] },
      { servers: [{ target: "claude", name: "new", transport: "remote" }], errors: [] },
    ]) {
      const { read, calls } = fakeDaemon({ [S4_ROUTES.mcp]: [before] });
      expect(await applyAgentBrainDraft({ section: "mcp", servers: [server("new")] }, read))
        .toEqual({ ok: true, mcpStatuses: {} });
      expect(calls.every(([method]) => method === "GET")).toBe(true);
    }
  });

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

  it("derives MCP server keys from server.name instead of synthetic mcp-N IDs and surfaces unsupported fields", async () => {
    const base = createDefaultAgentBrainState();
    const added = agentBrainReducer(base, {
      type: "add_mcp_server",
      server: {
        name: "Staging Diagnostics MCP",
        category: "custom",
        transport: "stdio",
        endpoint: "npx",
        args: ["-y", "staging-diag"],
        credentialRef: "staging/mcp",
        tools: ["diag_status"],
        enabled: true,
      },
    });
    const created = added.mcpServers[added.mcpServers.length - 1];
    expect(created.id).toBe("staging-diagnostics-mcp");

    const duplicate = agentBrainReducer(added, {
      type: "add_mcp_server",
      server: { ...created, name: "Staging Diagnostics MCP" },
    });
    expect(duplicate.mcpServers[duplicate.mcpServers.length - 1].id).toBe("staging-diagnostics-mcp-2");

    // Legacy drafts with synthetic mcp-N IDs also resolve to their validated name on Apply.
    const legacy = server("mcp-5", { name: "Legacy Probe MCP" });
    const { read, calls } = fakeDaemon({
      [S4_ROUTES.mcp]: [inventory(), inventory("staging-diagnostics-mcp", "legacy-probe-mcp")],
      [S4_ROUTES.mcpServers]: (body) => ({ ok: true, name: body?.name }),
    });
    const result = await applyAgentBrainDraft({ section: "mcp", servers: [created, legacy] }, read);
    expect(result).toEqual({ ok: true, mcpStatuses: { "staging-diagnostics-mcp": "standby", "mcp-5": "standby" } });
    const postNames = calls.filter(([method]) => method === "POST").map(([, , body]) => body?.name);
    expect(postNames).toEqual(["staging-diagnostics-mcp", "legacy-probe-mcp"]);

    const caveat = mcpApplyCaveat(
      [created, server("web", { transport: "http" }), server("existing", { enabled: false })],
      { "staging-diagnostics-mcp": "standby" },
    );
    expect(caveat).toContain("HTTP MCP servers stay local drafts");
    expect(caveat).toContain("Disabling previously registered MCP servers");
    expect(caveat).toContain("Credential references and tool lists stay local");
  });

  it("reserves sample MCP IDs, skips synthetic mcp-N candidates, and rejects un-slugifiable names", () => {
    expect(deriveMcpServerId("mcp-local-gpu", [], () => "mcp-99")).toBe("mcp-local-gpu-2");
    expect(deriveMcpServerId("mcp-5", [], () => "mcp-99")).toBe("mcp-5-2");
    expect(deriveMcpServerId("mcp", ["mcp"], () => "mcp-99")).toBe("mcp-s2");

    for (const badName of ["日本語", "!!!", "🚀✨"]) {
      const draft: Omit<McpServerEntry, "id"> = {
        name: badName,
        category: "custom",
        transport: "stdio",
        endpoint: "npx",
        args: ["-y", "probe"],
        tools: [],
        enabled: true,
      };
      expect(validateMcpDraft(draft)).toContain("ASCII");
      const base = createDefaultAgentBrainState();
      expect(agentBrainReducer(base, { type: "add_mcp_server", server: draft })).toBe(base);
    }
  });

  it("fails closed when the daemon does not confirm the add or is unreachable", async () => {
    const bad = fakeDaemon({ [S4_ROUTES.mcp]: [inventory()], [S4_ROUTES.mcpServers]: () => ({ ok: true, name: "other" }) });
    expect(await applyAgentBrainDraft({ section: "mcp", servers: [server("new")] }, bad.read)).toEqual({ ok: false });
    const down = fakeDaemon({});
    expect(await applyAgentBrainDraft({ section: "mcp", servers: [] }, down.read)).toEqual({ ok: false });
    expect(await applyAgentBrainDraft({ section: "skills", skills: [] }, down.read)).toEqual({ ok: false });
    expect(down.read).toHaveBeenLastCalledWith("PUT", V1_ROUTES.putSkills, { skills: [] });
    expect(down.read).toHaveBeenCalledTimes(2);
  });
});

describe("sendLiveChatTurn", () => {
  const request = (overrides: Partial<ChatSendRequest> = {}) => {
    const events: ChatStreamEvent[] = [];
    const base: ChatSendRequest = {
      threadId: "t", runId: "r", messageId: "m", prompt: "hi",
      config: { family: "claude", model: "small", effort: "auto", autoDelegate: "auto", clarify: "off", saveToBacklog: false },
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

  it("records text-only turns without uploading and accepts confirmed replays with no generated text", async () => {
    const { base, events } = request({ clientRequestId: "stable" });
    const web = vi.fn(async () => ({ replayed: true, phase: "confirmed" }));
    const upload = vi.fn();
    await sendLiveChatTurn(base, vi.fn(), web, upload);
    expect(web).toHaveBeenCalledExactlyOnceWith({
      thread_id: "t", record_in_thread: true, prompt: "hi", client_request_id: "stable",
    });
    expect(upload).not.toHaveBeenCalled();
    expect(events.map(event => event.type)).toEqual(["accepted", "complete"]);
    expect(events[1]).toMatchObject({ notice: expect.stringMatching(/check the thread/i) });
  });

  it("publishes upload IDs before waiting on generation without marking the prompt accepted", async () => {
    const { base, events } = request({
      clientRequestId: "photo", files: [{} as File],
      attachments: [{ id: "a", filename: "preview.png", sizeBytes: 5 }],
    });
    const web = vi.fn(async () => {
      expect(events).toEqual([{ type: "uploaded", threadId: "t", runId: "r", messageId: "m",
        uploadIds: ["att-preview.png"] }]);
      return { ok: true, reply: "Done" };
    });
    await sendLiveChatTurn(base, vi.fn(), web, async () => [{ upload_id: "att-preview.png" }]);
    expect(web).toHaveBeenCalledOnce();
    expect(events.map(event => event.type)).toEqual(["uploaded", "accepted", "chunk", "complete"]);
  });

  it("does not accept pending receipts or dispatch to a missing thread", async () => {
    const { base, events } = request({ clientRequestId: "stable" });
    const web = vi.fn(async () => ({ replayed: true, phase: "submitted" }));
    await expect(sendLiveChatTurn(base, vi.fn(), web)).rejects.toThrow(/check the thread/i);
    await expect(sendLiveChatTurn({ ...base, threadId: "" }, vi.fn(), web))
      .rejects.toBeInstanceOf(ChatSubmissionRejectedError);
    expect(events).toEqual([]);
    expect(web).toHaveBeenCalledTimes(1);
  });

  it("rejects standalone auto routing, missing files and confirmed refusals before accepting", async () => {
    const send = vi.fn(async () => reply("x"));
    const auto = request({ config: { ...request().base.config, family: "auto" } as ChatSendRequest["config"] });
    await expect(sendLiveChatTurn(auto.base, send)).rejects.toBeInstanceOf(ChatSubmissionRejectedError);
    const files = request({ attachments: [{}] as unknown as ChatSendRequest["attachments"] });
    await expect(sendLiveChatTurn(files.base, send)).rejects.toBeInstanceOf(ChatSubmissionRejectedError);
    expect(send).not.toHaveBeenCalled();
    const failing = request();
    await expect(sendLiveChatTurn(failing.base, async () => { throw { code: "http_error", daemon_code: "invalid_request", next_action: "configure" }; }))
      .rejects.toBeInstanceOf(ChatSubmissionRejectedError);
    expect(failing.events).toEqual([]);
  });

  it("keeps delivery unknown after transport errors and timeouts", async () => {
    for (const error of [
      { code: "unreachable", next_action: "verify_outcome" },
      { code: "http_error", daemon_code: "upstream_timeout" },
      { code: "invalid_input", next_action: "verify_outcome" },
      new Error("lost reply"),
    ]) {
      const { base, events } = request();
      const outcome = sendLiveChatTurn(base, async () => { throw error; });
      await expect(outcome).rejects.not.toBeInstanceOf(ChatSubmissionRejectedError);
      await expect(outcome).rejects.toThrow(/check the thread/i);
      expect(events).toEqual([]);
    }
  });

  it("rejects unsupported composer options before dispatch", async () => {
    const send = vi.fn(async () => reply("x"));
    for (const patch of [{ effort: "high" }, { autoDelegate: 2 }, { clarify: "deep" }, { saveToBacklog: true }] as const) {
      const { base } = request();
      await expect(sendLiveChatTurn({ ...base, config: { ...base.config, ...patch } }, send))
        .rejects.toBeInstanceOf(ChatSubmissionRejectedError);
    }
    expect(send).not.toHaveBeenCalled();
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
    ok: true, sha256: await sha256Hex(zip), zip_base64: base64, zip_bytes: zip.byteLength, redactions: 2,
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

  it("requires a nonnegative integer redaction count", async () => {
    const save = vi.fn();
    for (const redactions of [[], -1, 0.5, "0", undefined, 0]) {
      const { read } = fakeDaemon({ [S4_ROUTES.diagnosticsExport]: [await exportReply({ redactions })] });
      await exportDiagnosticsBundle(DIAGNOSTICS_ARTIFACTS, read, save);
    }
    expect(save).toHaveBeenCalledTimes(1);
  });

  it("refuses a partial selection and never saves an archive that fails its checks", async () => {
    const save = vi.fn();
    const partial = DIAGNOSTICS_ARTIFACTS.map((item, i) => ({ ...item, included: i > 0 }));
    expect(await exportDiagnosticsBundle(partial, fakeDaemon({}).read, save)).toHaveProperty("error");
    const empty = await exportReply({ entries: [] });
    expect(await exportDiagnosticsBundle(DIAGNOSTICS_ARTIFACTS, fakeDaemon({ [S4_ROUTES.diagnosticsExport]: [empty] }).read, save)).toHaveProperty("error");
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
    expect(await testByokConnection(provider("openai"), read)).toEqual({ ok: true, message: expect.stringMatching(/saved codex profile ready.*endpoint unverified/i) });
    expect(await testByokConnection({ ...provider("openai"), baseUrl: "https://custom.test" }, read))
      .toMatchObject({ ok: false, message: expect.stringMatching(/unverified/i) });
    expect(calls).toHaveLength(1);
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

  it("previews the daemon's dry run and refuses worktrees the panel never showed", async () => {
    const { read, calls } = fakeDaemon({ [S4_ROUTES.worktreesPrune]: [dryRun(["b", "a"])] });
    const preview = await scanIdleWorktrees([{ id: "a" }, { id: "b" }], read, () => 0);
    expect(preview).toMatchObject({ previewHash: candidateSetHash(["a", "b"]), junctionsSkipped: null, activeWorktreesProtected: 1, totalReclaimableGb: null });
    expect(calls[0][2]).toEqual({ dry_run: true });
    await expect(scanIdleWorktrees([{ id: "a" }], read, () => 0)).rejects.toThrow(/New idle worktrees/);
  });

  it("accepts an empty host scan without a destructive request", async () => {
    const { read, calls } = fakeDaemon({ [S4_ROUTES.worktreesPrune]: [dryRun([])] });
    const preview = await scanIdleWorktrees([], read);
    expect(isValidHostSweeperPreview(preview, [])).toBe(true);
    expect(preview.safeToPruneItems).toEqual([]);
    expect(calls).toEqual([["POST", S4_ROUTES.worktreesPrune, { dry_run: true }]]);
  });
});
