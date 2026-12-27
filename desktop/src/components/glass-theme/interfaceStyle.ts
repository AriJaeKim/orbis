/**
 * Interface Style selection: applies `[data-interface-style]` on the root element
 * and persists through the daemon theme endpoint.
 *
 * The native Tauri shell has no IPC route for the daemon theme endpoint and its CSP blocks
 * direct daemon fetches, so there the choice is kept on this device only.
 */
import { isLiveTauri } from "../../api";
import { browserDaemonFetchJson } from "../../browserDaemonTransport";
import { V1_ROUTES } from "../../generated/v1-client";
import "./materialTokens.css";

export const INTERFACE_STYLE_OPTIONS = [
  { id: "glass", label: "Glass" },
  { id: "instrument", label: "Instrument" },
  { id: "material", label: "Material 3" },
] as const;

/** Values the daemon stores; `gallery` is a web-only look with no desktop stylesheet. */
const STORED_STYLES = ["gallery", "instrument", "glass", "material"] as const;
export type StoredInterfaceStyle = (typeof STORED_STYLES)[number];
export type StyleStorageScope = "daemon" | "device";

export const INTERFACE_STYLE_STORAGE_KEY = "fw.interfaceStyle";

let selectionRevision = 0;
/** Tail of the save chain, so the daemon receives picks in click order. */
let saveQueue: Promise<unknown> = Promise.resolve();

function isStoredStyle(value: unknown): value is StoredInterfaceStyle {
  return (STORED_STYLES as readonly unknown[]).includes(value);
}

export function currentInterfaceStyle(): StoredInterfaceStyle {
  const applied = document.documentElement.getAttribute("data-interface-style");
  return isStoredStyle(applied) ? applied : "glass";
}

export function applyInterfaceStyle(style: StoredInterfaceStyle): void {
  document.documentElement.setAttribute("data-interface-style", style);
  try {
    localStorage.setItem(INTERFACE_STYLE_STORAGE_KEY, style);
  } catch {
    // Storage can be unavailable; the style still applies for this session.
  }
}

/** Applies the device's cached style, then the daemon's saved one when reachable. */
export async function loadInterfaceStyle(): Promise<StoredInterfaceStyle> {
  let cached: string | null = null;
  try {
    cached = localStorage.getItem(INTERFACE_STYLE_STORAGE_KEY);
  } catch {
    cached = null;
  }
  applyInterfaceStyle(isStoredStyle(cached) ? cached : currentInterfaceStyle());
  if (isLiveTauri()) return currentInterfaceStyle();

  const startedAt = selectionRevision;
  try {
    await saveQueue;
    const saved = await browserDaemonFetchJson({ method: "GET", path: V1_ROUTES.getUiTheme });
    // Revision 0 is the never-written default; a newer click also wins over this reply.
    if (startedAt === selectionRevision && Number(saved.revision) > 0 && isStoredStyle(saved.interface_style)) {
      applyInterfaceStyle(saved.interface_style);
    }
  } catch {
    // Offline or signed out: keep the cached style.
  }
  return currentInterfaceStyle();
}

/** Applies immediately, then saves. Rejects if the daemon refuses or cannot be reached. */
export async function saveInterfaceStyle(style: StoredInterfaceStyle): Promise<StyleStorageScope> {
  selectionRevision += 1;
  applyInterfaceStyle(style);
  if (isLiveTauri()) return "device";
  const write = saveQueue.then(() => browserDaemonFetchJson({
    method: "PATCH",
    path: V1_ROUTES.patchUiTheme,
    body: { interface_style: style },
  }));
  saveQueue = write.catch(() => {});
  await write;
  return "daemon";
}
