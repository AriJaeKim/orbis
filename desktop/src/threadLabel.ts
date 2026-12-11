/**
 * Pure compact label formatter for thread pills, side-chat tabs, and subagent chips.
 * Keeps mobile headers and inline chips scannable while callers preserve full text in `title` tooltips.
 */

export const COMPACT_THREAD_LABEL_MAX_CHARS = 18;
export const COMPACT_THREAD_ID_SUFFIX_CHARS = 4;
export const COMPACT_LONG_HEX_MIN_LEN = 12;
export const COMPACT_ELLIPSIS = "…";
export const COMPACT_SUB_PREFIX = "Sub · ";
export const COMPACT_MAIN_PREFIX = "Main · ";

const T3_DELEGATE_ID_RE = /^t3del_([0-9a-f]+)$/i;
const MCP_LAUNCH_ID_RE = /^mcp:launch:([0-9a-f]+)$/i;
const RAW_HEX_ID_RE = new RegExp(`^(?:(?:thr|thread)[_-])?(?:0x)?([0-9a-f]{${COMPACT_LONG_HEX_MIN_LEN},})$`, "i");
const UUID_ID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

export interface CompactThreadLabelOptions {
  /** Hint that an unprefixed raw hex/UUID identifier belongs to a subagent/delegate. */
  isSubagent?: boolean;
  /** Maximum character length for human titles before truncating with `…`. */
  maxChars?: number;
}

function tailHex(hex: string): string {
  return hex.slice(-COMPACT_THREAD_ID_SUFFIX_CHARS).toLowerCase();
}

/**
 * Format a thread title or raw identifier into a compact mobile-safe label:
 * - `t3del_<hex>` -> `Sub · <4hex>`
 * - `mcp:launch:<hex>` -> `Main · <4hex>`
 * - Long raw hex IDs (>=12 hex chars) or UUIDs -> `Sub · <4hex>` (if `isSubagent`) or `Main · <4hex>`
 * - Human titles longer than `maxChars` (default 18) -> truncated with `…` (<= 18 chars total)
 */
export function formatCompactThreadLabel(
  raw: string | null | undefined,
  options: CompactThreadLabelOptions = {},
): string {
  if (typeof raw !== "string") return "";
  const normalized = raw.trim().replace(/\s+/g, " ");
  if (normalized.length === 0) return "";

  const t3DelMatch = T3_DELEGATE_ID_RE.exec(normalized);
  if (t3DelMatch) {
    return `${COMPACT_SUB_PREFIX}${tailHex(t3DelMatch[1])}`;
  }

  const mcpMatch = MCP_LAUNCH_ID_RE.exec(normalized);
  if (mcpMatch) {
    return `${COMPACT_MAIN_PREFIX}${tailHex(mcpMatch[1])}`;
  }

  const hexMatch = RAW_HEX_ID_RE.exec(normalized);
  if (hexMatch) {
    const prefix = options.isSubagent ? COMPACT_SUB_PREFIX : COMPACT_MAIN_PREFIX;
    return `${prefix}${tailHex(hexMatch[1])}`;
  }

  if (UUID_ID_RE.test(normalized)) {
    const hexOnly = normalized.replace(/-/g, "");
    const prefix = options.isSubagent ? COMPACT_SUB_PREFIX : COMPACT_MAIN_PREFIX;
    return `${prefix}${tailHex(hexOnly)}`;
  }

  const maxChars =
    typeof options.maxChars === "number" && Number.isFinite(options.maxChars) && options.maxChars >= 1
      ? Math.floor(options.maxChars)
      : COMPACT_THREAD_LABEL_MAX_CHARS;

  if (normalized.length <= maxChars) {
    return normalized;
  }

  if (maxChars <= COMPACT_ELLIPSIS.length) {
    return COMPACT_ELLIPSIS;
  }

  const sliceLen = maxChars - COMPACT_ELLIPSIS.length;
  return `${normalized.slice(0, sliceLen).trimEnd()}${COMPACT_ELLIPSIS}`;
}
