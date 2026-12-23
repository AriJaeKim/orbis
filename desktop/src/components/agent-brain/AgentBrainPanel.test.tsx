import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import { AgentBrainPanel, AgentBrainPanelView } from "./AgentBrainPanel";
import {
  AGENT_BRAIN_STORAGE_KEY,
  agentBrainReducer,
  buildPersonalityPreview,
  buildRulesPreview,
  createDefaultAgentBrainState,
  confirmedMcpStatuses,
  isSafeMcpId,
  validateMcpDraft,
  type McpStatusById,
  loadAgentBrainState,
  saveAgentBrainState,
  TAB_META,
  type AgentBrainState,
  type AgentBrainTab,
  type StorageLike,
} from "./agentBrainState";

function createMemoryStorage(): StorageLike & { store: Map<string, string> } {
  const store = new Map<string, string>();
  return {
    store,
    getItem: (key) => store.get(key) ?? null,
    setItem: (key, value) => {
      store.set(key, value);
    },
    removeItem: (key) => {
      store.delete(key);
    },
  };
}

function renderTab(state: AgentBrainState, activeTab: AgentBrainTab, mcpStatuses?: McpStatusById): string {
  return renderToStaticMarkup(
    <AgentBrainPanelView
      state={state}
      activeTab={activeTab}
      mcpStatuses={mcpStatuses}
      onSelectTab={() => undefined}
      dispatch={() => undefined}
    />,
  );
}

describe("AgentBrainPanel", () => {
  it("renders all five sub-view tabs and switches cleanly across every sub-view", () => {
    const state = createDefaultAgentBrainState();
    for (const tab of TAB_META) {
      const html = renderTab(state, tab.id);
      expect(html).toContain('role="tablist"');
      expect(html).toContain(`id="ab-tab-${tab.id}"`);
      expect(html).toMatch(new RegExp(`id="ab-tab-${tab.id}"[^>]*aria-selected="true"`));
      expect(html).toContain(`role="tabpanel"`);
      expect(html).toContain(`id="ab-panel-${tab.id}"`);
      expect(html).toContain(`data-subview="${tab.id}"`);
    }
    const defaultHtml = renderToStaticMarkup(<AgentBrainPanel storage={createMemoryStorage()} />);
    expect(defaultHtml).toContain("Agent Brain");
    expect(defaultHtml).toContain('data-subview="rules"');
  });

  it("toggles, edits, and adds standing rules with live preview updates", () => {
    const initial = createDefaultAgentBrainState();
    const initialHtml = renderTab(initial, "rules");
    expect(initialHtml).toContain("AGENTS.md");
    expect(initialHtml).toContain("GEMINI.md");
    expect(initialHtml).toContain("CLAUDE.md");
    expect(initialHtml).toContain("Never-Do");
    expect(initialHtml).toContain("Standing Rules (4/4 active)");

    // Toggle an existing rule off
    const toggled = agentBrainReducer(initial, { type: "toggle_rule", id: "rule-claude-md" });
    expect(toggled.rules.find((r) => r.id === "rule-claude-md")?.enabled).toBe(false);
    const toggledHtml = renderTab(toggled, "rules");
    expect(toggledHtml).toContain("Standing Rules (3/4 active)");
    expect(buildRulesPreview(toggled.rules)).not.toContain("Code Quality & Test Standards");

    // Add a new custom rule
    const added = agentBrainReducer(toggled, {
      type: "add_rule",
      rule: {
        title: "Verify Mobile Viewport",
        sourceFile: "UI_RULES.md",
        scope: "project",
        category: "custom",
        content: "Ensure zero horizontal overflow at 360px width.",
        enabled: true,
      },
    });
    expect(added.rules).toHaveLength(initial.rules.length + 1);
    const addedHtml = renderTab(added, "rules");
    expect(addedHtml).toContain("Verify Mobile Viewport");
    expect(addedHtml).toContain("UI_RULES.md");
    expect(buildRulesPreview(added.rules)).toContain("Verify Mobile Viewport");

    // Reject blank rule submissions
    const unchanged = agentBrainReducer(added, {
      type: "add_rule",
      rule: { title: "   ", sourceFile: "x.md", scope: "global", category: "custom", content: "  ", enabled: true },
    });
    expect(unchanged.rules).toHaveLength(added.rules.length);
  });

  it("preserves the skill trust tier across local draft saves", () => {
    const storage = createMemoryStorage();
    const state = loadAgentBrainState(storage);
    state.skills[0].trustTier = "untrusted_external";
    expect(saveAgentBrainState(state, storage)).toBe(true);
    expect(loadAgentBrainState(storage).skills).toEqual(state.skills);
  });

  it("updates personality & reply style and persists to localStorage under fw_desktop_agent_brain_v1", () => {
    const storage = createMemoryStorage();
    const initial = loadAgentBrainState(storage);

    const updated = agentBrainReducer(initial, {
      type: "update_personality",
      patch: {
        persona: "concise_executive",
        verbosity: "1-3_lines",
        quietByDefault: false,
        parallelWorkOnRapidMessages: true,
        customInstructions: "Always state risk level first.",
      },
    });

    expect(saveAgentBrainState(updated, storage)).toBe(true);
    expect(storage.store.has(AGENT_BRAIN_STORAGE_KEY)).toBe(true);

    const reloaded = loadAgentBrainState(storage);
    expect(reloaded.personality).toEqual(updated.personality);

    const html = renderTab(reloaded, "personality");
    expect(html).toContain("Concise Executive");
    expect(html).toContain("1–3 lines");
    expect(html).toContain("Quiet-by-default");
    expect(html).toContain("Parallel work on rapid messages");
    expect(html).toContain("Always state risk level first.");
    expect(buildPersonalityPreview(reloaded.personality)).toContain("Persona: Concise Executive");
    expect(buildPersonalityPreview(reloaded.personality)).toContain("Verbosity: 1–3 lines");
    expect(buildPersonalityPreview(reloaded.personality)).toContain("Quiet-by-default: OFF");

    // Corrupt storage falls back cleanly to defaults
    storage.setItem(AGENT_BRAIN_STORAGE_KEY, "{not-valid-json");
    const fallback = loadAgentBrainState(storage);
    expect(fallback.personality.persona).toBe("direct_peer");
  });

  it("toggles and adds Agent Files with model pin and workspace mode", () => {
    const initial = createDefaultAgentBrainState();
    const toggled = agentBrainReducer(initial, { type: "toggle_agent_file", id: "agent-verifier" });
    expect(toggled.agentFiles.find((a) => a.id === "agent-verifier")?.enabled).toBe(true);

    const added = agentBrainReducer(toggled, {
      type: "add_agent_file",
      agent: {
        name: "Security Auditor",
        filePath: "",
        role: "Audit auth boundaries and secrets",
        modelPin: "claude-opus-4-6",
        workspaceMode: "isolated",
        instructions: "Flag any hardcoded token or unvalidated boundary.",
        enabled: true,
      },
    });

    const created = added.agentFiles.find((a) => a.name === "Security Auditor");
    expect(created).toBeDefined();
    expect(created?.filePath).toBe(".agents/security-auditor.md");
    expect(created?.workspaceMode).toBe("isolated");

    const html = renderTab(added, "agents");
    expect(html).toContain("Security Auditor");
    expect(html).toContain(".agents/security-auditor.md");
    expect(html).toContain("Model: claude-opus-4-6");
    expect(html).toContain("Workspace: isolated");
  });

  it("toggles installed SKILL.md skills, edits memory notes, and approves/rejects Coach Loop lessons", () => {
    const initial = createDefaultAgentBrainState();
    const skillToggled = agentBrainReducer(initial, { type: "toggle_skill", id: "skill-tail-logs" });
    expect(skillToggled.skills.find((s) => s.id === "skill-tail-logs")?.enabled).toBe(true);

    const approved = agentBrainReducer(skillToggled, {
      type: "set_coach_lesson_status",
      id: "lesson-mobile-wrap",
      status: "approved",
    });
    const rejected = agentBrainReducer(approved, {
      type: "set_coach_lesson_status",
      id: "lesson-secret-redaction",
      status: "rejected",
    });

    expect(rejected.coachLessons.find((l) => l.id === "lesson-mobile-wrap")?.status).toBe("approved");
    expect(rejected.coachLessons.find((l) => l.id === "lesson-secret-redaction")?.status).toBe("rejected");

    const withNote = agentBrainReducer(rejected, {
      type: "add_memory_note",
      title: "Release Checklist",
      content: "Confirm zero console errors before tagging.",
      updatedAt: "2026-12-06",
    });

    const html = renderTab(withNote, "skills");
    expect(html).toContain("Skills (4/4 enabled)");
    expect(html).toContain("Coach Loop Lessons (0 pending)");
    expect(html).toContain("Approved");
    expect(html).toContain("Rejected");
    expect(html).toContain("Release Checklist");
    expect(html).toContain("Approve");
    expect(html).toContain("Reject");
  });

  it("toggles MCP servers and adds custom stdio/HTTP endpoints", () => {
    const initial = createDefaultAgentBrainState();
    const toggledOff = agentBrainReducer(initial, { type: "toggle_mcp_server", id: "mcp-local-gpu" });
    const gpu = toggledOff.mcpServers.find((m) => m.id === "mcp-local-gpu");
    expect(gpu?.enabled).toBe(false);
    expect(renderTab(toggledOff, "mcp")).toContain("Draft / Pending Apply");

    const toggledOn = agentBrainReducer(toggledOff, { type: "toggle_mcp_server", id: "mcp-custom-http" });
    const custom = toggledOn.mcpServers.find((m) => m.id === "mcp-custom-http");
    expect(custom?.enabled).toBe(true);
    const draft = renderTab(toggledOn, "mcp");
    expect(draft).toContain("0/4 connected");
    expect(draft).toContain("Host backend unavailable.");
    expect(draft).toContain("Apply MCP settings");

    const confirmed = confirmedMcpStatuses(toggledOn.mcpServers, {
      "mcp-custom-http": "connected",
      "mcp-local-gpu": "connected",
      "absent-server": "connected",
    });
    expect(confirmed).toEqual({ "mcp-custom-http": "connected" });
    expect(renderTab(toggledOn, "mcp", confirmed)).toContain("1/4 connected");
    expect(confirmedMcpStatuses(toggledOn.mcpServers, null)).toEqual({});

    const withCustom = agentBrainReducer(toggledOn, {
      type: "add_mcp_server",
      server: {
        name: "Staging Probe MCP",
        category: "custom",
        transport: "http",
        endpoint: "http://127.0.0.1:8789/mcp",
        tools: ["probe_health", "probe_latency"],
        enabled: true,
      },
    });

    const html = renderTab(withCustom, "mcp");
    expect(html).toContain("Local GPU (Bonsai)");
    expect(html).toContain("Remote Linux CI");
    expect(html).toContain("GitHub &amp; Collab");
    expect(html).toContain("Staging Probe MCP");
    expect(html).toContain("probe_health");
    expect(html).toContain("HTTP");
  });

  it.each([
    { transport: "http" as const, endpoint: "https://user:opaque-value@mcp.example.test" },
    { transport: "http" as const, endpoint: "https://mcp.example.test/?%61pi%5Fkey=opaque-value" },
    { transport: "http" as const, endpoint: "https://mcp.example.test/?auth=opaque-value" },
    { transport: "stdio" as const, endpoint: "tools --api-key opaque-value" },
    { transport: "stdio" as const, endpoint: "tools", args: ["--access-token", "opaque-value"] },
    { transport: "stdio" as const, endpoint: "tools", args: ["Authorization: Bearer opaque-value"] },
    { transport: "stdio" as const, endpoint: "tools", args: ["--url=https://user:opaque-value@mcp.example.test"] },
    { transport: "stdio" as const, endpoint: "tools", args: ["API_KEY=opaque-value"] },
    { transport: "stdio" as const, endpoint: "curl", args: ["-u", "user:pass"] },
    { transport: "stdio" as const, endpoint: "curl -u user:pass" },
    { transport: "stdio" as const, endpoint: "curl", args: ["--user=alice:secret"] },
    { transport: "stdio" as const, endpoint: "curl", args: ["--user", "alice:secret"] },
    { transport: "stdio" as const, endpoint: "curl", args: ["--username", "alice"] },
    { transport: "stdio" as const, endpoint: "curl", args: ["--username=alice"] },
    { transport: "stdio" as const, endpoint: "curl", args: ["--password", "opaque-value"] },
    { transport: "stdio" as const, endpoint: "curl", args: ["--password=opaque-value"] },
    { transport: "stdio" as const, endpoint: "curl", args: ["--token", "opaque-value"] },
    { transport: "stdio" as const, endpoint: "curl", args: ["--token=opaque-value"] },
    { transport: "stdio" as const, endpoint: "curl", args: ["--api-key=opaque-value"] },
    { transport: "stdio" as const, endpoint: "curl", args: ["--auth", "opaque-value"] },
    { transport: "stdio" as const, endpoint: "curl", args: ["--auth=opaque-value"] },
    { transport: "stdio" as const, endpoint: "curl", args: ["--header", "X-Custom: opaque-value"] },
    { transport: "stdio" as const, endpoint: "curl", args: ["--header=X-Custom: opaque-value"] },
    { transport: "stdio" as const, endpoint: "curl", args: ["-H", "X-Custom: opaque-value"] },
    { transport: "stdio" as const, endpoint: "curl", args: ["-H=X-Custom: opaque-value"] },
    { transport: "stdio" as const, endpoint: "curl", args: ["--bearer", "opaque-value"] },
    { transport: "stdio" as const, endpoint: "curl", args: ["--bearer=opaque-value"] },
    { transport: "stdio" as const, endpoint: "curl", args: ["user=alice:secret"] },
    { transport: "stdio" as const, endpoint: "curl", args: ["password=opaque-value"] },
    { transport: "stdio" as const, endpoint: "curl", args: ["header=X-Custom:opaque-value"] },
    { transport: "stdio" as const, endpoint: "curl", args: ["bearer=opaque-value"] },
  ])("rejects credential-bearing MCP drafts at add, save, load and render boundaries", (input) => {
    const storage = createMemoryStorage();
    const initial = createDefaultAgentBrainState();
    const server = { ...input, name: "Injected MCP", category: "custom" as const, enabled: true, tools: [] };
    expect(validateMcpDraft(server)).toContain("inline credentials");
    expect(validateMcpDraft(server)).toContain("host credential reference");
    expect(agentBrainReducer(initial, { type: "add_mcp_server", server })).toBe(initial);

    const injected = { ...initial, mcpServers: [...initial.mcpServers, { ...server, id: "injected" }] };
    expect(saveAgentBrainState(injected, storage)).toBe(true);
    const saved = storage.getItem(AGENT_BRAIN_STORAGE_KEY) ?? "";
    expect(saved).not.toContain("opaque-value");
    expect(saved).not.toContain("user:pass");
    expect(saved).not.toContain("alice:secret");
    expect(saved).not.toContain("Injected MCP");
    const rendered = renderTab(injected, "mcp");
    expect(rendered).not.toContain("opaque-value");
    expect(rendered).not.toContain("user:pass");
    expect(rendered).not.toContain("alice:secret");
    expect(rendered).not.toContain("Injected MCP");

    storage.setItem(AGENT_BRAIN_STORAGE_KEY, JSON.stringify(injected));
    expect(loadAgentBrainState(storage).mcpServers).toEqual(initial.mcpServers);
  });

  it("drops MCP servers with invalid IDs on both load and save while keeping strict safe IDs", () => {
    const storage = createMemoryStorage();
    const initial = createDefaultAgentBrainState();
    const validCustom = {
      ...initial.mcpServers[0],
      id: "custom_mcp-01",
      name: "Valid Custom MCP",
    };
    const invalidIds = [
      "",
      "   ",
      "../escape",
      "mcp/nested",
      "mcp with spaces",
      " mcp-padded ",
      "mcp;rm",
      "a".repeat(65),
      "__proto__",
      "constructor",
    ];
    for (const badId of invalidIds) {
      expect(isSafeMcpId(badId)).toBe(false);
    }
    expect(isSafeMcpId("custom_mcp-01")).toBe(true);
    expect(isSafeMcpId("a".repeat(64))).toBe(true);

    const invalidEntries = invalidIds.map((badId, idx) => ({
      ...initial.mcpServers[0],
      id: badId,
      name: `Bad MCP ${idx}`,
    }));
    const mixedState: AgentBrainState = {
      ...initial,
      mcpServers: [initial.mcpServers[0], ...invalidEntries, validCustom],
    };

    // Save drops all invalid IDs and preserves valid ones
    expect(saveAgentBrainState(mixedState, storage)).toBe(true);
    const persisted = JSON.parse(storage.getItem(AGENT_BRAIN_STORAGE_KEY)!) as AgentBrainState;
    expect(persisted.mcpServers.map((s) => s.id)).toEqual([initial.mcpServers[0].id, validCustom.id]);

    // Load also drops all invalid IDs from tampered storage
    storage.setItem(AGENT_BRAIN_STORAGE_KEY, JSON.stringify(mixedState));
    const loaded = loadAgentBrainState(storage);
    expect(loaded.mcpServers.map((s) => s.id)).toEqual([initial.mcpServers[0].id, validCustom.id]);
  });

  it("validates executables and argv separately and stores a host credential reference separately", () => {
    const server = {
      name: "Staging MCP", category: "custom" as const, transport: "stdio" as const,
      endpoint: "npx", args: ["--scope", "workspace with spaces"], credentialRef: "staging/mcp",
      tools: [], enabled: true,
    };
    expect(validateMcpDraft({ ...server, endpoint: "npx --scope" })).toContain("one executable");
    expect(validateMcpDraft({ ...server, args: ["scope\nunexpected"] })).toContain("one argument");
    const state = agentBrainReducer(createDefaultAgentBrainState(), { type: "add_mcp_server", server });
    const storage = createMemoryStorage();
    saveAgentBrainState(state, storage);
    expect(loadAgentBrainState(storage).mcpServers).toContainEqual(expect.objectContaining(server));
  });

  it("recovers valid siblings and personality fields from malformed storage, including legacy MCP drafts", () => {
    const storage = createMemoryStorage();
    const initial = createDefaultAgentBrainState();
    storage.setItem(AGENT_BRAIN_STORAGE_KEY, JSON.stringify({
      version: 1,
      rules: [null, { ...initial.rules[0], scope: "everywhere" }, initial.rules[0]],
      personality: { persona: "unrecognized", verbosity: "detailed", quietByDefault: "yes", customInstructions: "Keep this." },
      agentFiles: [{ ...initial.agentFiles[0], workspaceMode: "unsafe" }, initial.agentFiles[0]],
      skills: [{ ...initial.skills[0], enabled: "true" }, initial.skills[0], initial.skills[0]],
      memoryNotes: [{ ...initial.memoryNotes[0], updatedAt: null }, initial.memoryNotes[0]],
      coachLessons: [{ ...initial.coachLessons[0], status: "accepted" }, initial.coachLessons[0]],
      mcpServers: [
        null,
        { ...initial.mcpServers[0], transport: "udp" },
        { ...initial.mcpServers[0], status: "verified" },
        { ...initial.mcpServers[0], args: undefined, endpoint: "bonsai-mcp --local-gpu", status: "connected" },
      ],
    }));
    const loaded = loadAgentBrainState(storage);
    expect(loaded.rules).toEqual(initial.rules.slice(0, 1));
    expect(loaded.personality).toMatchObject({
      persona: initial.personality.persona, quietByDefault: initial.personality.quietByDefault,
      verbosity: "detailed", customInstructions: "Keep this.",
    });
    expect(loaded.agentFiles).toEqual(initial.agentFiles.slice(0, 1));
    expect(loaded.skills).toEqual(initial.skills.slice(0, 1));
    expect(loaded.memoryNotes).toEqual(initial.memoryNotes.slice(0, 1));
    expect(loaded.coachLessons).toEqual(initial.coachLessons.slice(0, 1));
    expect(loaded.mcpServers).toEqual(initial.mcpServers.slice(0, 1));
    expect(renderTab(loaded, "mcp")).toContain("0/1 connected");
    expect(renderTab(loaded, "agents")).toContain("Draft / Pending Apply");
    expect(renderTab(loaded, "skills")).toContain("Apply skills");
  });

  it("ships mobile-first stacked CSS with forced-colors support", async () => {
    const mod = "node:fs";
    const fs = (await import(/* @vite-ignore */ mod)) as {
      readFileSync: (path: URL, encoding: "utf8") => string;
    };
    const css = fs.readFileSync(new URL("./agent-brain.css", import.meta.url), "utf8");
    expect(css).toContain("flex-direction: column");
    expect(css).toContain("min-width: 0");
    expect(css).toContain("@media (forced-colors: active)");
    expect(css).toContain("border: 2px solid Highlight");
    expect(css).toContain("outline: 2px solid CanvasText");
  });
});
