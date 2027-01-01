// Pure data model, strict path/secret/dotfile sanitization, tree builder,
// search filter, and reducer for the Desktop RAG Directory Tree Explorer.

export type RagIndexStatus = "ready" | "indexing" | "stale" | "unavailable" | "error";

export interface RagChunkInput {
  id: string;
  heading?: string | null;
  lineRange?: string | null;
  tokenCount?: number | null;
  snippet?: string | null;
}

export interface RagDocumentInput {
  path: string;
  chunkCount?: number | null;
  byteSize?: number | null;
  language?: string | null;
  lastIndexedAt?: string | null;
  status?: RagIndexStatus | null;
  chunks?: readonly RagChunkInput[] | null;
}

export interface RagDirectorySummaryInput {
  repoLabel?: string | null;
  totalFolders?: number | null;
  totalDocs?: number | null;
  totalChunks?: number | null;
  indexStatus?: RagIndexStatus | null;
  lastIndexedAt?: string | null;
}

export type RagSanitizeRejectionReason =
  | "empty"
  | "control_chars"
  | "absolute_windows_path"
  | "absolute_posix_path"
  | "unc_path"
  | "path_traversal"
  | "dotfile_or_dotdir"
  | "secret_pattern"
  | "invalid_segment";

export type RagSanitizePathResult =
  | { ok: true; normalizedPath: string; segments: string[] }
  | { ok: false; reason: RagSanitizeRejectionReason };

export interface RagSanitizedChunk {
  id: string;
  heading: string | null;
  lineRange: string | null;
  tokenCount: number | null;
  snippet: string | null;
}

export interface RagFileEntry {
  id: string;
  name: string;
  path: string;
  folderPath: string;
  chunkCount: number | null;
  byteSize: number | null;
  language: string | null;
  lastIndexedAt: string | null;
  status: RagIndexStatus | null;
  chunks: RagSanitizedChunk[];
}

export interface RagFolderNode {
  kind: "folder";
  id: string;
  name: string;
  path: string;
  depth: number;
  docCount: number;
  chunkCount: number | null;
  folders: RagFolderNode[];
  files: RagFileEntry[];
}

export interface RagDirectorySummary {
  repoLabel: string | null;
  totalFolders: number | null;
  totalDocs: number | null;
  totalChunks: number | null;
  indexStatus: RagIndexStatus | null;
  lastIndexedAt: string | null;
  rejectedCount: number;
}

export interface RagDirectoryTree {
  rootFolders: RagFolderNode[];
  rootFiles: RagFileEntry[];
  allFolderPaths: string[];
  allFilePaths: string[];
  sanitizedDocs: RagFileEntry[];
  rejectedCount: number;
  rejectedReasons: Record<RagSanitizeRejectionReason, number>;
  summary: RagDirectorySummary;
  isUnavailable: boolean;
}

export interface RagFilteredTree {
  rootFolders: RagFolderNode[];
  rootFiles: RagFileEntry[];
  matchedDocs: number;
  matchedFolders: number;
  autoExpandedFolders: string[];
  hasActiveQuery: boolean;
}

export interface RagDirectoryState {
  expandedFolders: Record<string, boolean>;
  collapsedDuringSearch: Record<string, boolean>;
  allCollapsedDuringSearch: boolean;
  expandedFiles: Record<string, boolean>;
  selectedFilePath: string | null;
  searchQuery: string;
}

export type RagDirectoryAction =
  | { type: "toggle_folder"; path: string; isAutoExpanded?: boolean }
  | { type: "toggle_file"; path: string }
  | { type: "select_file"; path: string | null }
  | { type: "set_search"; query: string }
  | { type: "expand_all"; folderPaths: readonly string[] }
  | { type: "collapse_all" };

export const UNKNOWN_COUNT_DISPLAY = "—";
export const UNAVAILABLE_TEXT = "Unavailable";

const VALID_STATUSES: ReadonlySet<string> = new Set([
  "ready",
  "indexing",
  "stale",
  "unavailable",
  "error",
]);

// eslint-disable-next-line no-control-regex
const CONTROL_CHAR_RE = /[\u0000-\u001f\u007f]/;
const WINDOWS_DRIVE_RE = /(?:^|[\\/])[A-Za-z]:(?:[\\/]|$)/;
const WINDOWS_DRIVE_EMBEDDED_RE = /(?:^|[^A-Za-z0-9_])[A-Za-z]:[\\/]/;
const WINDOWS_DRIVE_PREFIX_RE = /^[A-Za-z]:/;
const UNC_PREFIX_RE = /^(?:\\\\|\/\/)/;
const UNC_HOST_PREFIX_RE = /^(?:\\\\|\/\/)[A-Za-z0-9._-]+(?:[\\/]|$)/;
const UNC_BACKSLASH_EMBEDDED_RE = /(?:^|[^\\])\\\\[A-Za-z0-9._-]+\\[^\s\\/]+/;
const UNC_SLASH_EMBEDDED_RE = /(?:^|[^A-Za-z0-9_:/\\])\/\/[A-Za-z0-9._-]+\/[^\s/]+/;
const POSIX_HOME_OR_SYS_RE =
  /(?:^|[\s"'`(=,;\[{])\/(?:Users|home|etc|var|root|tmp|private|opt|System|Volumes|Windows)\//i;
const INVALID_SEGMENT_CHAR_RE = /[:*?"<>|]/;

// Secret token detectors: case-sensitive AWS key prefixes (AKIA/ASIA),
// OpenAI-style sk- keys, GitHub PATs (ghp_/gho_/ghu_/ghs_/ghr_),
// Slack/Google/PEM/Bearer tokens.
const SECRET_PATTERNS: readonly RegExp[] = [
  /(?:AKIA|ASIA)/,
  /sk-[A-Za-z0-9_-]*/i,
  /gh[pousr]_[A-Za-z0-9_]*/,
  /(?:^|[^A-Za-z0-9])xox[baprs]-[A-Za-z0-9-]+/,
  /(?:^|[^A-Za-z0-9])AIza[0-9A-Za-z_-]{10,}/,
  /-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----/,
  /\bBearer\s+[A-Za-z0-9._~+/=-]{8,}/i,
];

const EXTENSION_LANGUAGE_MAP: Readonly<Record<string, string>> = {
  ts: "TypeScript",
  tsx: "TSX",
  js: "JavaScript",
  jsx: "JSX",
  mjs: "JavaScript",
  cjs: "JavaScript",
  py: "Python",
  rs: "Rust",
  go: "Go",
  md: "Markdown",
  mdx: "MDX",
  json: "JSON",
  toml: "TOML",
  yaml: "YAML",
  yml: "YAML",
  css: "CSS",
  scss: "SCSS",
  html: "HTML",
  sql: "SQL",
  sh: "Shell",
  ps1: "PowerShell",
  txt: "Text",
};

function emptyRejectionCounts(): Record<RagSanitizeRejectionReason, number> {
  return {
    empty: 0,
    control_chars: 0,
    absolute_windows_path: 0,
    absolute_posix_path: 0,
    unc_path: 0,
    path_traversal: 0,
    dotfile_or_dotdir: 0,
    secret_pattern: 0,
    invalid_segment: 0,
  };
}

export function containsSecretPattern(value: string): boolean {
  for (const pattern of SECRET_PATTERNS) {
    if (pattern.test(value)) return true;
  }
  return false;
}

export function containsAbsoluteHostPath(value: string): boolean {
  const trimmed = value.trim();
  if (
    WINDOWS_DRIVE_RE.test(value) ||
    WINDOWS_DRIVE_EMBEDDED_RE.test(value) ||
    WINDOWS_DRIVE_PREFIX_RE.test(trimmed)
  ) {
    return true;
  }
  if (
    UNC_HOST_PREFIX_RE.test(trimmed) ||
    UNC_BACKSLASH_EMBEDDED_RE.test(value) ||
    UNC_SLASH_EMBEDDED_RE.test(value)
  ) {
    return true;
  }
  if (POSIX_HOME_OR_SYS_RE.test(value)) {
    return true;
  }
  return false;
}

export function sanitizeRelativePath(rawPath: string): RagSanitizePathResult {
  if (typeof rawPath !== "string") {
    return { ok: false, reason: "empty" };
  }
  const trimmed = rawPath.trim();
  if (!trimmed) {
    return { ok: false, reason: "empty" };
  }
  if (CONTROL_CHAR_RE.test(trimmed)) {
    return { ok: false, reason: "control_chars" };
  }
  if (UNC_PREFIX_RE.test(trimmed)) {
    return { ok: false, reason: "unc_path" };
  }
  if (WINDOWS_DRIVE_PREFIX_RE.test(trimmed) || WINDOWS_DRIVE_RE.test(trimmed)) {
    return { ok: false, reason: "absolute_windows_path" };
  }
  if (trimmed.startsWith("/") || trimmed.startsWith("~") || POSIX_HOME_OR_SYS_RE.test(trimmed)) {
    return { ok: false, reason: "absolute_posix_path" };
  }
  if (containsSecretPattern(trimmed)) {
    return { ok: false, reason: "secret_pattern" };
  }

  const normalized = trimmed.replace(/\\/g, "/");
  if (normalized.startsWith("/") || normalized.endsWith("/")) {
    return { ok: false, reason: normalized.startsWith("/") ? "absolute_posix_path" : "invalid_segment" };
  }

  const rawSegments = normalized.split("/");
  const segments: string[] = [];

  for (const seg of rawSegments) {
    if (!seg) {
      return { ok: false, reason: "invalid_segment" };
    }
    if (seg === "..") {
      return { ok: false, reason: "path_traversal" };
    }
    if (seg.startsWith(".")) {
      return { ok: false, reason: "dotfile_or_dotdir" };
    }
    if (INVALID_SEGMENT_CHAR_RE.test(seg)) {
      return { ok: false, reason: "invalid_segment" };
    }
    if (containsSecretPattern(seg)) {
      return { ok: false, reason: "secret_pattern" };
    }
    segments.push(seg);
  }

  if (segments.length === 0) {
    return { ok: false, reason: "empty" };
  }

  return {
    ok: true,
    normalizedPath: segments.join("/"),
    segments,
  };
}

export function sanitizeDisplayText(
  raw: string | null | undefined,
  maxLength = 240,
): string | null {
  if (typeof raw !== "string") return null;
  const cleaned = raw.replace(/[\u0000-\u001f\u007f]+/g, " ").trim();
  if (!cleaned) return null;
  if (containsSecretPattern(cleaned)) return null;
  if (containsAbsoluteHostPath(cleaned)) return null;
  if (cleaned.length <= maxLength) return cleaned;
  return `${cleaned.slice(0, Math.max(1, maxLength - 1)).trimEnd()}…`;
}

export function sanitizeNonNegativeInt(value: number | null | undefined): number | null {
  if (typeof value !== "number" || !Number.isFinite(value) || value < 0) {
    return null;
  }
  return Math.floor(value);
}

export function sanitizeStatus(status: RagIndexStatus | null | undefined): RagIndexStatus | null {
  if (typeof status !== "string" || !VALID_STATUSES.has(status)) {
    return null;
  }
  return status;
}

export function inferLanguageFromFilename(filename: string): string | null {
  const dotIdx = filename.lastIndexOf(".");
  if (dotIdx <= 0 || dotIdx === filename.length - 1) return null;
  const ext = filename.slice(dotIdx + 1).toLowerCase();
  return EXTENSION_LANGUAGE_MAP[ext] ?? null;
}

export function formatCount(value: number | null | undefined): string {
  const valid = sanitizeNonNegativeInt(value);
  if (valid === null) return UNKNOWN_COUNT_DISPLAY;
  return valid.toLocaleString("en-US");
}

/**
 * Formats a byte count using 1024-based binary thresholds (`< 1024` -> `B`,
 * `< 1024 * 1024` -> `KB`, `>= 1024 * 1024` -> `MB` with `.toFixed(1)`).
 *
 * Intentionally independent from `mobile/src/api/threadMedia.ts`:
 * - Normalizes inputs via `sanitizeNonNegativeInt` (floors finite non-negative numbers
 *   to integers and returns `UNKNOWN_COUNT_DISPLAY` for negative, non-finite, or nullish inputs).
 * - Uses `"KB"` / `"MB"` unit labels and `UNKNOWN_COUNT_DISPLAY` (`"—"`) for unknown values.
 */
export function formatByteSize(bytes: number | null | undefined): string {
  const valid = sanitizeNonNegativeInt(bytes);
  if (valid === null) return UNKNOWN_COUNT_DISPLAY;
  if (valid < 1024) return `${valid} B`;
  if (valid < 1024 * 1024) return `${(valid / 1024).toFixed(1)} KB`;
  return `${(valid / (1024 * 1024)).toFixed(1)} MB`;
}

export function formatStatusLabel(status: RagIndexStatus | null | undefined): string {
  switch (status) {
    case "ready":
      return "Ready";
    case "indexing":
      return "Indexing";
    case "stale":
      return "Stale";
    case "error":
      return "Error";
    case "unavailable":
    default:
      return UNAVAILABLE_TEXT;
  }
}

export function formatOptionalText(value: string | null | undefined): string {
  const sanitized = sanitizeDisplayText(value);
  return sanitized ?? UNAVAILABLE_TEXT;
}

function compareAlpha(a: string, b: string): number {
  const cmp = a.toLowerCase().localeCompare(b.toLowerCase());
  return cmp !== 0 ? cmp : a.localeCompare(b);
}

function sanitizeChunks(chunks: readonly RagChunkInput[] | null | undefined, filePath: string): RagSanitizedChunk[] {
  if (!Array.isArray(chunks) || chunks.length === 0) return [];
  const out: RagSanitizedChunk[] = [];
  for (let i = 0; i < chunks.length; i += 1) {
    const raw = chunks[i];
    if (!raw || typeof raw !== "object") continue;
    const rawId = sanitizeDisplayText(raw.id, 80) ?? `${filePath}#${i + 1}`;
    out.push({
      id: rawId,
      heading: sanitizeDisplayText(raw.heading, 120),
      lineRange: sanitizeDisplayText(raw.lineRange, 40),
      tokenCount: sanitizeNonNegativeInt(raw.tokenCount),
      snippet: sanitizeDisplayText(raw.snippet, 260),
    });
  }
  return out;
}

interface MutableFolder {
  name: string;
  path: string;
  depth: number;
  folders: Map<string, MutableFolder>;
  files: RagFileEntry[];
}

function finalizeFolder(
  folder: MutableFolder,
  allFolderPaths: string[],
): RagFolderNode {
  allFolderPaths.push(folder.path);

  const childFolders = Array.from(folder.folders.values())
    .sort((a, b) => compareAlpha(a.name, b.name))
    .map((child) => finalizeFolder(child, allFolderPaths));

  const files = [...folder.files].sort((a, b) => compareAlpha(a.name, b.name));

  let docCount = files.length;
  let chunkSum = 0;
  let hasUnknownChunks = false;

  for (const file of files) {
    if (file.chunkCount === null) {
      hasUnknownChunks = true;
    } else {
      chunkSum += file.chunkCount;
    }
  }

  for (const child of childFolders) {
    docCount += child.docCount;
    if (child.chunkCount === null) {
      hasUnknownChunks = true;
    } else {
      chunkSum += child.chunkCount;
    }
  }

  return {
    kind: "folder",
    id: `folder:${folder.path}`,
    name: folder.name,
    path: folder.path,
    depth: folder.depth,
    docCount,
    chunkCount: docCount > 0 && !hasUnknownChunks ? chunkSum : docCount === 0 ? 0 : null,
    folders: childFolders,
    files,
  };
}

export function buildRagDirectoryTree(
  documents: readonly RagDocumentInput[] | null | undefined,
  summaryInput?: RagDirectorySummaryInput | null,
): RagDirectoryTree {
  const rejectedReasons = emptyRejectionCounts();

  if (documents === null || documents === undefined) {
    return {
      rootFolders: [],
      rootFiles: [],
      allFolderPaths: [],
      allFilePaths: [],
      sanitizedDocs: [],
      rejectedCount: 0,
      rejectedReasons,
      isUnavailable: true,
      summary: {
        repoLabel: sanitizeDisplayText(summaryInput?.repoLabel, 80),
        totalFolders: sanitizeNonNegativeInt(summaryInput?.totalFolders),
        totalDocs: sanitizeNonNegativeInt(summaryInput?.totalDocs),
        totalChunks: sanitizeNonNegativeInt(summaryInput?.totalChunks),
        indexStatus: sanitizeStatus(summaryInput?.indexStatus) ?? "unavailable",
        lastIndexedAt: sanitizeDisplayText(summaryInput?.lastIndexedAt, 64),
        rejectedCount: 0,
      },
    };
  }

  const rootFolderMap = new Map<string, MutableFolder>();
  const rootFiles: RagFileEntry[] = [];
  const seenPaths = new Set<string>();
  const sanitizedDocs: RagFileEntry[] = [];
  let rejectedCount = 0;

  for (const rawDoc of documents) {
    if (!rawDoc || typeof rawDoc !== "object") {
      rejectedCount += 1;
      rejectedReasons.empty += 1;
      continue;
    }
    const pathResult = sanitizeRelativePath(rawDoc.path);
    if (!pathResult.ok) {
      rejectedCount += 1;
      rejectedReasons[pathResult.reason] += 1;
      continue;
    }
    if (seenPaths.has(pathResult.normalizedPath)) {
      continue;
    }
    seenPaths.add(pathResult.normalizedPath);

    const { segments, normalizedPath } = pathResult;
    const fileName = segments[segments.length - 1];
    const folderSegments = segments.slice(0, -1);
    const folderPath = folderSegments.join("/");

    const entry: RagFileEntry = {
      id: `file:${normalizedPath}`,
      name: fileName,
      path: normalizedPath,
      folderPath,
      chunkCount: sanitizeNonNegativeInt(rawDoc.chunkCount),
      byteSize: sanitizeNonNegativeInt(rawDoc.byteSize),
      language: sanitizeDisplayText(rawDoc.language, 40) ?? inferLanguageFromFilename(fileName),
      lastIndexedAt: sanitizeDisplayText(rawDoc.lastIndexedAt, 64),
      status: sanitizeStatus(rawDoc.status),
      chunks: sanitizeChunks(rawDoc.chunks, normalizedPath),
    };

    sanitizedDocs.push(entry);

    if (folderSegments.length === 0) {
      rootFiles.push(entry);
    } else {
      let currentMap = rootFolderMap;
      let currentFolder: MutableFolder | null = null;
      let runningPath = "";
      for (let depth = 0; depth < folderSegments.length; depth += 1) {
        const seg = folderSegments[depth];
        runningPath = runningPath ? `${runningPath}/${seg}` : seg;
        let next = currentMap.get(seg);
        if (!next) {
          next = {
            name: seg,
            path: runningPath,
            depth,
            folders: new Map(),
            files: [],
          };
          currentMap.set(seg, next);
        }
        currentFolder = next;
        currentMap = next.folders;
      }
      if (currentFolder) {
        currentFolder.files.push(entry);
      }
    }
  }

  const allFolderPaths: string[] = [];
  const rootFolders = Array.from(rootFolderMap.values())
    .sort((a, b) => compareAlpha(a.name, b.name))
    .map((folder) => finalizeFolder(folder, allFolderPaths));

  rootFiles.sort((a, b) => compareAlpha(a.name, b.name));
  sanitizedDocs.sort((a, b) => compareAlpha(a.path, b.path));

  const allFilePaths = sanitizedDocs.map((d) => d.path);

  let computedChunks: number | null = 0;
  if (sanitizedDocs.length === 0) {
    computedChunks = 0;
  } else {
    let sum = 0;
    let anyUnknown = false;
    for (const doc of sanitizedDocs) {
      if (doc.chunkCount === null) {
        anyUnknown = true;
      } else {
        sum += doc.chunkCount;
      }
    }
    computedChunks = anyUnknown ? null : sum;
  }

  const hasExplicitFolders = summaryInput !== null && summaryInput !== undefined && "totalFolders" in summaryInput;
  const hasExplicitDocs = summaryInput !== null && summaryInput !== undefined && "totalDocs" in summaryInput;
  const hasExplicitChunks = summaryInput !== null && summaryInput !== undefined && "totalChunks" in summaryInput;
  const hasExplicitStatus =
    summaryInput !== null &&
    summaryInput !== undefined &&
    "indexStatus" in summaryInput &&
    summaryInput.indexStatus !== undefined;

  const summary: RagDirectorySummary = {
    repoLabel: sanitizeDisplayText(summaryInput?.repoLabel, 80),
    totalFolders: hasExplicitFolders
      ? sanitizeNonNegativeInt(summaryInput?.totalFolders)
      : allFolderPaths.length,
    totalDocs: hasExplicitDocs
      ? sanitizeNonNegativeInt(summaryInput?.totalDocs)
      : sanitizedDocs.length,
    totalChunks: hasExplicitChunks
      ? sanitizeNonNegativeInt(summaryInput?.totalChunks)
      : computedChunks,
    indexStatus: hasExplicitStatus
      ? sanitizeStatus(summaryInput?.indexStatus)
      : sanitizedDocs.length > 0
        ? "ready"
        : null,
    lastIndexedAt: sanitizeDisplayText(summaryInput?.lastIndexedAt, 64),
    rejectedCount,
  };

  return {
    rootFolders,
    rootFiles,
    allFolderPaths,
    allFilePaths,
    sanitizedDocs,
    rejectedCount,
    rejectedReasons,
    summary,
    isUnavailable: false,
  };
}

function matchesAllTokens(haystack: string, tokens: readonly string[]): boolean {
  const lower = haystack.toLowerCase();
  for (const token of tokens) {
    if (!lower.includes(token)) return false;
  }
  return true;
}

function fileMatchesQuery(file: RagFileEntry, tokens: readonly string[]): boolean {
  const parts = [file.path, file.name, file.language ?? ""];
  for (const chunk of file.chunks) {
    if (chunk.heading) parts.push(chunk.heading);
  }
  return matchesAllTokens(parts.join(" "), tokens);
}

function collectFolderPaths(folder: RagFolderNode, target: string[]): void {
  target.push(folder.path);
  for (const child of folder.folders) {
    collectFolderPaths(child, target);
  }
}

function filterFolderNode(
  folder: RagFolderNode,
  tokens: readonly string[],
  autoExpanded: string[],
): { node: RagFolderNode; matchedDocs: number; matchedFolders: number } | null {
  const folderMatchesDirectly = matchesAllTokens(folder.path, tokens);
  if (folderMatchesDirectly) {
    collectFolderPaths(folder, autoExpanded);
    const countSubtreeFolders = (n: RagFolderNode): number =>
      1 + n.folders.reduce((acc, c) => acc + countSubtreeFolders(c), 0);
    return {
      node: folder,
      matchedDocs: folder.docCount,
      matchedFolders: countSubtreeFolders(folder),
    };
  }

  const keptFolders: RagFolderNode[] = [];
  let matchedDocs = 0;
  let matchedFolders = 0;

  for (const child of folder.folders) {
    const res = filterFolderNode(child, tokens, autoExpanded);
    if (res) {
      keptFolders.push(res.node);
      matchedDocs += res.matchedDocs;
      matchedFolders += res.matchedFolders;
    }
  }

  const keptFiles = folder.files.filter((file) => fileMatchesQuery(file, tokens));
  matchedDocs += keptFiles.length;

  if (keptFolders.length === 0 && keptFiles.length === 0) {
    return null;
  }

  autoExpanded.push(folder.path);

  let chunkSum = 0;
  let anyUnknown = false;
  for (const file of keptFiles) {
    if (file.chunkCount === null) {
      anyUnknown = true;
    } else {
      chunkSum += file.chunkCount;
    }
  }
  for (const child of keptFolders) {
    if (child.chunkCount === null) {
      anyUnknown = true;
    } else {
      chunkSum += child.chunkCount;
    }
  }

  return {
    node: {
      ...folder,
      docCount: matchedDocs,
      chunkCount: matchedDocs > 0 && !anyUnknown ? chunkSum : null,
      folders: keptFolders,
      files: keptFiles,
    },
    matchedDocs,
    matchedFolders: matchedFolders + 1,
  };
}

export function filterRagDirectoryTree(
  tree: RagDirectoryTree,
  rawQuery: string,
): RagFilteredTree {
  const trimmed = rawQuery.trim();
  if (!trimmed) {
    return {
      rootFolders: tree.rootFolders,
      rootFiles: tree.rootFiles,
      matchedDocs: tree.sanitizedDocs.length,
      matchedFolders: tree.allFolderPaths.length,
      autoExpandedFolders: [],
      hasActiveQuery: false,
    };
  }

  const tokens = trimmed
    .toLowerCase()
    .split(/\s+/)
    .filter(Boolean);

  const autoExpandedFolders: string[] = [];
  const keptRootFolders: RagFolderNode[] = [];
  let matchedDocs = 0;
  let matchedFolders = 0;

  for (const folder of tree.rootFolders) {
    const res = filterFolderNode(folder, tokens, autoExpandedFolders);
    if (res) {
      keptRootFolders.push(res.node);
      matchedDocs += res.matchedDocs;
      matchedFolders += res.matchedFolders;
    }
  }

  const keptRootFiles = tree.rootFiles.filter((file) => fileMatchesQuery(file, tokens));
  matchedDocs += keptRootFiles.length;

  return {
    rootFolders: keptRootFolders,
    rootFiles: keptRootFiles,
    matchedDocs,
    matchedFolders,
    autoExpandedFolders,
    hasActiveQuery: true,
  };
}

function hasOwnFlag(map: Record<string, boolean>, key: string): boolean {
  return Object.prototype.hasOwnProperty.call(map, key) && Boolean(map[key]);
}

function setOwnFlag(map: Record<string, boolean>, key: string, value: boolean): void {
  Object.defineProperty(map, key, {
    value,
    enumerable: true,
    writable: true,
    configurable: true,
  });
}

export function isFolderExpanded(
  state: Pick<RagDirectoryState, "expandedFolders" | "collapsedDuringSearch" | "allCollapsedDuringSearch">,
  folderPath: string,
  autoExpandedSet: ReadonlySet<string>,
): boolean {
  if (hasOwnFlag(state.expandedFolders, folderPath)) {
    return true;
  }
  if (autoExpandedSet.has(folderPath)) {
    if (state.allCollapsedDuringSearch || hasOwnFlag(state.collapsedDuringSearch, folderPath)) {
      return false;
    }
    return true;
  }
  return false;
}

export function isFileExpanded(
  expandedFiles: Record<string, boolean>,
  filePath: string,
): boolean {
  return hasOwnFlag(expandedFiles, filePath);
}

export function createInitialRagDirectoryState(
  initialExpandedFolders: readonly string[] = [],
  initialQuery = "",
): RagDirectoryState {
  const expandedFolders: Record<string, boolean> = {};
  for (const path of initialExpandedFolders) {
    setOwnFlag(expandedFolders, path, true);
  }
  return {
    expandedFolders,
    collapsedDuringSearch: {},
    allCollapsedDuringSearch: false,
    expandedFiles: {},
    selectedFilePath: null,
    searchQuery: initialQuery,
  };
}

export function ragDirectoryReducer(
  state: RagDirectoryState,
  action: RagDirectoryAction,
): RagDirectoryState {
  switch (action.type) {
    case "toggle_folder": {
      const wasExpanded =
        hasOwnFlag(state.expandedFolders, action.path) ||
        (Boolean(action.isAutoExpanded) &&
          !state.allCollapsedDuringSearch &&
          !hasOwnFlag(state.collapsedDuringSearch, action.path));
      const next = !wasExpanded;
      const nextCollapsed: Record<string, boolean> = { ...state.collapsedDuringSearch };
      if (next) {
        delete nextCollapsed[action.path];
      } else if (action.isAutoExpanded) {
        setOwnFlag(nextCollapsed, action.path, true);
      }
      return {
        ...state,
        expandedFolders: {
          ...state.expandedFolders,
          [action.path]: next,
        },
        collapsedDuringSearch: nextCollapsed,
      };
    }
    case "toggle_file": {
      const next = !hasOwnFlag(state.expandedFiles, action.path);
      return {
        ...state,
        expandedFiles: {
          ...state.expandedFiles,
          [action.path]: next,
        },
        selectedFilePath: action.path,
      };
    }
    case "select_file":
      return {
        ...state,
        selectedFilePath: action.path,
      };
    case "set_search":
      if (action.query === state.searchQuery) {
        return state;
      }
      return {
        ...state,
        searchQuery: action.query,
        collapsedDuringSearch: {},
        allCollapsedDuringSearch: false,
      };
    case "expand_all": {
      const expandedFolders: Record<string, boolean> = {};
      for (const path of action.folderPaths) {
        setOwnFlag(expandedFolders, path, true);
      }
      return {
        ...state,
        expandedFolders,
        collapsedDuringSearch: {},
        allCollapsedDuringSearch: false,
      };
    }
    case "collapse_all":
      return {
        ...state,
        expandedFolders: {},
        collapsedDuringSearch: {},
        allCollapsedDuringSearch: state.searchQuery.trim().length > 0,
        expandedFiles: {},
      };
    default:
      return state;
  }
}
