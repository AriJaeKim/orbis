import { describe, expect, it, vi } from "vitest";
import { createDefaultAgentBrainState } from "./components/agent-brain/agentBrainState";
import { candidateSetHash, sha256Hex } from "./panelS4Actions";
import { S4_ROUTES, type Json } from "./panelS4Feeds";
import {
  agentMemorySlot, applyAgentFiles, approveGuardRule, authorizeSafetyChange, daemonGuardPreview, loadAgentFiles,
  pruneApprovedWorktrees,
  renderAgentFile, testConnector, testProviderConnection, WIRING_ROUTES,
} from "./panelWiringActions";

type Call = [method: string, route: string, body?: Json];
function fakeDaemon(replies: Record<string, unknown[] | ((method: string, body?: Json) => unknown)>) {
  const calls: Call[] = [];
  const read = vi.fn(async (method: string, route: string, body?: Json) => {
    calls.push([method, route, body]);
    const reply = replies[`${method} ${route}`] ?? replies[route];
    if (typeof reply === "function") return reply(method, body) as Json;
    if (!reply?.length) throw new Error(`unexpected ${method} ${route}`);
    return reply.length > 1 ? reply.shift() as Json : reply[0] as Json;
  });
  return { read, calls };
}

const encode = (s: string) => new TextEncoder().encode(s);

describe("applyAgentFiles", () => {
  const [agent] = createDefaultAgentBrainState().agentFiles;
  const slot = `global__agent__${agent.id}`;
  const route = WIRING_ROUTES.memoryFile(slot);

  it("maps only valid, unreserved ids to global agent slots", () => {
    expect(agentMemorySlot("agent-researcher")).toBe("global__agent__agent-researcher");
    for (const id of ["shared", "nul", "com1", "a__b", "Upper", "../x", ""]) expect(agentMemorySlot(id)).toBeNull();
  });

  const file = (content: string | null, sha256: string | null) =>
    ({ schema_version: 1, memory_file: { slot_key: slot, exists: content !== null, content: content ?? "", sha256 } });
  const liveSha = "a".repeat(64);

  it("creates a missing slot, then saves again from the new hash", async () => {
    const edited = { ...agent, instructions: "Edited." };
    const shas = await Promise.all([agent, edited].map((entry) => sha256Hex(encode(renderAgentFile(entry)))));
    const { read, calls } = fakeDaemon({
      [`GET ${route}`]: [file(null, null)],
      [`PUT ${route}`]: shas.map((sha256) => ({ ok: true, memory_file: { slot_key: slot, sha256 } })),
    });
    const { files, baselines } = await loadAgentFiles([agent], read);
    expect(files).toEqual([agent]);
    expect(await applyAgentFiles([agent, { ...agent, id: "agent-off", enabled: false }], baselines, read)).toEqual({ ok: true });
    expect(await applyAgentFiles([agent], baselines, read)).toEqual({ ok: true });
    expect(await applyAgentFiles([edited], baselines, read)).toEqual({ ok: true });
    expect(calls.filter(([method]) => method === "PUT").map(([, , body]) => body)).toEqual([
      { content: renderAgentFile(agent), create_only: true },
      { content: renderAgentFile(edited), expected_sha256: shas[0] },
    ]);
  });

  it("never replaces live memory with an untouched sample", async () => {
    const mine = renderAgentFile({ ...agent, name: "Mine", modelPin: "gpt-6.3-astra", workspaceMode: "isolated", instructions: "Keep." });
    for (const content of [mine, "# Notes\nplain memory"]) {
      const { read, calls } = fakeDaemon({ [`GET ${route}`]: [file(content, liveSha)] });
      const { files, baselines } = await loadAgentFiles([agent], read);
      expect(content === mine ? renderAgentFile(files[0]) : files[0].instructions).toBe(content);
      expect(await applyAgentFiles(files, baselines, read)).toEqual({ ok: true });
      expect(calls.map(([method]) => method)).toEqual(["GET"]);
    }
  });

  it("keeps an unsaved draft that differs from the host file and reports the conflict", async () => {
    const content = renderAgentFile({ ...agent, instructions: "Host." });
    const draft = { ...agent, instructions: "My unsaved edit." };
    const { read } = fakeDaemon({ [`GET ${route}`]: [file(content, liveSha)] });
    const loaded = await loadAgentFiles([draft], read);
    expect(loaded.files).toEqual([draft]);
    expect(loaded.conflicts).toEqual([{ host: { ...agent, instructions: "Host." }, content }]);
    expect(loaded.baselines.get(agent.id)).toEqual({ sha256: liveSha, rendered: content });
    // An untouched sample and a draft that already matches are not conflicts.
    for (const same of [agent, { ...agent, instructions: "Host." }]) {
      expect(await loadAgentFiles([same], read)).toMatchObject({ files: [{ instructions: "Host." }], conflicts: [] });
    }
  });

  it("saves the retired sample pin changed to inherit against the loaded hash", async () => {
    const reviewer = createDefaultAgentBrainState().agentFiles.find(({ id }) => id === "agent-reviewer")!;
    const reviewerSlot = agentMemorySlot(reviewer.id)!;
    const reviewerRoute = WIRING_ROUTES.memoryFile(reviewerSlot);
    const old = renderAgentFile({ ...reviewer, modelPin: "claude-opus-4-6" });
    const content = renderAgentFile(reviewer);
    const { read, calls } = fakeDaemon({
      [`GET ${reviewerRoute}`]: [{ memory_file: { slot_key: reviewerSlot, exists: true, content: old, sha256: liveSha } }],
      [`PUT ${reviewerRoute}`]: [{ ok: true, memory_file: { slot_key: reviewerSlot, sha256: await sha256Hex(encode(content)) } }],
    });
    const { files, baselines, conflicts } = await loadAgentFiles([reviewer], read);
    expect([files[0].modelPin, conflicts]).toEqual(["claude-opus-4-6", []]);
    expect(await applyAgentFiles([{ ...files[0], modelPin: "inherit" }], baselines, read)).toEqual({ ok: true });
    expect(calls.slice(1)).toEqual([["PUT", reviewerRoute, { content, expected_sha256: liveSha }]]);
  });

  it("reports a concurrent change and keeps the load-time hash", async () => {
    const { read, calls } = fakeDaemon({
      [`GET ${route}`]: [file(renderAgentFile(agent), liveSha)],
      [`PUT ${route}`]: () => { throw { code: "daemon_error", http_status: 409 }; },
    });
    const { files, baselines } = await loadAgentFiles([agent], read);
    const edited = [{ ...files[0], instructions: "My edit." }];
    for (let attempt = 0; attempt < 2; attempt += 1) {
      expect(await applyAgentFiles(edited, baselines, read)).toMatchObject({ ok: false, message: expect.stringContaining("reopen") });
    }
    // An agent that was never read may only create its slot.
    expect(await applyAgentFiles(edited, new Map(), read)).toMatchObject({ ok: false });
    const content = renderAgentFile(edited[0]);
    expect(calls.map(([method, , body]) => [method, body])).toEqual([
      ["GET", undefined],
      ["PUT", { content, expected_sha256: liveSha }],
      ["PUT", { content, expected_sha256: liveSha }],
      ["PUT", { content, create_only: true }],
    ]);
  });

  it("fails on a mismatched save and on an unreadable slot", async () => {
    const { read } = fakeDaemon({ [`PUT ${route}`]: [{ ok: true, memory_file: { slot_key: slot, sha256: "b".repeat(64) } }] });
    expect(await applyAgentFiles([agent], new Map(), read)).toEqual({ ok: false });
    await expect(loadAgentFiles([agent], read)).rejects.toThrow();
    await expect(loadAgentFiles([agent], async () => file("text", null))).rejects.toThrow("Invalid memory file");
  });
});

describe("testProviderConnection", () => {
  it("maps the daemon status and refuses providers it cannot check", async () => {
    const { read, calls } = fakeDaemon({ [S4_ROUTES.providersTest]: [{ ok: false, provider: "gemini", status: "auth_required" }] });
    expect(await testProviderConnection("gemini", read, () => 0)).toEqual({ status: "needs_sign_in", checkedAt: "1970-01-01T00:00:00.000Z" });
    expect(calls[0]).toEqual(["POST", S4_ROUTES.providersTest, { provider: "gemini" }]);
    await expect(testProviderConnection("custom_byok", read)).rejects.toThrow(/cannot check/);
    const wrong = fakeDaemon({ [S4_ROUTES.providersTest]: [{ ok: true, provider: "codex", status: "connected" }] });
    await expect(testProviderConnection("claude", wrong.read)).rejects.toThrow(/Invalid/);
  });
});

describe("pruneApprovedWorktrees", () => {
  const dryRun = (candidates: string[]) => ({
    last_run_ms: 0, removed_count: 0, skipped_active: 2, skipped_dirty: 0, skipped_unpushed: 0, skipped_unknown: 0, dry_run: true, candidates,
  });
  const approved = { previewId: "p", previewHash: candidateSetHash(["a", "b", "c"]), safeItemIds: ["a", "b"] };
  const removed = (_m: string) => ({ schema_version: 1, worktree: { id: "", removed: true } });

  it("removes only the approved worktrees after a matching rescan", async () => {
    const del = (id: string) => () => ({ ...removed(""), worktree: { id, removed: true } });
    const { read, calls } = fakeDaemon({
      [S4_ROUTES.worktreesPrune]: [dryRun(["c", "b", "a"]), dryRun(["c", "b", "a"]), dryRun(["c", "b"]), dryRun(["c"])],
      [`DELETE ${WIRING_ROUTES.worktree("a")}`]: del("a"),
      [`DELETE ${WIRING_ROUTES.worktree("b")}`]: del("b"),
    });
    const result = await pruneApprovedWorktrees(approved, read, () => 0);
    expect(result.outcome).toMatchObject({ prunedIds: ["a", "b"], prunedCount: 2, executionMode: "host", protectedPreservedCount: 2 });
    expect(calls.filter(([m]) => m === "DELETE").map(([, r]) => r)).toEqual(["/v1/worktrees/a", "/v1/worktrees/b"]);
    // scan, re-check a, DELETE a, re-check b, DELETE b, final scan
    expect(calls.map(([m, r]) => (m === "DELETE" ? r : "dry-run"))).toEqual(
      ["dry-run", "dry-run", "/v1/worktrees/a", "dry-run", "/v1/worktrees/b", "dry-run"]);
    expect(calls.every(([, , body]) => body === undefined || body.dry_run === true)).toBe(true);
  });

  it("re-checks each worktree right before its DELETE and keeps one that is no longer idle", async () => {
    const { read, calls } = fakeDaemon({
      [S4_ROUTES.worktreesPrune]: [dryRun(["c", "b", "a"]), dryRun(["c", "b", "a"]), dryRun(["c", "a"])],
      [`DELETE ${WIRING_ROUTES.worktree("a")}`]: () => ({ schema_version: 1, worktree: { id: "a", removed: true } }),
      [`DELETE ${WIRING_ROUTES.worktree("b")}`]: () => { throw new Error("b must not be deleted"); },
    });
    await expect(pruneApprovedWorktrees(approved, read)).rejects.toThrow(/Removed 1 of 2 worktrees\. b is no longer idle/);
    expect(calls.filter(([m]) => m === "DELETE").map(([, r]) => r)).toEqual(["/v1/worktrees/a"]);
  });

  it("refuses a changed idle set, unknown ids and an unconfirmed removal", async () => {
    const changed = fakeDaemon({ [S4_ROUTES.worktreesPrune]: [dryRun(["a", "b"])] });
    await expect(pruneApprovedWorktrees(approved, changed.read)).rejects.toThrow(/changed since the scan/);
    expect(changed.calls.some(([m]) => m === "DELETE")).toBe(false);
    await expect(pruneApprovedWorktrees({ ...approved, safeItemIds: [".quarantine-a"] }, changed.read)).rejects.toThrow(/individually/);
    await expect(pruneApprovedWorktrees({ ...approved, safeItemIds: [] }, changed.read)).rejects.toThrow(/at least one/);
    const refused = fakeDaemon({
      [S4_ROUTES.worktreesPrune]: [dryRun(["a", "b", "c"])],
      [`DELETE ${WIRING_ROUTES.worktree("a")}`]: removed,
    });
    await expect(pruneApprovedWorktrees(approved, refused.read)).rejects.toThrow(/Removed 0 of 2/);
  });
});

describe("hook, guard and connector routes", () => {
  it("confirms a safety change only from the daemon's echo", async () => {
    const draft = { masterDisableHooks: false, enabledById: { pre_tool_safety_guard: true } };
    const ok = fakeDaemon({ [WIRING_ROUTES.hooksSafety]: [{ schema_version: 1, ok: true, master_disable_hooks: false, enabled_by_id: { pre_tool_safety_guard: false } }] });
    expect(await authorizeSafetyChange(draft, ok.read)).toEqual({ masterDisableHooks: false, enabledById: { pre_tool_safety_guard: false } });
    expect(ok.calls[0][2]).toEqual({ master_disable_hooks: false, enabled_by_id: { pre_tool_safety_guard: true } });
    expect(await authorizeSafetyChange(draft, fakeDaemon({ [WIRING_ROUTES.hooksSafety]: [{ ok: true }] }).read)).toBeNull();
  });

  it("validates guard preview results and the approved rule echo", async () => {
    const result = { exampleId: "e1", label: "x", tool: "bash", command: "rm -rf /", currentDecision: "allow", draftDecision: "block", changed: true, currentRuleId: null, draftRuleId: "r1" };
    const preview = fakeDaemon({ [WIRING_ROUTES.guardPreview]: [{ results: [result] }, { results: [{ ...result, draftDecision: "maybe" }] }] });
    const request = { matcherType: "command_regex" as const, currentPolicy: [], draftRule: {} as never, examples: [] };
    expect(await daemonGuardPreview(preview.read).evaluate(request)).toEqual({ results: [result] });
    await expect(daemonGuardPreview(preview.read).evaluate(request)).rejects.toThrow(/Invalid/);
    const draft = { kind: "safety_rule", id: "r1" } as never;
    await expect(approveGuardRule(draft, fakeDaemon({ [WIRING_ROUTES.guardRules]: [{ ok: true, id: "r1" }] }).read)).resolves.toBeUndefined();
    await expect(approveGuardRule(draft, fakeDaemon({ [WIRING_ROUTES.guardRules]: [{ ok: true, id: "r2" }] }).read)).rejects.toThrow(/did not save/);
  });

  it("reports a connector test failure when the route is missing", async () => {
    const connector = { id: "slack-alerts" } as never;
    expect(await testConnector(connector, fakeDaemon({}).read)).toEqual({ ok: false, message: expect.stringMatching(/could not test/) });
    expect(await testConnector(connector, fakeDaemon({ [WIRING_ROUTES.connectorTest("slack-alerts")]: [{ ok: true }] }).read))
      .toEqual({ ok: true, message: "Daemon verified connector config and credential env." });
    const notReady = await testConnector(connector, fakeDaemon({ [WIRING_ROUTES.connectorTest("slack-alerts")]: [{ ok: false }] }).read);
    expect(notReady.ok).toBe(false);
    expect(notReady.message).not.toMatch(/reach/);
  });
});
