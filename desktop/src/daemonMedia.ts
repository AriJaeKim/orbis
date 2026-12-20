import { V1_ROUTES } from "./generated/v1-client";
import { isObj } from "./daemonValues";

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
  "application/zip", "text/plain", "text/markdown", "text/csv",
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

function validLocalPath(value: string): boolean {
  if (!value || value.length > MAX_PATH_LENGTH || value !== value.trim() || !IMAGE_EXT.test(value)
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
