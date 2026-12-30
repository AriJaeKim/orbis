// Finds video, audio, SVG, PDF, HTML and document references, plus renderable fenced blocks.
// Raster images stay with transcriptImagePaths.ts.
import { isLocalReference, mediaKindOf, type MediaKind } from "./daemonMedia";

export interface MediaRef {
  kind: Exclude<MediaKind, "image"> | "code";
  path: string;
  line?: number;
}

export type BlockKind = "html" | "svg" | "markdown" | "csv" | "tsv" | "json" | "diff";
export type Segment =
  | { type: "text"; text: string }
  | { type: "block"; block: BlockKind; code: string; title?: string; height?: number };

const MAX_REFS = 12;
const MAX_LINE_CHARS = 8192;
const ROOT = /^(?:\/|[a-z]:\/|workspace:\/\/|%userprofile%\/)/i;
const OUTPUT = /^(?:output|media|artifacts|reports|scratch)\//i;
const TOKEN = /!?\[[^\[\]]*\]\(([^()]+)\)|`([^`]+)`|"([^"`]+)"|'([^'`]+)'/g;
const SOURCE_LINE = /^(.+\.[a-z0-9]{1,8}):([1-9]\d{0,6})(?::\d+)?$/i;
const FENCE = /^(`{3,}|~{3,})\s*([a-zA-Z0-9_+-]*)/;
const BLOCKS: Record<string, BlockKind> = {
  svg: "svg", md: "markdown", markdown: "markdown", csv: "csv", tsv: "tsv", json: "json", diff: "diff", patch: "diff",
};
// The canonical Orbis preview languages. A plain html fence is a code sample unless it carries the marker.
const PREVIEW_LANGS = new Set(["html-preview", "html-render", "orbis-visual", "orbis_html_preview", "orbis_html_render"]);
const PREVIEW_MARKER = /<!--\s*orbis_html_(?:preview|render)\s*-->/i;
const LEADING_MARKER = /^\s*<!--\s*orbis_html_(?:preview|render)\s*-->\s*</i;

/** The JSON form written by orbis_html_preview / orbis_html_render. */
function previewObject(raw: string): Segment | null {
  const text = raw.trim();
  if (!text.startsWith("{") || !text.endsWith("}") || !/orbis_html_(?:preview|render)/.test(text)) return null;
  try {
    const value = JSON.parse(text) as Record<string, unknown>;
    const marked = value.orbis_html_preview === true
      || value.type === "orbis_html_preview" || value.type === "orbis_html_render";
    if (!marked || typeof value.html !== "string") return null;
    const title = typeof value.title === "string" ? value.title.trim().slice(0, 80) : "";
    const height = typeof value.height === "number" && Number.isFinite(value.height)
      ? Math.min(720, Math.max(160, Math.round(value.height))) : undefined;
    return { type: "block", block: "html", code: value.html, title: title || "HTML Preview", height };
  } catch {
    return null;
  }
}

function fenced(lang: string, code: string): Segment | null {
  if (PREVIEW_LANGS.has(lang)) {
    return { type: "block", block: "html", code, title: lang === "orbis-visual" ? "Orbis Visual" : "HTML Preview" };
  }
  if (lang === "html") return PREVIEW_MARKER.test(code) ? { type: "block", block: "html", code, title: "HTML Preview" } : null;
  if (lang === "json" || lang === "") {
    const preview = previewObject(code);
    if (preview) return preview;
  }
  const block = BLOCKS[lang];
  return block ? { type: "block", block, code } : null;
}

/** A whole message that is itself a preview payload. */
function wholePreview(text: string): Segment | null {
  if (LEADING_MARKER.test(text)) return { type: "block", block: "html", code: text.trim(), title: "HTML Preview" };
  return previewObject(text);
}

function toRef(raw: string, explicit: boolean): MediaRef | null {
  let value = raw.trim().replace(/^<(.+)>$/, "$1").replace(/^file:\/\/\//i, "/");
  // A URL is a link, not a local file.
  if (/^[a-z][a-z0-9+.-]+:\/\//i.test(value) && !/^workspace:\/\//i.test(value)) return null;
  value = value.replace(/\\/g, "/").replace(/^\/(?=[a-z]:\/)/i, "").replace(/^\.\//, "");
  const located = SOURCE_LINE.exec(value);
  const path = located ? located[1] : value;
  if (!isLocalReference(path)) return null;
  const rooted = ROOT.test(path) || OUTPUT.test(path);
  if (located) {
    return rooted || path.includes("/") || explicit ? { kind: "code", path, line: Number(located[2]) } : null;
  }
  const kind = mediaKindOf(path);
  if (!kind || kind === "image" || !(rooted || explicit)) return null;
  return { kind, path };
}

/** References in prose. Fenced code never produces one. */
export function mediaRefs(text: string): MediaRef[] {
  const refs = new Map<string, MediaRef>();
  if (wholePreview(text)) return [];
  let fence = "";
  for (const line of text.split(/\r\n?|\n/)) {
    if (refs.size >= MAX_REFS) break;
    const part = line.trim().replace(/^(?:[-*+]|\d+\.)\s+/, "");
    const marker = FENCE.exec(part)?.[1];
    if (marker) {
      if (!fence) fence = marker;
      else if (marker.startsWith(fence)) fence = "";
      continue;
    }
    if (fence || !part || part.length > MAX_LINE_CHARS) continue;
    const bare = part.replace(/^attached file:\s*/i, "");
    const tokens = [...bare.matchAll(TOKEN)].map(match =>
      toRef(match[1] ?? match[2] ?? match[3] ?? match[4], match[1] !== undefined));
    if (!tokens.length) tokens.push(toRef(bare, bare !== part));
    for (const ref of tokens) {
      if (ref && refs.size < MAX_REFS) refs.set(ref.path + ":" + (ref.line ?? ""), ref);
    }
  }
  return [...refs.values()];
}

/** Lift closed preview/svg/md/csv/tsv/json/diff fences out of the text. An open fence stays as text. */
export function transcriptSegments(text: string): Segment[] {
  const whole = wholePreview(text);
  if (whole) return [whole];
  const lines = text.replace(/\r\n?/g, "\n").split("\n");
  const segments: Segment[] = [];
  let pending: string[] = [];
  const flush = () => {
    if (pending.some(line => line.trim())) segments.push({ type: "text", text: pending.join("\n") });
    pending = [];
  };
  for (let i = 0; i < lines.length; i++) {
    const open = FENCE.exec(lines[i]);
    if (!open) {
      pending.push(lines[i]);
      continue;
    }
    const [, marker, lang] = open;
    let end = i + 1;
    while (end < lines.length && !(lines[end].startsWith(marker) && /^[`~]+\s*$/.test(lines[end]))) end++;
    const segment = end < lines.length ? fenced(lang.toLowerCase(), lines.slice(i + 1, end).join("\n")) : null;
    if (segment) {
      flush();
      segments.push(segment);
    } else {
      pending.push(...lines.slice(i, end + 1));
    }
    i = end;
  }
  flush();
  return segments;
}
