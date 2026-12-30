// What a link in a message points at, and how to open it without navigating the web view.
import { invoke } from "@tauri-apps/api/core";
import { isLiveTauri } from "./api";
import { validT3Link } from "./threadChildLinks";
import { fileLink, proseFile, type LinkedFile } from "./transcriptMediaPaths";

export type LinkTarget =
  | { kind: "external"; url: string }
  | { kind: "pull_request"; url: string }
  | { kind: "thread"; id: string }
  | { kind: "backlog"; id: string }
  | ({ kind: "file" } & LinkedFile);
/** What LinkHost listens for. Cancel the event to say the link was handled. */
export type LinkRequest = Exclude<LinkTarget, { kind: "external" }> | { kind: "failed"; url: string };
export const LINK_EVENT = "orbis:open-link";

const PULL_REQUEST = /^https:\/\/github\.com\/[\w.-]+\/[\w.-]+\/pull\/\d+(?:[/?#]|$)/i;
const BACKLOG_ID = /^BL-\d{1,8}$/;
const T3_THREAD = /^t3-thread:\/\/([^?#]+)/i;
const MAX_WORD_CHARS = 2048;

/** Allow only http: and https: URLs; reject javascript:, data:, vbscript:, etc. */
export function isSafeHttpUrl(raw: string): boolean {
  const trimmed = raw.trim();
  if (!trimmed) return false;
  try {
    const parsed = new URL(trimmed);
    return parsed.protocol === "http:" || parsed.protocol === "https:";
  } catch {
    return false;
  }
}

/** `t3-thread://<id>` or `t3-thread://v2/<environment>/<id>`: the last part names the thread. */
function threadId(raw: string): string | null {
  const last = T3_THREAD.exec(raw)?.[1].split("/").filter(Boolean).pop();
  if (!last) return null;
  try {
    const id = "t3:" + decodeURIComponent(last);
    return validT3Link(id) ? id : null;
  } catch {
    return null;
  }
}

function webOrInternal(raw: string): LinkTarget | null {
  if (isSafeHttpUrl(raw)) return { kind: PULL_REQUEST.test(raw) ? "pull_request" : "external", url: raw };
  if (BACKLOG_ID.test(raw)) return { kind: "backlog", id: raw };
  const id = threadId(raw);
  return id ? { kind: "thread", id } : null;
}

/** The target of a Markdown link, or null when it must stay plain text. */
export function linkTarget(href: string): LinkTarget | null {
  const raw = href.trim();
  const known = webOrInternal(raw);
  if (known) return known;
  const file = fileLink(raw);
  return file && { kind: "file", ...file };
}

/** The target of a bare word or inline code. Stricter: a file needs a root, or a folder and a line. */
export function proseTarget(word: string): LinkTarget | null {
  if (word.length > MAX_WORD_CHARS) return null;
  const known = /^(?:https?:\/\/|t3-thread:\/\/|BL-)/i.test(word) ? webOrInternal(word) : null;
  if (known) return known;
  const file = proseFile(word);
  return file && { kind: "file", ...file };
}

/** Ask the app shell to show an in-app target. False when nothing took it. */
function request(detail: LinkRequest): boolean {
  return !window.dispatchEvent(new CustomEvent<LinkRequest>(LINK_EVENT, { detail, cancelable: true }));
}

/** Open a web address in the system browser. The desktop command checks the scheme again. */
export function openExternal(raw: string): void {
  if (!isSafeHttpUrl(raw)) return;
  const url = new URL(raw.trim()).href;
  if (!isLiveTauri()) {
    window.open(url, "_blank", "noopener,noreferrer");
    return;
  }
  void invoke("open_external_url", { url }).catch(() => request({ kind: "failed", url }));
}

/** Follow a link inside the app. Web links, and pull requests no view takes, open outside. */
export function followLink(target: LinkTarget): void {
  if (target.kind !== "external" && request(target)) return;
  if ("url" in target) openExternal(target.url);
}
