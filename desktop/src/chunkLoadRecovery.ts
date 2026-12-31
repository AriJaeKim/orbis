import { isLiveTauri } from "./api";

// After a redeploy, an open tab can ask for hashed chunks that no longer exist. Reload once per new build,
// and only when the served entry script really changed.

const KEY = "fwChunkReload:";
const IMPORT_FAILURE = /dynamically imported module|Unable to preload/i;
// WebKit's message names no URL.
const WEBKIT_IMPORT_FAILURE = /Importing a module script failed/i;

export interface RecoveryHost {
  online: boolean;
  tauri: boolean;
  baseUrl: string;
  storage: Pick<Storage, "getItem" | "setItem">;
  currentEntry(): string | null;
  fetchIndex(url: string): Promise<string>;
  hasUnsentText(): boolean;
  confirm(message: string): boolean;
  reload(): void;
}

export function entryScript(html: string, baseUrl: string): string | null {
  const script = new DOMParser().parseFromString(html, "text/html").querySelector('script[type="module"][src]');
  const src = script?.getAttribute("src");
  return src ? new URL(src, baseUrl).href : null;
}

export function isChunkFailure(reason: unknown): boolean {
  const message = reason instanceof Error ? reason.message : String(reason);
  return WEBKIT_IMPORT_FAILURE.test(message) || (IMPORT_FAILURE.test(message) && message.includes("/assets/"));
}

export async function recoverFromChunkFailure(host: RecoveryHost): Promise<boolean> {
  if (!host.online || host.tauri || !/^https?:/.test(host.baseUrl)) return false;
  const current = host.currentEntry();
  if (!current) return false;
  let next: string | null;
  try {
    next = entryScript(await host.fetchIndex(new URL("index.html", host.baseUrl).href), host.baseUrl);
  } catch {
    return false;
  }
  if (!next || next === current) return false;
  // Without a working record of the attempt a broken deploy could loop, so do not reload.
  try {
    if (host.storage.getItem(KEY + next)) return false;
    // Recorded before asking, so a declined prompt is not shown again for this build.
    host.storage.setItem(KEY + next, "1");
    if (host.hasUnsentText() && !host.confirm("Orbis was updated. Reload now? Unsent text will be lost.")) return false;
  } catch {
    return false;
  }
  host.reload();
  return true;
}

function browserHost(): RecoveryHost {
  return {
    online: navigator.onLine !== false,
    tauri: isLiveTauri() || "__TAURI_INTERNALS__" in window,
    baseUrl: document.baseURI,
    storage: {
      getItem: key => window.sessionStorage.getItem(key),
      setItem: (key, value) => window.sessionStorage.setItem(key, value),
    },
    currentEntry: () => document.querySelector<HTMLScriptElement>('script[type="module"][src]')?.src ?? null,
    fetchIndex: async url => {
      const response = await fetch(url, { cache: "no-store", credentials: "same-origin" });
      if (!response.ok) throw new Error("index unavailable");
      return response.text();
    },
    hasUnsentText: () => Array.from(document.querySelectorAll("textarea")).some(area => area.value.trim() !== ""),
    confirm: message => window.confirm(message),
    reload: () => window.location.reload(),
  };
}

export function installChunkLoadRecovery(makeHost: () => RecoveryHost = browserHost): void {
  let pending = false;
  const recover = () => {
    if (pending) return;
    pending = true;
    void recoverFromChunkFailure(makeHost()).finally(() => { pending = false; });
  };
  window.addEventListener("vite:preloadError", recover);
  window.addEventListener("unhandledrejection", event => { if (isChunkFailure(event.reason)) recover(); });
}
