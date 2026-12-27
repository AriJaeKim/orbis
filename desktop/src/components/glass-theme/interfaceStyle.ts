/**
 * Interface Style selection: applies `[data-design-theme]` on the root element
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
let webGallery = false;
/** Tail of the save chain, so the daemon receives picks in click order. */
let saveQueue: Promise<unknown> = Promise.resolve();

function isStoredStyle(value: unknown): value is StoredInterfaceStyle {
  return (STORED_STYLES as readonly unknown[]).includes(value);
}

export function currentInterfaceStyle(): StoredInterfaceStyle {
  const root = document.documentElement;
  const applied = root.getAttribute("data-design-theme") ?? root.getAttribute("data-interface-style");
  return isStoredStyle(applied) && applied !== "gallery" ? applied : "glass";
}

export function applyInterfaceStyle(style: StoredInterfaceStyle): void {
  // Never write the desktop fallback back to the shared Gallery preference.
  if (style === "gallery") {
    style = "glass";
    webGallery = true;
  }
  document.documentElement.setAttribute("data-design-theme", style);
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
  if (cached === "gallery") webGallery = true;
  applyInterfaceStyle(isStoredStyle(cached) ? cached : currentInterfaceStyle());
  if (isLiveTauri()) return currentInterfaceStyle();

  const startedAt = selectionRevision;
  // Serialize the read with writes. A click during startup applies immediately,
  // but needs the daemon's Gallery flag before deciding where to save.
  saveQueue = saveQueue.then(async () => {
    const saved = await browserDaemonFetchJson({ method: "GET", path: V1_ROUTES.getUiTheme });
    webGallery = saved.interface_style === "gallery";
    const style = saved.interface_style;
    if (!webGallery && startedAt === selectionRevision && Number(saved.revision) > 0 && isStoredStyle(style)) {
      applyInterfaceStyle(style);
    }
  }).catch(() => {
    // Offline or signed out: keep the cached style and leave Web untouched.
    webGallery = true;
  });
  await saveQueue;
  return currentInterfaceStyle();
}

/** Applies immediately, then saves. Rejects if the daemon refuses or cannot be reached. */
export async function saveInterfaceStyle(style: StoredInterfaceStyle): Promise<StyleStorageScope> {
  selectionRevision += 1;
  applyInterfaceStyle(style);
  if (isLiveTauri() || style === "gallery") return "device";
  const write = saveQueue.then(async (): Promise<StyleStorageScope> => {
    if (webGallery) return "device";
    await browserDaemonFetchJson({
      method: "PATCH",
      path: V1_ROUTES.patchUiTheme,
      body: { interface_style: style },
    });
    return "daemon";
  });
  saveQueue = write.catch(() => {});
  return write;
}
