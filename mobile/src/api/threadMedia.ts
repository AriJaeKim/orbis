import type { MediaKind } from '../generated/v1-lifecycle';
import { UNKNOWN } from './formatters';
import {
  ABSOLUTE_FILE_PATH, isBlockedPath, isValidWorkspaceRoot, LOCAL_MEDIA_PREFIX, MANAGED_UPLOAD_PREFIX,
  MAX_MEDIA_PATH_LENGTH, mediaBasename, normalizeLocalMediaPath, STANDALONE_PATH,
} from './threadImages';
export { isBlockedPath, isValidWorkspaceRoot };

export const MAX_CSV_ROWS = 200;
export const MAX_CSV_COLS = 24;
export const MAX_INLINE_HTML_BYTES = 2 * 1024 * 1024;
export const MAX_ATTACHMENTS_PER_MESSAGE = 16;
export const MAX_HTML_PREVIEWS_PER_MESSAGE = 8;
export const MAX_ARTIFACTS_PER_MESSAGE = 16;
export const MAX_LINKS_PER_MESSAGE = 16;
export const COLLAPSE_DEFAULT_LINE_COUNT = 30;
const MIN_VISUAL_HEIGHT_PX = 160;
const MAX_VISUAL_HEIGHT_PX = 720;

export type AttachmentMediaKind = 'video' | 'audio' | 'pdf' | 'svg';
export type ArtifactKind = 'markdown' | 'csv' | 'json' | 'diff' | 'code';
export interface MediaAttachmentRef { kind: AttachmentMediaKind; reference: string; path: string; label: string }
export interface HtmlPreviewRef { id: string; title: string; html?: string; path?: string; height?: number | null }
export interface ArtifactRef {
  id: string; kind: ArtifactKind; title: string; path?: string; root?: string;
  line?: number | null; inlineContent?: string;
}
export interface ExternalLinkRef { url: string; label: string }
export interface ThreadLinkRef { threadId: string; label: string; scheme?: 't3' | 'orbis' }
export interface MessageRichMedia {
  attachments: MediaAttachmentRef[]; htmlPreviews: HtmlPreviewRef[]; artifacts: ArtifactRef[];
  externalLinks: ExternalLinkRef[]; threadLinks: ThreadLinkRef[];
}
export interface MediaProbeResult {
  kind: MediaKind; mime: string; bytes: number; filename: string; rangeSupported: boolean;
  previewable: boolean; width: number | null; height: number | null; durationMs: number | null;
  pageCount: number | null; etag: string | null; refusalReason: string | null;
}
export interface HtmlPreviewPrepared {
  title: string; byteLen: number; srcdoc: string; source: string; csp: string; sandbox: string; warnings: string[];
}
export interface WorkspaceFileResult {
  root: string; path: string; size: number; binary: boolean; truncated: boolean; content: string; mime: string | null;
}
export interface CsvTable { headers: string[]; rows: string[][]; truncatedRows: boolean; truncatedCols: boolean }
export type DiffLineKind = 'add' | 'remove' | 'hunk' | 'meta' | 'context';
export interface DiffLine { kind: DiffLineKind; text: string }
export type MarkdownBlock =
  | { type: 'heading'; level: 1 | 2 | 3; text: string } | { type: 'code'; text: string }
  | { type: 'list'; items: string[] } | { type: 'paragraph'; text: string };

const VIDEO_EXT = /\.(?:mp4|m4v|webm|mov)$/i;
const AUDIO_EXT = /\.(?:mp3|wav|ogg|oga|opus|m4a)$/i;
const PDF_EXT = /\.pdf$/i;
const SVG_EXT = /\.svg$/i;
const ATTACHMENT_EXT = /\.(?:mp4|m4v|webm|mov|mp3|wav|ogg|oga|opus|m4a|pdf|svg)$/i;
const HTML_EXT = /\.html?$/i;
const DOC_EXT_LIST = [
  'md', 'mdx', 'markdown', 'csv', 'tsv', 'json', 'diff', 'patch', 'txt', 'rst', 'rs', 'py',
  '[cm]?[jt]sx?', 'css', 'toml', 'ya?ml', 'log', 'sql', 'sh', 'ps1', 'go', 'java', 'kt', 'swift',
  'c', 'cc', 'cpp', 'h', 'hpp', 'cs', 'rb', 'adoc',
];
const DOC_EXT = new RegExp(`\\.(?:${DOC_EXT_LIST.join('|')})$`, 'i');
const PROBE_EXTRA_EXT = [
  'png', 'jpe?g', 'gif', 'webp', 'svg', 'mp4', 'm4v', 'webm', 'mov',
  'mp3', 'wav', 'ogg', 'oga', 'opus', 'm4a', 'pdf', 'html?', 'zip',
];
const ANY_PROBE_EXT = new RegExp(`\\.(?:${[...PROBE_EXTRA_EXT, ...DOC_EXT_LIST].join('|')})$`, 'i');
const ATTACHMENT_UPLOAD_ID = /^att-[a-z0-9_-]{1,85}\.(?:svg|mp4|m4v|webm|mov|mp3|wav|ogg|oga|opus|m4a|pdf)$/i;
const ALL_UPLOAD_ID = /^att-[a-z0-9_-]{1,85}\.(?:png|jpe?g|gif|webp|svg|mp4|m4v|webm|mov|mp3|wav|ogg|oga|opus|m4a|pdf|txt|md|json|csv|zip)$/i;
const INLINE_TOKEN_RE = new RegExp([
  '(!?)\\[([^\\[\\]]*)\\]\\(((?:[^()]|\\([^()]*\\))+)\\)', '`([^`]+)`',
  '\\b((?:orbis|t3)-thread:\\/\\/[A-Za-z0-9._:-]+)', '\\bthread:([A-Za-z0-9._:-]+)',
  '\\b(https?:\\/\\/[^\\s<>"\']+)', '(?:^|\\s)"([^"`\\[]+)"', "(?:^|\\s)'([^'`\\[]+)'",
].join('|'), 'g');
const THREAD_ID_RE = /^[A-Za-z0-9][A-Za-z0-9._:-]{0,95}$/;
const PREVIEW_MARKER_RE = /^\s*(?:\uFEFF)?(?:<!--\s*orbis_html_(?:preview|render)\s*-->\s*)+/i;
const FULL_HTML_DOC_RE = /^\s*(?:\uFEFF)?(?:<!doctype\s+html\b|<html\b)/i;
const FRAGMENT_TAG_RE = /^<[a-z][a-z0-9-]*(?:[\s/>]|$)/i;

function trimBareUrl(raw: string): string {
  let url = raw.replace(/[.,;:!?]+$/, '');
  while (url.endsWith(')')) {
    const opens = (url.match(/\(/g) ?? []).length;
    const closes = (url.match(/\)/g) ?? []).length;
    if (closes > opens) url = url.slice(0, -1).replace(/[.,;:!?]+$/, '');
    else break;
  }
  return url;
}

export function formatExternalLinkLabel(url: string, rawLabel?: string): string {
  const safe = isSafeExternalUrl(url);
  const label = rawLabel?.trim() || '';
  if (!safe) return (label || url).slice(0, 80);
  const destHost = new URL(safe).host.toLowerCase();
  const display = label || safe;
  // Extraction and rendering both format links. Keep the host prefix stable.
  if (display === destHost || display.startsWith(`${destHost} (`)) return display.slice(0, 80);
  if (!display.includes('@') && (display === safe || display === url.trim())) {
    return display.slice(0, 80);
  }
  return `${destHost} (${display})`.slice(0, 80);
}

export function resolveThreadLinkId(
  link: Pick<ThreadLinkRef, 'threadId' | 'scheme'>,
  threads: readonly { id: string }[],
): string | null {
  const exact = threads.find(thread => thread.id === link.threadId);
  if (exact) return exact.id;
  if (link.scheme === 't3' && !link.threadId.startsWith('t3:')) {
    const prefixed = threads.find(thread => thread.id === 't3:' + link.threadId);
    if (prefixed) return prefixed.id;
  }
  return null;
}

export function attachmentKindForPath(path: string): AttachmentMediaKind | null {
  return VIDEO_EXT.test(path) ? 'video' : AUDIO_EXT.test(path) ? 'audio'
    : PDF_EXT.test(path) ? 'pdf' : SVG_EXT.test(path) ? 'svg' : null;
}

export function artifactKindForPath(path: string): ArtifactKind {
  return /\.(?:md|mdx|markdown)$/i.test(path) ? 'markdown' : /\.(?:csv|tsv)$/i.test(path) ? 'csv'
    : /\.json$/i.test(path) ? 'json' : /\.(?:diff|patch)$/i.test(path) ? 'diff' : 'code';
}

export function normalizeAttachmentPath(reference: string, markdown = false): string | null {
  const path = normalizeLocalMediaPath(reference, { markdown, extensionRe: ATTACHMENT_EXT, uploadIdRe: ATTACHMENT_UPLOAD_ID });
  return path && !isBlockedPath(path) ? path : null;
}

export function normalizeHtmlPath(reference: string, markdown = false): string | null {
  const path = normalizeLocalMediaPath(reference, { markdown, extensionRe: HTML_EXT });
  return path && !isBlockedPath(path) ? path : null;
}

export function normalizeProbePath(reference: string): string | null {
  const path = normalizeLocalMediaPath(reference, { markdown: false, extensionRe: ANY_PROBE_EXT, uploadIdRe: ALL_UPLOAD_ID });
  return path && !isBlockedPath(path) ? path : null;
}

export function parseDocumentPath(reference: string, markdown = false): {
  path: string; root?: string; line: number | null; kind: ArtifactKind;
} | null {
  if (!reference || reference.length > MAX_MEDIA_PATH_LENGTH) return null;
  let raw = reference.trim();
  let line: number | null = null;
  const lineMatch = /(?:#L([1-9]\d{0,7})(?:-L[1-9]\d{0,7})?|:([1-9]\d{0,7}))$/i.exec(raw);
  if (lineMatch) {
    line = Number(lineMatch[1] ?? lineMatch[2]);
    raw = raw.slice(0, lineMatch.index);
  }
  const normalized = normalizeLocalMediaPath(raw, { markdown, extensionRe: DOC_EXT });
  if (!normalized || isBlockedPath(normalized)) return null;
  const ws = /^workspace:\/\/([^/:]+)\/(.+)$/i.exec(normalized);
  return ws
    ? { root: ws[1], path: ws[2], line, kind: artifactKindForPath(ws[2]) }
    : { path: normalized, line, kind: artifactKindForPath(normalized) };
}

export function isSafeExternalUrl(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > MAX_MEDIA_PATH_LENGTH || /[\x00-\x1f\x7f\s]/.test(trimmed)) return null;
  try {
    const parsed = new URL(trimmed);
    return parsed.protocol === 'http:' || parsed.protocol === 'https:' ? parsed.toString() : null;
  } catch { return null; }
}

export function buildWebThreadUrl(serverUrl: string, threadId?: string): string | null {
  const safeBase = isSafeExternalUrl(serverUrl);
  if (!safeBase) return null;
  try {
    const url = new URL(safeBase);
    url.username = '';
    url.password = '';
    url.pathname = '/';
    url.search = '';
    url.hash = '';
    if (threadId && THREAD_ID_RE.test(threadId)) url.searchParams.set('thread', threadId);
    return url.toString();
  } catch { return null; }
}

function clampVisualHeight(raw: unknown): number | null {
  const value = Number(raw);
  return Number.isFinite(value) ? Math.max(MIN_VISUAL_HEIGHT_PX, Math.min(MAX_VISUAL_HEIGHT_PX, Math.round(value))) : null;
}

export function extractInlineHtmlSpec(lang: string, body: string): {
  html: string; title: string; height: number | null;
} | null {
  const low = lang.trim().toLowerCase();
  if (['html-preview', 'html-render', 'orbis-visual', 'orbis_html_preview', 'orbis_html_render'].includes(low)) {
    return { html: body, title: low === 'orbis-visual' ? 'Orbis Visual' : 'HTML Preview', height: null };
  }
  if (low === 'html' && /<!--\s*orbis_html_(?:preview|render)\s*-->/i.test(body)) {
    return { html: body, title: 'HTML Preview', height: null };
  }
  if ((low === 'json' || low === '') && (body.includes('orbis_html_preview') || body.includes('orbis_html_render'))) {
    try {
      const parsed = JSON.parse(body.trim()) as Record<string, unknown>;
      if (parsed && typeof parsed === 'object'
        && (parsed.orbis_html_preview === true || parsed.type === 'orbis_html_preview' || parsed.type === 'orbis_html_render')
        && typeof parsed.html === 'string') {
        const title = typeof parsed.title === 'string' && parsed.title.trim() ? parsed.title.trim().slice(0, 80) : 'HTML Preview';
        return { html: parsed.html, title, height: clampVisualHeight(parsed.height) };
      }
    } catch { /* Not valid preview JSON. */ }
  }
  return null;
}

export function prepareInlineHtmlCandidate(rawHtml: string): string {
  const cleaned = rawHtml.replace(PREVIEW_MARKER_RE, '');
  if (FULL_HTML_DOC_RE.test(cleaned)) return cleaned;
  if (FRAGMENT_TAG_RE.test(cleaned.trim())) {
    return '<!doctype html><html><head><meta charset="utf-8"></head><body>' + cleaned + '</body></html>';
  }
  return rawHtml;
}

export function extractMessageRichMedia(content: string, uploadIds: readonly string[] = []): MessageRichMedia {
  const attachments = new Map<string, MediaAttachmentRef>();
  const htmlPreviews = new Map<string, HtmlPreviewRef>();
  const artifacts = new Map<string, ArtifactRef>();
  const externalLinks = new Map<string, ExternalLinkRef>();
  const threadLinks = new Map<string, ThreadLinkRef>();

  const trimmed = content.trim();
  if (trimmed.startsWith('{') && trimmed.endsWith('}')
    && (trimmed.includes('orbis_html_preview') || trimmed.includes('orbis_html_render'))) {
    const spec = extractInlineHtmlSpec('json', trimmed);
    if (spec) {
      return {
        attachments: [], artifacts: [], externalLinks: [], threadLinks: [],
        htmlPreviews: [{ id: 'inline:0', title: spec.title, html: spec.html, height: spec.height }],
      };
    }
  }

  let folder = '';
  let waitingForFolder = false;
  let inlineHtmlIndex = 0;
  let inlineArtifactIndex = 0;

  function qualify(raw: string): string {
    const ref = raw.trim();
    if (!folder || ref.startsWith(LOCAL_MEDIA_PREFIX) || /[`"]/.test(ref)
      || /^(?:\/|[a-z]:[\\/]|workspace:\/\/|file:|%userprofile%[\\/]|https?:\/\/|uploads\/)/i.test(ref)) {
      return ref;
    }
    const relative = ref.replace(/^\.[\\/]/, '');
    return relative.startsWith(folder + '/') || relative.startsWith(folder + '\\') ? ref : folder + '/' + relative;
  }

  function addPathCandidate(raw: string, source: 'text' | 'attached' | 'link', label?: string) {
    const clean = raw.trim();
    if (!clean || (source === 'text' && !STANDALONE_PATH.test(clean) && !folder)) return;
    const markdown = source === 'link';
    const candidate = folder && !ABSOLUTE_FILE_PATH.test(clean) ? qualify(clean) : clean;
    const attPath = normalizeAttachmentPath(candidate, markdown);
    if (attPath) {
      const kind = attachmentKindForPath(attPath);
      if (kind && !attachments.has(attPath) && attachments.size < MAX_ATTACHMENTS_PER_MESSAGE) {
        attachments.set(attPath, { kind, reference: candidate, path: attPath, label: label || mediaBasename(attPath) });
      }
      return;
    }
    const htmlPath = normalizeHtmlPath(candidate, markdown);
    if (htmlPath) {
      if (!htmlPreviews.has('file:' + htmlPath) && htmlPreviews.size < MAX_HTML_PREVIEWS_PER_MESSAGE) {
        htmlPreviews.set('file:' + htmlPath, { id: 'file:' + htmlPath, title: label || mediaBasename(htmlPath), path: htmlPath });
      }
      return;
    }
    const doc = parseDocumentPath(candidate, markdown);
    if (!doc) return;
    const key = (doc.root ? doc.root + ':' : '') + doc.path + (doc.line ? ':' + doc.line : '');
    if (!artifacts.has(key) && artifacts.size < MAX_ARTIFACTS_PER_MESSAGE) {
      artifacts.set(key, {
        id: 'doc:' + key, kind: doc.kind, title: label || mediaBasename(doc.path),
        path: doc.path, root: doc.root, line: doc.line,
      });
    }
  }

  function addExternalLink(url: string, label?: string) {
    const safe = isSafeExternalUrl(url);
    if (safe && !externalLinks.has(safe) && externalLinks.size < MAX_LINKS_PER_MESSAGE) {
      externalLinks.set(safe, { url: safe, label: formatExternalLinkLabel(safe, label) });
    }
  }

  function addThreadLink(id: string, label?: string, scheme: 't3' | 'orbis' = 'orbis') {
    const clean = id.trim().replace(/[.,;:!?]+$/, '');
    const key = scheme + ':' + clean;
    if (THREAD_ID_RE.test(clean) && !threadLinks.has(key) && threadLinks.size < MAX_LINKS_PER_MESSAGE) {
      threadLinks.set(key, { threadId: clean, label: (label?.trim() || 'thread:' + clean).slice(0, 80), scheme });
    }
  }

  const lines = content.replace(/\r\n/g, '\n').split('\n');
  for (let i = 0; i < lines.length; i++) {
    const text = lines[i].trim().replace(/^(?:[-*+]|\d+\.)\s+/, '');
    const fenceMatch = /^(~{3,}|`{3,})(.*)$/.exec(text);
    if (fenceMatch) {
      folder = '';
      waitingForFolder = false;
      const marker = fenceMatch[1];
      const lang = fenceMatch[2].trim().split(/\s+/)[0]?.toLowerCase() ?? '';
      const bodyLines: string[] = [];
      for (i++; i < lines.length && !lines[i].trim().startsWith(marker); i++) bodyLines.push(lines[i]);
      const body = bodyLines.join('\n');
      const spec = extractInlineHtmlSpec(lang, body);
      if (spec && htmlPreviews.size < MAX_HTML_PREVIEWS_PER_MESSAGE) {
        const id = 'inline:' + (inlineHtmlIndex++);
        htmlPreviews.set(id, { id, title: spec.title, html: spec.html, height: spec.height });
      } else if ((lang === 'diff' || lang === 'patch') && body.trim() && artifacts.size < MAX_ARTIFACTS_PER_MESSAGE) {
        const id = 'inline-art:' + (inlineArtifactIndex++);
        artifacts.set(id, { id, kind: 'diff', title: 'Diff patch', inlineContent: body });
      } else if ((lang === 'csv' || lang === 'tsv') && bodyLines.filter(l => l.trim()).length >= 2 && artifacts.size < MAX_ARTIFACTS_PER_MESSAGE) {
        const id = 'inline-art:' + (inlineArtifactIndex++);
        artifacts.set(id, { id, kind: 'csv', title: lang.toUpperCase() + ' table', inlineContent: body });
      } else if (lang === 'json' && body.trim() && artifacts.size < MAX_ARTIFACTS_PER_MESSAGE) {
        try {
          const parsed = JSON.parse(body.trim());
          if (parsed && typeof parsed === 'object') {
            const id = 'inline-art:' + (inlineArtifactIndex++);
            artifacts.set(id, { id, kind: 'json', title: 'JSON data', inlineContent: body });
          }
        } catch { /* Ignore non-JSON fenced snippets. */ }
      }
      continue;
    }
    if (text.startsWith('#')) { folder = ''; waitingForFolder = false; }
    const dirLabel = /^(?:\*\*)?output (?:directory|folder)(?:\*\*)?:\s*(?:\*\*)?\s*(.*)$/i.exec(text);
    if (dirLabel || waitingForFolder) {
      const dir = (dirLabel ? dirLabel[1] : text).replace(/^(["'`])(.+)\1$/, '$2').replace(/[\\/]+$/, '');
      waitingForFolder = !dir;
      folder = STANDALONE_PATH.test(dir + '/') && !dir.startsWith(LOCAL_MEDIA_PREFIX) && dir.length < MAX_MEDIA_PATH_LENGTH ? dir : '';
      continue;
    }
    const attached = /^attached file:\s*/i.test(text);
    const bare = text.replace(/^attached file:\s*/i, '').replace(/^(["'`])((?:(?!\1).)+)\1$/, '$2');
    addPathCandidate(bare, attached ? 'attached' : 'text');

    for (const match of text.matchAll(INLINE_TOKEN_RE)) {
      if (match[3]) {
        const dest = match[3].trim().replace(/^<(.+)>$/, '$1');
        const linkLabel = match[2] || undefined;
        const threadUri = /^(orbis|t3)-thread:\/\/([A-Za-z0-9._:-]+)$/i.exec(dest);
        if (threadUri) addThreadLink(threadUri[2], linkLabel, threadUri[1].toLowerCase() as 't3' | 'orbis');
        else if (/^https?:\/\//i.test(dest)) addExternalLink(dest, linkLabel);
        else addPathCandidate(dest, 'link', linkLabel);
      } else if (match[4]) addPathCandidate(match[4], 'text');
      else if (match[5]) {
        const threadUri = /^(orbis|t3)-thread:\/\/([A-Za-z0-9._:-]+)$/i.exec(match[5]);
        if (threadUri) addThreadLink(threadUri[2], undefined, threadUri[1].toLowerCase() as 't3' | 'orbis');
      } else if (match[6]) addThreadLink(match[6], undefined, 'orbis');
      else if (match[7]) addExternalLink(trimBareUrl(match[7]));
      else if (folder) addPathCandidate(match[8] ?? match[9] ?? '', 'text');
    }
  }
  for (const id of uploadIds) {
    if (ATTACHMENT_UPLOAD_ID.test(id)) addPathCandidate(MANAGED_UPLOAD_PREFIX + id, 'attached');
  }
  return {
    attachments: [...attachments.values()], htmlPreviews: [...htmlPreviews.values()],
    artifacts: [...artifacts.values()], externalLinks: [...externalLinks.values()],
    threadLinks: [...threadLinks.values()],
  };
}

export function parseCsvTable(text: string, delimiter = ',', maxRows = MAX_CSV_ROWS, maxCols = MAX_CSV_COLS): CsvTable {
  const rawRows: string[][] = [];
  let row: string[] = [];
  let cell = '';
  let inQuotes = false;
  let truncatedRows = false;
  let truncatedCols = false;
  const maxTotalRows = maxRows + 1;
  const src = text.replace(/\r\n/g, '\n').replace(/\r/g, '\n');

  const pushCell = () => { if (row.length < maxCols) row.push(cell); else truncatedCols = true; cell = ''; };
  const commitRow = () => {
    if (!row.some(col => col.length > 0)) { row = []; return true; }
    if (rawRows.length < maxTotalRows) { rawRows.push(row); row = []; return true; }
    truncatedRows = true;
    row = [];
    return false;
  };
  for (let i = 0; i < src.length; i++) {
    const ch = src[i];
    if (inQuotes) {
      if (ch === '"' && src[i + 1] === '"') { cell += '"'; i++; }
      else if (ch === '"') inQuotes = false;
      else cell += ch;
    } else if (ch === '"' && cell === '') inQuotes = true;
    else if (ch === delimiter) pushCell();
    else if (ch === '\n') { pushCell(); if (!commitRow()) break; }
    else cell += ch;
  }
  if (!truncatedRows && (cell.length > 0 || row.length > 0)) { pushCell(); commitRow(); }
  return rawRows.length
    ? { headers: rawRows[0], rows: rawRows.slice(1), truncatedRows, truncatedCols }
    : { headers: [], rows: [], truncatedRows: false, truncatedCols: false };
}

export function formatPrettyJson(text: string): { formatted: string; valid: boolean } {
  try { return { formatted: JSON.stringify(JSON.parse(text), null, 2), valid: true }; }
  catch { return { formatted: text, valid: false }; }
}

export function parseDiffLines(text: string): DiffLine[] {
  return text.replace(/\r\n/g, '\n').split('\n').map(line => ({
    kind: line.startsWith('@@') ? 'hunk' : /^(?:\+\+\+|---|diff |index )/.test(line) ? 'meta'
      : line.startsWith('+') ? 'add' : line.startsWith('-') ? 'remove' : 'context',
    text: line,
  }));
}

export function parseMarkdownBlocks(text: string): MarkdownBlock[] {
  const blocks: MarkdownBlock[] = [];
  const lines = text.replace(/\r\n/g, '\n').split('\n');
  for (let i = 0; i < lines.length;) {
    const trimmed = lines[i].trim();
    if (!trimmed) { i++; continue; }
    const fence = /^(~{3,}|`{3,})/.exec(trimmed)?.[1];
    if (fence) {
      const code: string[] = [];
      for (i++; i < lines.length && !lines[i].trim().startsWith(fence); i++) code.push(lines[i]);
      if (i < lines.length) i++;
      blocks.push({ type: 'code', text: code.join('\n') });
      continue;
    }
    const heading = /^(#{1,3})\s+(.+)$/.exec(trimmed);
    if (heading) { blocks.push({ type: 'heading', level: heading[1].length as 1 | 2 | 3, text: heading[2] }); i++; continue; }
    if (/^(?:[-*+]|\d+\.)\s+/.test(trimmed)) {
      const items: string[] = [];
      for (; i < lines.length && /^(?:[-*+]|\d+\.)\s+/.test(lines[i].trim()); i++) {
        items.push(lines[i].trim().replace(/^(?:[-*+]|\d+\.)\s+/, ''));
      }
      blocks.push({ type: 'list', items });
      continue;
    }
    const para: string[] = [];
    for (; i < lines.length && lines[i].trim() && !/^(?:~{3,}|`{3,}|#{1,3}\s+|(?:[-*+]|\d+\.)\s+)/.test(lines[i].trim()); i++) {
      para.push(lines[i]);
    }
    blocks.push({ type: 'paragraph', text: para.join('\n') });
  }
  return blocks;
}

/** 1024-based binary byte formatter (`B` / `KiB` / `MiB`, `.toFixed(1)`). Kept independent from desktop
 * `ragDirectoryModel.ts` (`KB`/`MB` + `sanitizeNonNegativeInt`): accepts finite `bytes >= 0` without integer
 * flooring and returns `UNKNOWN` for negative, non-finite, or nullish inputs. */
export function formatByteSize(bytes: number | null | undefined): string {
  if (typeof bytes !== 'number' || !Number.isFinite(bytes) || bytes < 0) return UNKNOWN;
  return bytes < 1024 ? bytes + ' B'
    : bytes < 1024 * 1024 ? (bytes / 1024).toFixed(1) + ' KiB'
      : (bytes / (1024 * 1024)).toFixed(1) + ' MiB';
}

export function formatDurationMs(ms: number | null | undefined): string {
  if (typeof ms !== 'number' || !Number.isFinite(ms) || ms <= 0) return UNKNOWN;
  const s = Math.round(ms / 1000);
  return Math.floor(s / 60) + ':' + String(s % 60).padStart(2, '0');
}

const REFUSAL_POLICY = 'Access blocked by daemon file policy.';
const REFUSAL_LARGE = 'File exceeds the daemon preview size limit.';
const REFUSAL_FORMAT = 'Unsupported media format or mismatched file header.';
const REFUSAL_VH = 'Refused: viewport height units (vh/dvh/lvh/svh) are disallowed in HTML previews.';
const REFUSAL_HTML = 'Refused: content is not a valid HTML document.';
const REFUSAL_NOT_FOUND = 'File not found in allowlisted workspace roots.';
const REFUSAL_BY_CODE: Record<string, string> = {
  media_denied: REFUSAL_POLICY, file_policy_blocked: REFUSAL_POLICY, blocked_path: REFUSAL_POLICY,
  blocked_file: REFUSAL_POLICY, symlink_blocked: REFUSAL_POLICY, path_escapes_root: REFUSAL_POLICY,
  media_too_large: REFUSAL_LARGE, payload_too_large: REFUSAL_LARGE,
  unsupported_media_type: REFUSAL_FORMAT, unsupported_preview: REFUSAL_FORMAT,
  viewport_height_unit: REFUSAL_VH, viewport_height_not_allowed: REFUSAL_VH,
  not_html_document: REFUSAL_HTML, invalid_html_document: REFUSAL_HTML,
  range_not_satisfiable: 'Requested byte range is outside the file bounds.',
  not_found: REFUSAL_NOT_FOUND, not_a_file: REFUSAL_NOT_FOUND, unknown_workspace_root: REFUSAL_NOT_FOUND,
};
const REFUSAL_BY_STATUS: Record<number, string> = {
  403: REFUSAL_POLICY, 404: REFUSAL_NOT_FOUND, 413: REFUSAL_LARGE, 415: REFUSAL_FORMAT,
  416: 'Requested byte range is outside the file bounds.',
};

export function mediaRefusalMessage(code: string | null | undefined, status?: number): string {
  return (code && REFUSAL_BY_CODE[code]) || (status !== undefined && REFUSAL_BY_STATUS[status])
    || 'Preview unavailable from the daemon.';
}
