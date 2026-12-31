import { invoke } from "@tauri-apps/api/core";
import { isLiveTauri } from "./api";
import { browserDaemonFetchJson, shouldUseBrowserDaemonTransport } from "./browserDaemonTransport";
import { V1_ROUTES } from "./generated/v1-client";
import { isObj } from "./daemonValues";
import { MAX_PREVIEW_CHARS } from "./previewSandbox";

export interface UploadedAttachment {
  upload_id: string;
  name: string;
  mime: string;
  bytes: number;
}

export type DaemonImageSource = { kind: "local" | "t3"; value: string };

// /v1/uploads/{id} is a managed file reference passed as the local media path.
const API_VERSION = "/v1";
export const MANAGED_UPLOAD_PREFIX = API_VERSION + "/uploads/";

// Match attachments_routes::resolve_upload_id and the daemon's distinct upload and read limits.
const MAX_UPLOAD_BYTES = 12 * 1024 * 1024;
export const MAX_IMAGE_BYTES = 15 * 1024 * 1024;
const MAX_IMAGE_BASE64_CHARS = 4 * Math.ceil(MAX_IMAGE_BYTES / 3);
const MAX_PATH_LENGTH = 4096;
const T3_ID = /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,255}$/;
const IMAGE_EXT = /\.(?:png|jpe?g|gif|webp)$/i;
const RASTER_MIME = /^image\/(?:png|jpeg|gif|webp)$/;
const OTHER_UPLOAD_MIMES = new Set([
  "video/mp4", "video/webm", "video/quicktime", "application/pdf", "application/json",
  "application/zip", "text/plain", "text/markdown", "text/csv", "image/svg+xml",
  "audio/mpeg", "audio/mp3", "audio/wav", "audio/x-wav", "audio/ogg", "audio/mp4", "audio/m4a", "audio/x-m4a",
]);
const MAX_DISPLAY_NAME_CHARS = 120;

function isUploadId(id: unknown): id is string {
  return typeof id === "string" && id.length <= 96 && /^att-[a-zA-Z0-9_.-]+$/.test(id) && !id.includes("..");
}

export function uploadReceipt(raw: unknown): UploadedAttachment {
  if (!isObj(raw) || raw.ok === false || !isUploadId(raw.upload_id) || typeof raw.name !== "string"
    || raw.name.length > 2 * MAX_DISPLAY_NAME_CHARS || [...raw.name].length > MAX_DISPLAY_NAME_CHARS
    || /[\x00-\x1f\x7f-\x9f/\\]/.test(raw.name)
    || typeof raw.mime !== "string" || !(RASTER_MIME.test(raw.mime) || OTHER_UPLOAD_MIMES.has(raw.mime))
    || typeof raw.bytes !== "number" || !Number.isInteger(raw.bytes) || raw.bytes <= 0 || raw.bytes > MAX_UPLOAD_BYTES) {
    throw { code: "malformed_response", next_action: "check_status", message: "Malformed attachment upload payload." };
  }
  const { upload_id, name, mime, bytes } = raw;
  return { upload_id, name, mime, bytes };
}

function validLocalPath(value: string, extension: RegExp = IMAGE_EXT): boolean {
  if (!value || value.length > MAX_PATH_LENGTH || value !== value.trim() || !extension.test(value)
    || /[\x00-\x1f\x7f?#]|%[a-f0-9]{2}/i.test(value)) return false;
  const path = value.replace(/\\/g, "/");
  if (path.startsWith(MANAGED_UPLOAD_PREFIX)) return isUploadId(path.slice(MANAGED_UPLOAD_PREFIX.length));
  if (/^\/(?:api|v1)\//i.test(path) || path.split("/").includes("..")) return false;
  const rest = path.replace(/^(?:[a-zA-Z]:\/|workspace:\/\/[^/:]+\/|%USERPROFILE%\/|\/)/i, "");
  return !rest.startsWith("/") && !rest.includes(":");
}

// The daemon alone resolves the path, applies workspace policy and checks file roots.
export function checkedImageSource(source: DaemonImageSource): DaemonImageSource {
  const { kind, value } = source;
  if (typeof value !== "string" || !(kind === "t3" ? T3_ID.test(value) : kind === "local" && validLocalPath(value))) {
    throw { code: "invalid_input", next_action: "configure", message: "Invalid daemon image reference." };
  }
  return { kind, value };
}

export function imageRequestPath(source: DaemonImageSource): string {
  const { kind, value } = checkedImageSource(source);
  if (kind === "t3") return V1_ROUTES.getIntegrationsT3AttachmentsId.replace("{id}", value);
  return V1_ROUTES.getMediaLocal + "?path=" + encodeURIComponent(value);
}

function invalidImage(): never {
  throw { code: "malformed_response", next_action: "check_status", message: "Invalid daemon image response." };
}

// As in html_render_safety::image_mime_from_bytes, require the declared type to match the file header.
function checkRaster(mime: string, binary: string): void {
  if (mime === "image/png" && binary.startsWith("\x89PNG\r\n\x1a\n")) return;
  if (mime === "image/jpeg" && binary.startsWith("\xff\xd8\xff")) return;
  if (mime === "image/gif" && (binary.startsWith("GIF87a") || binary.startsWith("GIF89a"))) return;
  if (mime === "image/webp" && binary.startsWith("RIFF") && binary.startsWith("WEBP", 8)) return;
  invalidImage();
}

export function imageDataUrl(raw: unknown): string {
  if (typeof raw !== "string" || raw.length > "data:image/jpeg;base64,".length + MAX_IMAGE_BASE64_CHARS) invalidImage();
  const prefix = /^data:(image\/(?:png|jpeg|gif|webp));base64,/.exec(raw);
  if (!prefix) invalidImage();
  const payload = raw.slice(prefix[0].length);
  if (payload.length > MAX_IMAGE_BASE64_CHARS || payload.length % 4 || /\s/.test(payload)) invalidImage();
  try {
    checkRaster(prefix[1], atob(payload));
  } catch {
    invalidImage();
  }
  return raw;
}

export async function readRasterResponse(response: Response, timeoutMs: number): Promise<string> {
  const mime = response.headers.get("content-type")?.split(";")[0].trim().toLowerCase() ?? "";
  const declared = response.headers.get("content-length");
  const length = declared === null ? null : Number(declared);
  const reader = response.body?.getReader();
  if (!reader) invalidImage();
  let timedOut = false;
  const timer = setTimeout(() => {
    timedOut = true;
    void reader.cancel().catch(() => {});
  }, timeoutMs);
  try {
    if (response.status !== 200 || response.redirected || !RASTER_MIME.test(mime)) invalidImage();
    if (length !== null && (!Number.isInteger(length) || length <= 0 || length > MAX_IMAGE_BYTES)) invalidImage();
    // Bound the actual stream even without Content-Length, including decoded compressed responses.
    let binary = "";
    const chunkBytes = 32 * 1024; // Keep spread arguments within JS engine limits.
    for (;;) {
      const { done, value } = await reader.read();
      if (timedOut) throw { code: "unreachable", next_action: "check_status", message: "Daemon image timed out." };
      if (done) break;
      if (value.byteLength > MAX_IMAGE_BYTES - binary.length) invalidImage();
      for (let offset = 0; offset < value.length; offset += chunkBytes) {
        binary += String.fromCharCode(...value.subarray(offset, offset + chunkBytes));
      }
    }
    if (length !== null && !response.headers.has("content-encoding") && length !== binary.length) invalidImage();
    checkRaster(mime, binary);
    return "data:" + mime + ";base64," + btoa(binary);
  } finally {
    clearTimeout(timer);
    void reader.cancel().catch(() => {});
  }
}

export type MediaKind = "image" | "svg" | "video" | "audio" | "pdf" | "html" | "document";

const KIND_EXT: ReadonlyArray<readonly [MediaKind, RegExp]> = [
  ["image", IMAGE_EXT], ["svg", /\.svg$/i], ["video", /\.(?:mp4|m4v|mov|webm)$/i],
  ["audio", /\.(?:mp3|wav|ogg|oga|opus|m4a)$/i], ["pdf", /\.pdf$/i], ["html", /\.html?$/i],
  ["document", /\.(?:md|markdown|csv|tsv|json|diff|patch)$/i],
];

export function mediaKindOf(path: string): MediaKind | null {
  return KIND_EXT.find(([, extension]) => extension.test(path))?.[0] ?? null;
}

/** Shape check for any local file reference. The daemon still applies the file policy. */
export function isLocalReference(value: string): boolean {
  return validLocalPath(value, /[^/\\]$/);
}

function invalidReference(): never {
  throw { code: "invalid_input", next_action: "configure", message: "Invalid daemon media reference." };
}

function checkedMedia({ kind, value }: DaemonImageSource): DaemonImageSource {
  const media = kind === "local" && validLocalPath(value, /\.[a-z0-9]+$/i)
    && !["html", "document", null].includes(mediaKindOf(value));
  if (!media && !(kind === "t3" && T3_ID.test(value))) invalidReference();
  return { kind, value };
}

const inBrowser = () => shouldUseBrowserDaemonTransport(isLiveTauri());

/**
 * The URL an <img>, <video> or <audio> element loads. In the desktop app the
 * orbis-media protocol adds the bearer token in Rust; the page never holds it.
 */
export function orbisMediaUrl(source: DaemonImageSource): string {
  const { kind, value } = checkedMedia(source);
  if (inBrowser()) return imageOrMediaRoute(kind, value);
  // WebView2 and Android serve custom schemes from an http://<scheme>.localhost origin.
  const agent = typeof navigator === "undefined" ? "" : navigator.userAgent;
  const base = /Windows|Android/.test(agent) ? "http://orbis-media.localhost" : "orbis-media://localhost";
  return base + (kind === "t3" ? "/t3/" + value : "/local?path=" + encodeURIComponent(value));
}

function imageOrMediaRoute(kind: DaemonImageSource["kind"], value: string): string {
  if (kind === "t3") return V1_ROUTES.getIntegrationsT3AttachmentsId.replace("{id}", value);
  return V1_ROUTES.getMediaLocal + "?path=" + encodeURIComponent(value);
}

export interface MediaProbe {
  kind: string;
  mime: string;
  bytes: number;
  filename: string;
  previewable: boolean;
  width?: number;
  height?: number;
  duration_ms?: number;
  page_count?: number;
  refusal_reason?: string;
}

function parseProbe(raw: unknown): MediaProbe {
  if (!isObj(raw) || raw.ok !== true || typeof raw.kind !== "string" || typeof raw.mime !== "string"
    || typeof raw.bytes !== "number" || typeof raw.filename !== "string") {
    throw { code: "malformed_response", next_action: "check_status", message: "Invalid media probe response." };
  }
  return raw as unknown as MediaProbe;
}

export async function probeDaemonMedia(path: string): Promise<MediaProbe> {
  if (!isLocalReference(path)) invalidReference();
  if (!inBrowser()) return parseProbe(await invoke<unknown>("daemon_probe_media", { value: path }));
  return parseProbe(await browserDaemonFetchJson({
    method: "GET", path: V1_ROUTES.getMediaProbe + "?path=" + encodeURIComponent(path),
  }));
}

/** Returns the HTML source only; the caller wraps it in the desktop sandbox policy. */
export async function prepareHtmlPreview(input: { html?: string; path?: string; title?: string }): Promise<string> {
  const { html, path, title } = input;
  if (html === undefined && (!path || !isLocalReference(path) || mediaKindOf(path) !== "html")) invalidReference();
  if (html !== undefined && new TextEncoder().encode(html).length > MAX_PREVIEW_CHARS) {
    throw { code: "invalid_input", http_status: 413, message: "Inline HTML is too large." };
  }
  const body = html === undefined ? { path, title } : { html, title };
  const raw: unknown = inBrowser()
    ? await browserDaemonFetchJson({ method: "POST", path: V1_ROUTES.postPreviewHtmlPrepare, body })
    : await invoke<unknown>("daemon_prepare_html_preview", body);
  if (!isObj(raw) || raw.ok !== true || typeof raw.source !== "string" || raw.sandbox !== "allow-scripts") {
    throw { code: "malformed_response", next_action: "check_status", message: "Invalid HTML preview response." };
  }
  return raw.source;
}

function clickDownload(href: string, name: string): void {
  const link = document.createElement("a");
  link.href = href;
  link.download = name;
  link.rel = "noopener";
  document.body.append(link);
  link.click();
  link.remove();
}

export interface WorkspaceFile {
  content: string;
  binary: boolean;
  truncated: boolean;
}

/** Text of a workspace file, redacted and size-bounded by the daemon. */
export async function readWorkspaceFile(value: string): Promise<WorkspaceFile> {
  if (!isLocalReference(value) || value.replace(/\\/g, "/").startsWith(MANAGED_UPLOAD_PREFIX)) invalidReference();
  let raw: unknown;
  if (inBrowser()) {
    const workspace = /^workspace:\/\/([^/]+)\/(.+)$/i.exec(value);
    const query = "root=" + encodeURIComponent(workspace?.[1] ?? "") + "&path=" + encodeURIComponent(workspace?.[2] ?? value);
    raw = await browserDaemonFetchJson({ method: "GET", path: API_VERSION + "/workspace/file?" + query });
  } else {
    raw = await invoke<unknown>("daemon_read_workspace_file", { value });
  }
  if (!isObj(raw) || raw.ok !== true || typeof raw.content !== "string") {
    throw { code: "malformed_response", next_action: "check_status", message: "Invalid workspace file response." };
  }
  return { content: raw.content, binary: raw.binary === true, truncated: raw.truncated === true };
}

export const canOpenMedia = () => !inBrowser();

/** Desktop only: save a PDF to Downloads and hand it to the system viewer. */
export async function openDaemonPdf(path: string): Promise<string> {
  const { kind, value } = checkedMedia({ kind: "local", value: path });
  const name = await invoke<string>("daemon_download_media", { kind, value, open: true });
  return "Opened " + name;
}

/** Returns a short status line for the control that asked. */
export async function downloadDaemonMedia(source: DaemonImageSource): Promise<string> {
  const { kind, value } = checkedMedia(source);
  if (!inBrowser()) {
    const name = await invoke<string>("daemon_download_media", { kind, value });
    return "Saved " + name + " to Downloads";
  }
  const route = imageOrMediaRoute(kind, value);
  clickDownload(kind === "local" ? route + "&download=1" : route, value.split(/[/\\]/).pop() || "download");
  return "Download started";
}

/** Save text the page already holds, such as an inline HTML or CSV block. */
export function saveTextFile(name: string, text: string, mime: string): void {
  const url = URL.createObjectURL(new Blob([text], { type: mime }));
  clickDownload(url, name);
  // The click only queues the download; revoking at once can cancel it.
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

export function isSvgMarkup(text: string): boolean {
  return /^\s*(?:<\?xml[^>]*\?>\s*)?(?:<!--(?:[^-]|-(?!->))*-->\s*)*(?:<!doctype\s+svg[^>]*>\s*)?<svg[\s>/]/i.test(text);
}
