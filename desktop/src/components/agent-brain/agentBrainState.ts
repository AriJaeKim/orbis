import { deriveMcpServerId, slugifyMcpServerName } from "./mcpServerKey";
export const AGENT_BRAIN_STORAGE_KEY = "fw_desktop_agent_brain_v1";
export type AgentBrainTab = "rules" | "personality" | "agents" | "skills" | "mcp";

export type RuleScope = "global" | "project";
export type RuleCategory = "standing" | "never_do" | "custom";
export interface RuleEntry {
  id: string;
  title: string;
  sourceFile: string;
  scope: RuleScope;
  category: RuleCategory;
  content: string;
  enabled: boolean;
}

export type PersonaPreset = "direct_peer" | "concise_executive" | "guided_mentor" | "custom";
export type ReplyVerbosity = "1-3_lines" | "balanced" | "detailed";
export interface PersonalityConfig {
  persona: PersonaPreset;
  verbosity: ReplyVerbosity;
  quietByDefault: boolean;
  parallelWorkOnRapidMessages: boolean;
  customInstructions: string;
}

export type WorkspaceMode = "inherit" | "worktree" | "isolated";
export interface AgentFileEntry {
  id: string;
  name: string;
  filePath: string;
  role: string;
  modelPin: string;
  workspaceMode: WorkspaceMode;
  instructions: string;
  enabled: boolean;
}

export interface SkillEntry {
  trustTier?: "builtin" | "trusted_local" | "untrusted_external";
  id: string;
  name: string;
  path: string;
  triggerDescription: string;
  enabled: boolean;
}
export function isSkillTrustTier(value: unknown): value is SkillEntry["trustTier"] {
  return value === undefined || value === "builtin" || value === "trusted_local" || value === "untrusted_external";
}

export interface MemoryNote {
  id: string;
  title: string;
  updatedAt: string;
  content: string;
}

export type CoachLessonStatus = "pending" | "approved" | "rejected";

export interface CoachLesson {
  id: string;
  title: string;
  source: string;
  rationale: string;
  proposedRule: string;
  status: CoachLessonStatus;
}

export type McpTransport = "stdio" | "http";
export type McpCategory = "local_gpu" | "remote_ci" | "github_collab" | "custom";
export type McpStatus = "connected" | "standby" | "disabled";
export type McpStatusById = Readonly<Record<string, McpStatus>>;

export interface McpServerEntry {
  id: string;
  name: string;
  category: McpCategory;
  transport: McpTransport;
  // URL for HTTP or the executable for stdio. Stdio arguments are passed as argv.
  endpoint: string;
  args?: string[];
  credentialRef?: string;
  tools: string[];
  enabled: boolean;
}

export interface AgentBrainState {
  version: 1;
  rules: RuleEntry[];
  personality: PersonalityConfig;
  agentFiles: AgentFileEntry[];
  skills: SkillEntry[];
  memoryNotes: MemoryNote[];
  coachLessons: CoachLesson[];
  mcpServers: McpServerEntry[];
}

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem?(key: string): void;
}

export const TAB_META: ReadonlyArray<{ id: AgentBrainTab; label: string }> = [
  { id: "rules", label: "Rules" },
  { id: "personality", label: "Personality" },
  { id: "agents", label: "Agent Files" },
  { id: "skills", label: "Skills & Memory" },
  { id: "mcp", label: "MCP & Tools" },
];

export const PERSONA_META: ReadonlyArray<{ id: PersonaPreset; label: string; hint: string }> = [
  { id: "direct_peer", label: "Direct Peer", hint: "Peer-level engineering tone, direct trade-offs, zero filler." },
  { id: "concise_executive", label: "Concise Executive", hint: "Decision-first summaries, risks, and next actions up front." },
  { id: "guided_mentor", label: "Guided Mentor", hint: "Explains rationale, highlights pitfalls, and teaches patterns." },
  { id: "custom", label: "Custom", hint: "Driven primarily by your custom personality instructions." },
];

export const VERBOSITY_META: ReadonlyArray<{ id: ReplyVerbosity; label: string }> = [
  { id: "1-3_lines", label: "1–3 lines" },
  { id: "balanced", label: "Balanced" },
  { id: "detailed", label: "Detailed" },
];

export const WORKSPACE_MODES: ReadonlyArray<{ id: WorkspaceMode; label: string }> = [
  { id: "inherit", label: "inherit" },
  { id: "worktree", label: "worktree" },
  { id: "isolated", label: "isolated" },
];

export function createDefaultAgentBrainState(): AgentBrainState {
  return {
    version: 1,
    rules: [
      {
        id: "rule-agents-md",
        title: "Repository Standing Rules",
        sourceFile: "AGENTS.md",
        scope: "project",
        category: "standing",
        content: "Use isolated worktrees for feature slices, run typecheck and unit tests before commit, and keep PRs scoped.",
        enabled: true,
      },
      {
        id: "rule-gemini-md",
        title: "Orchestrator Batching & Safety",
        sourceFile: "GEMINI.md",
        scope: "global",
        category: "standing",
        content: "Batch independent reads and edits in parallel; keep handoffs concise and verify exact head SHAs.",
        enabled: true,
      },
      {
        id: "rule-claude-md",
        title: "Code Quality & Test Standards",
        sourceFile: "CLAUDE.md",
        scope: "project",
        category: "standing",
        content: "Prefer behavioral assertions over implementation-detail mocks and maintain strict TypeScript cleanliness.",
        enabled: true,
      },
      {
        id: "rule-never-do",
        title: "Never-Do Safety Guardrails",
        sourceFile: "AGENTS.md",
        scope: "global",
        category: "never_do",
        content: "Never deploy production without explicit founder sign-off, never push main/master directly, and never log raw secrets.",
        enabled: true,
      },
    ],
    personality: {
      persona: "direct_peer",
      verbosity: "balanced",
      quietByDefault: true,
      parallelWorkOnRapidMessages: true,
      customInstructions: "Lead with status and concrete file links. Flag blockers immediately with exact error messages.",
    },
    agentFiles: [
      {
        id: "agent-researcher",
        name: "Codebase Researcher",
        filePath: ".agents/researcher.md",
        role: "Read-only architecture & caller impact mapping",
        modelPin: "inherit",
        workspaceMode: "inherit",
        instructions: "Inspect callers, contracts, and test coverage without mutating files.",
        enabled: true,
      },
      {
        id: "agent-reviewer",
        name: "Blind PR Reviewer",
        filePath: ".agents/reviewer.md",
        role: "Independent head-SHA correctness & security review",
        modelPin: "inherit",
        workspaceMode: "inherit",
        instructions: "Return ACCEPT or REVISE with severity, file:line, and concrete remediation.",
        enabled: true,
      },
      {
        id: "agent-worker",
        name: "Implementation Worker",
        filePath: ".agents/worker.md",
        role: "Scoped feature implementation & behavioral tests",
        modelPin: "gemini-4-neon",
        workspaceMode: "worktree",
        instructions: "Implement in a dedicated git worktree and verify all unit tests and tsc.",
        enabled: true,
      },
      {
        id: "agent-verifier",
        name: "Release Verifier",
        filePath: ".agents/verifier.md",
        role: "Clean-room build & regression gate verification",
        modelPin: "inherit",
        workspaceMode: "isolated",
        instructions: "Run full verification suite in an isolated checkout and record evidence hashes.",
        enabled: false,
      },
    ],
    skills: [
      {
        id: "skill-deploy",
        name: "deploy",
        path: ".agents/skills/deploy/SKILL.md",
        triggerDescription: "Build and deploy staging/production workers; requires explicit sign-off for prod.",
        enabled: true,
      },
      {
        id: "skill-review-lessons",
        name: "review-lessons",
        path: ".agents/skills/review-lessons/SKILL.md",
        triggerDescription: "List pending Coach Loop L2 lessons and apply explicit Approve or Reject decisions.",
        enabled: true,
      },
      {
        id: "skill-sync-memory",
        name: "sync-memory",
        path: ".agents/skills/sync-memory/SKILL.md",
        triggerDescription: "Keep repository memory and auto-loaded context store byte-identical after edits.",
        enabled: true,
      },
      {
        id: "skill-tail-logs",
        name: "tail-logs",
        path: ".agents/skills/tail-logs/SKILL.md",
        triggerDescription: "Stream live worker logs in pretty format when debugging runtime failures.",
        enabled: false,
      },
    ],
    memoryNotes: [
      {
        id: "mem-workflow",
        title: "Worktree & Verification Policy",
        updatedAt: "2026-12-06",
        content: "Keep worktrees outside Documents under agent-wt/. Always run npm test and npx tsc --noEmit before committing.",
      },
      {
        id: "mem-a11y",
        title: "Accessibility & Forced-Colors",
        updatedAt: "2026-12-05",
        content: "Ensure every interactive control has keyboard focus-visible rings and explicit forced-colors borders.",
      },
    ],
    coachLessons: [
      {
        id: "lesson-mobile-wrap",
        title: "Prevent horizontal overflow on 360px viewports",
        source: "Coach Loop L2 · UI Regression #412",
        rationale: "Fixed min-width grid columns caused horizontal scrolling on narrow mobile viewports.",
        proposedRule: "Default panel containers to flex-direction: column with min-width: 0 and wrap action bars.",
        status: "pending",
      },
      {
        id: "lesson-secret-redaction",
        title: "Never persist raw API keys in local config drafts",
        source: "Coach Loop L2 · Security Audit #389",
        rationale: "Env var names should be stored instead of raw bearer tokens.",
        proposedRule: "Store only environment variable references (e.g. $OPENROUTER_API_KEY) in persisted presets.",
        status: "pending",
      },
    ],
    mcpServers: [
      {
        id: "mcp-local-gpu",
        name: "Local GPU (Bonsai)",
        category: "local_gpu",
        transport: "stdio",
        endpoint: "bonsai-mcp",
        args: ["--local-gpu"],
        tools: ["bonsai_prompt", "bonsai_status", "bonsai_start"],
        enabled: true,
      },
      {
        id: "mcp-remote-ci",
        name: "Remote Linux CI",
        category: "remote_ci",
        transport: "http",
        endpoint: "http://127.0.0.1:8788/mcp",
        tools: ["ci_logs", "ci_rerun", "runner_status"],
        enabled: true,
      },
      {
        id: "mcp-github-collab",
        name: "GitHub & Collab",
        category: "github_collab",
        transport: "stdio",
        endpoint: "collab-mcp",
        args: ["--pinned", "N"],
        tools: ["collab_read", "collab_post", "roster_status"],
        enabled: true,
      },
      {
        id: "mcp-custom-http",
        name: "Custom Telemetry Endpoint",
        category: "custom",
        transport: "http",
        endpoint: "http://127.0.0.1:8787/mcp",
        tools: ["metrics_query", "health_ping"],
        enabled: false,
      },
    ],
  };
}

export type AgentBrainAction =
  | { type: "toggle_rule"; id: string }
  | { type: "add_rule"; rule: Omit<RuleEntry, "id"> }
  | { type: "update_rule"; id: string; patch: Partial<Omit<RuleEntry, "id">> }
  | { type: "remove_rule"; id: string }
  | { type: "update_personality"; patch: Partial<PersonalityConfig> }
  | { type: "toggle_agent_file"; id: string }
  | { type: "add_agent_file"; agent: Omit<AgentFileEntry, "id"> }
  | { type: "update_agent_file"; id: string; patch: Partial<Omit<AgentFileEntry, "id">> }
  | { type: "remove_agent_file"; id: string }
  | { type: "load_agent_files"; files: AgentFileEntry[] }
  | { type: "load_skills"; skills: SkillEntry[] }
  | { type: "toggle_skill"; id: string }
  | { type: "update_memory_note"; id: string; title: string; content: string; updatedAt?: string }
  | { type: "add_memory_note"; title: string; content: string; updatedAt?: string }
  | { type: "set_coach_lesson_status"; id: string; status: CoachLessonStatus }
  | { type: "toggle_mcp_server"; id: string }
  | { type: "add_mcp_server"; server: Omit<McpServerEntry, "id"> }
  | { type: "reset_defaults" };

function nextId(prefix: string, existingIds: string[]): string {
  const used = new Set(existingIds);
  let idx = existingIds.length + 1;
  while (used.has(`${prefix}-${idx}`)) idx += 1;
  return `${prefix}-${idx}`;
}

export function agentBrainReducer(state: AgentBrainState, action: AgentBrainAction): AgentBrainState {
  switch (action.type) {
    case "toggle_rule":
      return {
        ...state,
        rules: state.rules.map((r) => (r.id === action.id ? { ...r, enabled: !r.enabled } : r)),
      };
    case "add_rule": {
      const title = action.rule.title.trim();
      const content = action.rule.content.trim();
      if (!title || !content) return state;
      const id = nextId("rule", state.rules.map((r) => r.id));
      const sourceFile = action.rule.sourceFile.trim() || "custom.md";
      return {
        ...state,
        rules: [...state.rules, { ...action.rule, id, title, content, sourceFile }],
      };
    }
    case "update_rule":
      return {
        ...state,
        rules: state.rules.map((r) => {
          if (r.id !== action.id) return r;
          const nextTitle = action.patch.title !== undefined ? action.patch.title.trim() : r.title;
          const nextContent = action.patch.content !== undefined ? action.patch.content.trim() : r.content;
          if (!nextTitle || !nextContent) return r;
          return {
            ...r,
            ...action.patch,
            title: nextTitle,
            content: nextContent,
            sourceFile: action.patch.sourceFile !== undefined ? action.patch.sourceFile.trim() || r.sourceFile : r.sourceFile,
          };
        }),
      };
    case "remove_rule":
      return { ...state, rules: state.rules.filter((r) => r.id !== action.id) };

    case "update_personality":
      return { ...state, personality: { ...state.personality, ...action.patch } };

    case "toggle_agent_file":
      return {
        ...state,
        agentFiles: state.agentFiles.map((a) => (a.id === action.id ? { ...a, enabled: !a.enabled } : a)),
      };
    case "add_agent_file": {
      const name = action.agent.name.trim();
      const role = action.agent.role.trim();
      if (!name || !role) return state;
      const id = nextId("agent", state.agentFiles.map((a) => a.id));
      const slug = name.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "") || id;
      const filePath = action.agent.filePath.trim() || `.agents/${slug}.md`;
      const modelPin = action.agent.modelPin.trim() || "inherit";
      return {
        ...state,
        agentFiles: [
          ...state.agentFiles,
          { ...action.agent, id, name, role, filePath, modelPin, instructions: action.agent.instructions.trim() },
        ],
      };
    }
    case "update_agent_file":
      return {
        ...state,
        agentFiles: state.agentFiles.map((a) => {
          if (a.id !== action.id) return a;
          const name = action.patch.name !== undefined ? action.patch.name.trim() : a.name;
          const role = action.patch.role !== undefined ? action.patch.role.trim() : a.role;
          if (!name || !role) return a;
          return {
            ...a,
            ...action.patch,
            name,
            role,
            filePath: action.patch.filePath !== undefined ? action.patch.filePath.trim() || a.filePath : a.filePath,
            modelPin: action.patch.modelPin !== undefined ? action.patch.modelPin.trim() || "inherit" : a.modelPin,
            instructions: action.patch.instructions !== undefined ? action.patch.instructions.trim() : a.instructions,
          };
        }),
      };
    case "remove_agent_file":
      return { ...state, agentFiles: state.agentFiles.filter((a) => a.id !== action.id) };

    case "load_agent_files": {
      const loaded = new Map(action.files.map((file) => [file.id, file]));
      return { ...state, agentFiles: state.agentFiles.map((a) => loaded.get(a.id) ?? a) };
    }
    case "load_skills":
      return { ...state, skills: action.skills };
    case "toggle_skill":
      return { ...state, skills: state.skills.map((s) => (s.id === action.id ? { ...s, enabled: !s.enabled } : s)) };

    case "update_memory_note": {
      const title = action.title.trim();
      const content = action.content.trim();
      if (!title || !content) return state;
      const updatedAt = action.updatedAt ?? new Date().toISOString().slice(0, 10);
      return {
        ...state,
        memoryNotes: state.memoryNotes.map((m) => (m.id === action.id ? { ...m, title, content, updatedAt } : m)),
      };
    }
    case "add_memory_note": {
      const title = action.title.trim();
      const content = action.content.trim();
      if (!title || !content) return state;
      const id = nextId("mem", state.memoryNotes.map((m) => m.id));
      const updatedAt = action.updatedAt ?? new Date().toISOString().slice(0, 10);
      return {
        ...state,
        memoryNotes: [...state.memoryNotes, { id, title, content, updatedAt }],
      };
    }

    case "set_coach_lesson_status":
      return {
        ...state,
        coachLessons: state.coachLessons.map((l) => (l.id === action.id ? { ...l, status: action.status } : l)),
      };

    case "toggle_mcp_server":
      return {
        ...state,
        mcpServers: state.mcpServers.map((m) => {
          if (m.id !== action.id) return m;
          return { ...m, enabled: !m.enabled };
        }),
      };
    case "add_mcp_server": {
      const ids = state.mcpServers.map((m) => m.id);
      const id = deriveMcpServerId(action.server.name, ids, () => nextId("mcp", ids), SAMPLE_MCP_IDS);
      const server = parseMcpServer({ ...action.server, id }, false);
      return server ? { ...state, mcpServers: [...state.mcpServers, server] } : state;
    }

    case "reset_defaults":
      return createDefaultAgentBrainState();
  }
}

export function getBrowserStorage(): StorageLike | null {
  try {
    if (typeof globalThis !== "undefined" && "localStorage" in globalThis && globalThis.localStorage) {
      return globalThis.localStorage as StorageLike;
    }
  } catch {
    return null;
  }
  return null;
}

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

const CREDENTIAL_FIELD = /^(?:.*(?:key|token|secret|password|credential|authorization|signature|bearer)|auth|passwd|sig)$/i;
const CREDENTIAL_FLAG = /^(?:.*(?:key|token|secret|password|credential|authorization|signature|bearer)|(?:proxy)?users?|(?:proxy)?username|headers?|auth|passwd|sig)$/i;
const CREDENTIAL_ERROR = "Remove inline credentials and use a host credential reference.";
const SAFE_MCP_ID = /^[a-zA-Z0-9_-]{1,64}$/;
const RESERVED_MCP_IDS = new Set(["__proto__", "constructor", "prototype"]);

export function isSafeMcpId(id: unknown): id is string {
  return typeof id === "string" && SAFE_MCP_ID.test(id) && !RESERVED_MCP_IDS.has(id);
}

function credentialField(name: string): boolean {
  return CREDENTIAL_FIELD.test(name.replace(/[^a-z0-9]/gi, ""));
}

function credentialFlag(name: string): boolean {
  return CREDENTIAL_FLAG.test(name.replace(/[^a-z0-9]/gi, ""));
}

function isStdioCredentialArg(arg: string): boolean {
  const trimmed = arg.trim();
  if (!trimmed) return false;
  if (/^-(?:u|H)(?:$|[=:])/.test(trimmed) || /^-u[^-\s]+:/.test(trimmed) || /^-H[^-\s]*:/.test(trimmed)) {
    return true;
  }
  const flagMatch = trimmed.match(/^--?([a-zA-Z][\w-]*)(?:$|[=:])/);
  if (flagMatch && credentialFlag(flagMatch[1])) {
    return true;
  }
  const assignMatch = trimmed.match(/^([a-zA-Z][\w-]*)=/);
  if (assignMatch && credentialFlag(assignMatch[1])) {
    return true;
  }
  return false;
}

export function containsMcpCredentials(value: string): boolean {
  const decoded = value.replace(/%([a-f0-9]{2})/gi, (_, hex: string) => String.fromCharCode(parseInt(hex, 16)));
  if (/\bbearer\s+\S|\b(?:sk-|gh[pousr]_|github_pat_|xox[baprs]-|AIza)[A-Za-z0-9_-]{8,}/i.test(decoded)) {
    return true;
  }
  if (
    /(?:^|[\s"'])-(?:u|H)(?:[=:]|\s+\S|$)/.test(decoded) ||
    /(?:^|[\s"'])-u[^-\s]+:/.test(decoded) ||
    /(?:^|[\s"'])-H[^-\s]*:/.test(decoded)
  ) {
    return true;
  }
  for (const match of decoded.matchAll(/(?:^|[\s"'])--?([a-zA-Z][\w-]*)(?:[=:]|\s+\S|$)/g)) {
    if (credentialFlag(match[1])) return true;
  }
  for (const match of decoded.matchAll(/(?:^|[\s"'?&,])([\w-]+)\s*=/g)) {
    if (credentialFlag(match[1])) return true;
  }
  for (const match of decoded.matchAll(/(?:^|[\s"'?&,])(?:--?)?([\w-]+)\s*(?:[=:]|(?=\s+\S))/g)) {
    if (credentialField(match[1])) return true;
  }
  for (const match of value.matchAll(/https?:\/\/[^\s"'<>]+/gi)) {
    try {
      const url = new URL(match[0]);
      if (url.username || url.password || [...url.searchParams.keys()].some(credentialField)) return true;
    } catch {
      // The URL field is validated independently before a draft can be saved.
    }
  }
  return false;
}

export function validateMcpDraft(server: Omit<McpServerEntry, "id">): string | null {
  const { name, transport, endpoint, args = [], tools, credentialRef } = server;
  if (!name.trim()) return "Enter a server name.";
  if (slugifyMcpServerName(name) === null) {
    return "Enter a server name containing ASCII letters, digits, underscores, or hyphens.";
  }
  if ([name, endpoint, args.join("\n"), ...tools, credentialRef ?? ""].some(containsMcpCredentials)) {
    return CREDENTIAL_ERROR;
  }
  if (credentialRef && !/^[a-z0-9][a-z0-9._/-]{0,127}$/i.test(credentialRef.trim())) {
    return "Use a host reference name such as staging/mcp.";
  }
  if (transport === "http") {
    try {
      const url = new URL(endpoint);
      if (!/^https?:\/\//i.test(endpoint) || !["http:", "https:"].includes(url.protocol) || args.length) {
        return "Enter an HTTP(S) URL with no stdio arguments.";
      }
      if (url.username || url.password || [...url.searchParams.keys()].some(credentialField)) {
        return CREDENTIAL_ERROR;
      }
    } catch {
      return "Enter an HTTP(S) URL.";
    }
  } else {
    const executable = endpoint.trim();
    if (
      !/^(?:[\w./\\-]+|(?:[a-z]:[\\/]|\/)[\w ./\\-]+)$/i.test(executable) ||
      executable.startsWith("-") || /[\x00-\x1f\x7f]/.test(endpoint)
    ) {
      return "Enter one executable. Put arguments in the separate field.";
    }
    if (args.some((arg) => !arg.trim() || /[\x00-\x1f\x7f]/.test(arg))) {
      return "Enter one argument per line, with no control characters.";
    }
    if (args.some(isStdioCredentialArg)) return CREDENTIAL_ERROR;
  }
  return null;
}

function parseMcpServer(value: unknown, migrate: boolean): McpServerEntry | null {
  if (!isObject(value)) return null;
  const { id, name, category, transport, endpoint, enabled, tools, args, credentialRef } = value;
  if (
    !isSafeMcpId(id) || typeof name !== "string" ||
    !isOneOf(category, ["local_gpu", "remote_ci", "github_collab", "custom"]) ||
    !isOneOf(transport, ["stdio", "http"]) ||
    typeof endpoint !== "string" || typeof enabled !== "boolean" || !isStringArray(tools) ||
    (args !== undefined && !isStringArray(args)) ||
    (credentialRef !== undefined && typeof credentialRef !== "string") ||
    ("status" in value && !isOneOf(value.status, ["connected", "standby", "disabled"]))
  ) return null;

  const server: McpServerEntry = {
    id, name: name.trim(), category, transport, endpoint: endpoint.trim(), enabled,
    tools: [...new Set(tools.map((tool) => tool.trim()).filter(Boolean))],
    credentialRef: credentialRef?.trim() || undefined,
  };
  if (args !== undefined) server.args = args.map((arg) => arg.trim());
  // Old unquoted stdio commands used a single field. Only migrate unambiguous argv.
  if (migrate && transport === "stdio" && args === undefined && validateMcpDraft(server)) {
    if (containsMcpCredentials(endpoint) || /["'|;&$<>`]/.test(endpoint)) return null;
    const [executable, ...legacyArgs] = endpoint.trim().split(/ +/);
    server.endpoint = executable;
    server.args = legacyArgs;
  }
  return validateMcpDraft(server) ? null : server;
}

export function confirmedMcpStatuses(servers: readonly McpServerEntry[], result: unknown): McpStatusById {
  if (!isObject(result)) return {};
  const statuses = new Map<string, McpStatus>();
  for (const server of servers) {
    if (!isSafeMcpId(server.id)) continue;
    const status = result[server.id];
    if (!Object.prototype.hasOwnProperty.call(result, server.id)) continue;
    if (server.enabled && (status === "connected" || status === "standby")) statuses.set(server.id, status);
    if (!server.enabled && status === "disabled") statuses.set(server.id, status);
  }
  return Object.fromEntries(statuses);
}

export function safeMcpServers(values: readonly McpServerEntry[]): McpServerEntry[] {
  return readRecords(values, [], (value) => parseMcpServer(value, false));
}

function isOneOf<T extends string>(value: unknown, options: readonly T[]): value is T {
  return options.some((option) => option === value);
}

function isStringArray(value: unknown): value is string[] {
  return Array.isArray(value) && value.every((item) => typeof item === "string");
}

function textRecord<K extends string>(value: unknown, keys: readonly K[]): value is Record<string, unknown> & Record<K, string> {
  return isObject(value) && keys.every((key) => typeof value[key] === "string");
}

function readRecords<T extends { id: string }>(
  value: unknown,
  fallback: T[],
  parse: (value: unknown) => T | null,
): T[] {
  if (!Array.isArray(value)) return fallback;
  const entries = new Map<string, T>();
  for (const item of value) {
    const entry = parse(item);
    if (entry?.id.trim() && !entries.has(entry.id)) entries.set(entry.id, entry);
  }
  return [...entries.values()];
}

export function loadAgentBrainState(storage: StorageLike | null = getBrowserStorage()): AgentBrainState {
  const defaults = createDefaultAgentBrainState();
  if (!storage) return defaults;
  try {
    const raw = storage.getItem(AGENT_BRAIN_STORAGE_KEY);
    if (!raw) return defaults;
    const parsed: unknown = JSON.parse(raw);
    if (!isObject(parsed) || parsed.version !== 1) return defaults;
    const personality = isObject(parsed.personality) ? parsed.personality : {};
    return {
      version: 1,
      rules: readRecords(parsed.rules, defaults.rules, (value) => {
        if (!isObject(value)) return null;
        const { scope, category, enabled } = value;
        if (!textRecord(value, ["id", "title", "sourceFile", "content"]) ||
          !isOneOf(scope, ["global", "project"]) || !isOneOf(category, ["standing", "never_do", "custom"]) ||
          typeof enabled !== "boolean") return null;
        const { id, title, sourceFile, content } = value;
        return { id, title, sourceFile, content, scope, category, enabled };
      }),
      personality: {
        persona: isOneOf(personality.persona, PERSONA_META.map(({ id }) => id)) ? personality.persona : defaults.personality.persona,
        verbosity: isOneOf(personality.verbosity, VERBOSITY_META.map(({ id }) => id)) ? personality.verbosity : defaults.personality.verbosity,
        quietByDefault: typeof personality.quietByDefault === "boolean" ? personality.quietByDefault : defaults.personality.quietByDefault,
        parallelWorkOnRapidMessages: typeof personality.parallelWorkOnRapidMessages === "boolean"
          ? personality.parallelWorkOnRapidMessages : defaults.personality.parallelWorkOnRapidMessages,
        customInstructions: typeof personality.customInstructions === "string" ? personality.customInstructions : defaults.personality.customInstructions,
      },
      agentFiles: readRecords(parsed.agentFiles, defaults.agentFiles, (value) => {
        if (!isObject(value)) return null;
        const { workspaceMode, enabled } = value;
        if (!textRecord(value, ["id", "name", "filePath", "role", "modelPin", "instructions"]) ||
          !isOneOf(workspaceMode, WORKSPACE_MODES.map(({ id }) => id)) || typeof enabled !== "boolean") return null;
        const { id, name, filePath, role, instructions } = value;
        // Drafts saved by older builds still hold the retired pin of this sample.
        const modelPin = id === "agent-reviewer" && value.modelPin === "claude-opus-4-6" ? "inherit" : value.modelPin;
        return { id, name, filePath, role, modelPin, instructions, workspaceMode, enabled };
      }),
      skills: readRecords(parsed.skills, defaults.skills, (value) => {
        if (!isObject(value) || !textRecord(value, ["id", "name", "path", "triggerDescription"]) ||
          typeof value.enabled !== "boolean") return null;
        const { id, name, path, triggerDescription, enabled, trustTier } = value;
        if (!isSkillTrustTier(trustTier)) return null;
        return { id, name, path, triggerDescription, enabled, ...(trustTier === undefined ? {} : { trustTier }) };
      }),
      memoryNotes: readRecords(parsed.memoryNotes, defaults.memoryNotes, (value) => {
        if (!textRecord(value, ["id", "title", "updatedAt", "content"])) return null;
        const { id, title, updatedAt, content } = value;
        return { id, title, updatedAt, content };
      }),
      coachLessons: readRecords(parsed.coachLessons, defaults.coachLessons, (value) => {
        if (!isObject(value) || !textRecord(value, ["id", "title", "source", "rationale", "proposedRule"]) ||
          !isOneOf(value.status, ["pending", "approved", "rejected"])) return null;
        const { id, title, source, rationale, proposedRule, status } = value;
        return { id, title, source, rationale, proposedRule, status };
      }),
      mcpServers: readRecords(parsed.mcpServers, defaults.mcpServers, (value) => parseMcpServer(value, true)),
    };
  } catch {
    return defaults;
  }
}

// Demo entries may also be present in drafts saved before daemon integration.
export const SAMPLE_MCP_IDS = new Set(createDefaultAgentBrainState().mcpServers.map(({ id }) => id));

export function loadHostAgentBrainState(storage = getBrowserStorage()): AgentBrainState {
  const state = loadAgentBrainState(storage);
  const mcpServers = state.mcpServers.filter(({ id }) => !SAMPLE_MCP_IDS.has(id))
    .map((server) => ({ ...server, enabled: false }));
  return { ...state, mcpServers };
}

export function saveAgentBrainState(state: AgentBrainState, storage: StorageLike | null = getBrowserStorage()): boolean {
  if (!storage) return false;
  try {
    storage.setItem(AGENT_BRAIN_STORAGE_KEY, JSON.stringify({ ...state, mcpServers: safeMcpServers(state.mcpServers) }));
    return true;
  } catch {
    return false;
  }
}

export function buildRulesPreview(rules: RuleEntry[]): string {
  const active = rules.filter((r) => r.enabled);
  if (active.length === 0) return "# No active standing rules enabled.";
  const sections: string[] = [];
  const globalRules = active.filter((r) => r.scope === "global");
  const projectRules = active.filter((r) => r.scope === "project");
  if (globalRules.length > 0) {
    sections.push("## Global Rules");
    for (const r of globalRules) {
      const tag = r.category === "never_do" ? "[NEVER-DO]" : `[${r.sourceFile}]`;
      sections.push(`- ${tag} ${r.title}: ${r.content}`);
    }
  }
  if (projectRules.length > 0) {
    sections.push("## Project Rules");
    for (const r of projectRules) {
      const tag = r.category === "never_do" ? "[NEVER-DO]" : `[${r.sourceFile}]`;
      sections.push(`- ${tag} ${r.title}: ${r.content}`);
    }
  }
  return sections.join("\n");
}

export function buildPersonalityPreview(p: PersonalityConfig): string {
  const personaLabel = PERSONA_META.find((m) => m.id === p.persona)?.label ?? p.persona;
  const verbosityLabel = VERBOSITY_META.find((m) => m.id === p.verbosity)?.label ?? p.verbosity;
  const lines = [
    `Persona: ${personaLabel}`,
    `Verbosity: ${verbosityLabel}`,
    `Quiet-by-default: ${p.quietByDefault ? "ON" : "OFF"}`,
    `Parallel work on rapid messages: ${p.parallelWorkOnRapidMessages ? "ON" : "OFF"}`,
  ];
  if (p.customInstructions.trim()) {
    lines.push(`Instructions: ${p.customInstructions.trim()}`);
  }
  return lines.join("\n");
}
