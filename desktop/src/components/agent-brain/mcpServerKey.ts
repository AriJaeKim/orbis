import type { McpServerEntry, McpStatusById } from "./agentBrainState";

export const MCP_SERVER_NAME_PATTERN = /^[A-Za-z0-9_-]{1,64}$/;
const MAX_MCP_NAME_LEN = 64;
const SYNTHETIC_MCP_ID_PATTERN = /^mcp-\d+$/;
const RESERVED_MCP_NAMES = new Set(["__proto__", "constructor", "prototype"]);
const DEFAULT_SAMPLE_MCP_IDS: ReadonlySet<string> = new Set([
  "mcp-local-gpu",
  "mcp-remote-ci",
  "mcp-github-collab",
  "mcp-custom-http",
]);

export function isValidMcpServerName(value: string): boolean {
  return MCP_SERVER_NAME_PATTERN.test(value) && !RESERVED_MCP_NAMES.has(value);
}

export function slugifyMcpServerName(name: string): string | null {
  const trimmed = name.trim();
  if (isValidMcpServerName(trimmed)) return trimmed;
  const slug = trimmed
    .toLowerCase()
    .replace(/[^a-z0-9_-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, MAX_MCP_NAME_LEN);
  return isValidMcpServerName(slug) ? slug : null;
}

function isBlockedMcpId(id: string, used: ReadonlySet<string>): boolean {
  return used.has(id) || SYNTHETIC_MCP_ID_PATTERN.test(id) || !isValidMcpServerName(id);
}

export function deriveMcpServerId(
  name: string,
  existingIds: readonly string[],
  fallback: () => string,
  reservedIds: Iterable<string> = DEFAULT_SAMPLE_MCP_IDS,
): string {
  const base = slugifyMcpServerName(name);
  if (!base) return fallback();
  const used = new Set<string>([...existingIds, ...DEFAULT_SAMPLE_MCP_IDS, ...reservedIds]);
  if (!isBlockedMcpId(base, used)) return base;
  let suffixNum = 2;
  while (true) {
    const suffix = `-${suffixNum}`;
    let candidate = `${base.slice(0, MAX_MCP_NAME_LEN - suffix.length)}${suffix}`;
    if (SYNTHETIC_MCP_ID_PATTERN.test(candidate)) {
      const altSuffix = `-s${suffixNum}`;
      candidate = `${base.slice(0, MAX_MCP_NAME_LEN - altSuffix.length)}${altSuffix}`;
    }
    if (!isBlockedMcpId(candidate, used)) return candidate;
    suffixNum += 1;
  }
}

export function resolveMcpServerKey(server: Pick<McpServerEntry, "id" | "name">): string | null {
  if (SYNTHETIC_MCP_ID_PATTERN.test(server.id)) {
    return slugifyMcpServerName(server.name);
  }
  return isValidMcpServerName(server.id) ? server.id : null;
}

export function mcpApplyCaveat(
  servers: readonly McpServerEntry[],
  statuses: McpStatusById,
): string | undefined {
  const notes: string[] = [];
  if (servers.some((server) => server.enabled && server.transport === "http")) {
    notes.push("HTTP MCP servers stay local drafts; host Apply syncs enabled stdio servers only.");
  }
  if (servers.some((server) => !server.enabled && statuses[server.id] !== "disabled")) {
    notes.push("Disabling previously registered MCP servers is not synced by host Apply.");
  }
  if (servers.some((server) => server.enabled && server.transport === "stdio" && (Boolean(server.credentialRef) || server.tools.length > 0))) {
    notes.push("Credential references and tool lists stay local; only command and args are written.");
  }
  const hasOtherUnconfirmed = servers.some(
    (server) => server.enabled && server.transport === "stdio" && !Object.prototype.hasOwnProperty.call(statuses, server.id),
  );
  if (hasOtherUnconfirmed || (notes.length === 0 && Object.keys(statuses).length !== servers.length)) {
    notes.push("Awaiting host confirmation for some MCP servers.");
  }
  return notes.length > 0 ? notes.join(" ") : undefined;
}
