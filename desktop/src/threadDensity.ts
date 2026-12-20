// Persisted thread layout density shared by the Threads drawer and conversation views.
// "text" is the default T3-style text-first layout; "cards" restores the earlier card chrome;
// "custom" applies a user-named editable layout built on either base density and row options.

import { useCallback, useSyncExternalStore } from "react";

export type ThreadDensityPreset = "text" | "cards";
export type ThreadDensity = ThreadDensityPreset | "custom";

export interface CustomThreadLayout {
  name: string;
  base: ThreadDensityPreset;
  showAge: boolean;
  showUnread: boolean;
  showMeta: boolean;
}

export interface ThreadRowOptions {
  showAge: boolean;
  showUnread: boolean;
  showMeta: boolean;
}

export const THREAD_DENSITY_STORAGE_KEY = "orbis.threadDensity.v1";
export const THREAD_CUSTOM_LAYOUT_STORAGE_KEY = "orbis.threadLayoutCustom.v1";
export const DEFAULT_THREAD_DENSITY: ThreadDensity = "text";
export const CUSTOM_THREAD_LAYOUT_NAME_MAX_CHARS = 40;
export const DEFAULT_CUSTOM_THREAD_LAYOUT: Readonly<CustomThreadLayout> = Object.freeze({
  name: "Custom",
  base: "text",
  showAge: true,
  showUnread: true,
  showMeta: true,
});
/** Same-tab change event; cross-tab changes arrive through the `storage` event. */
export const THREAD_DENSITY_EVENT = "orbis:thread-density";

export const THREAD_DENSITY_LABEL: Record<ThreadDensity, string> = {
  text: "Text",
  cards: "Cards",
  custom: "Custom",
};

interface DensityStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

function defaultStorage(): DensityStorage | undefined {
  try {
    return typeof localStorage === "undefined" ? undefined : localStorage;
  } catch {
    return undefined;
  }
}

/** Normalize any stored value; unknown values fall back to the text-first default. */
export function parseThreadDensity(raw: unknown): ThreadDensity {
  return raw === "cards" || raw === "custom" ? raw : DEFAULT_THREAD_DENSITY;
}

/** Normalize a stored JSON string or partial object into a valid named custom layout. */
export function parseCustomThreadLayout(raw: unknown): CustomThreadLayout {
  let data: unknown = raw;
  if (typeof raw === "string") {
    try { data = JSON.parse(raw); } catch { data = null; }
  }
  if (!data || typeof data !== "object" || Array.isArray(data)) {
    return { ...DEFAULT_CUSTOM_THREAD_LAYOUT };
  }
  const obj = data as Record<string, unknown>;
  const trimmed = typeof obj.name === "string" ? obj.name.trim().slice(0, CUSTOM_THREAD_LAYOUT_NAME_MAX_CHARS) : "";
  return {
    name: trimmed || DEFAULT_CUSTOM_THREAD_LAYOUT.name,
    base: obj.base === "cards" ? "cards" : "text",
    showAge: typeof obj.showAge === "boolean" ? obj.showAge : DEFAULT_CUSTOM_THREAD_LAYOUT.showAge,
    showUnread: typeof obj.showUnread === "boolean" ? obj.showUnread : DEFAULT_CUSTOM_THREAD_LAYOUT.showUnread,
    showMeta: typeof obj.showMeta === "boolean" ? obj.showMeta : DEFAULT_CUSTOM_THREAD_LAYOUT.showMeta,
  };
}

export function resolveThreadDensityPreset(
  density: ThreadDensity,
  customLayout?: CustomThreadLayout,
): ThreadDensityPreset {
  if (density === "cards") return "cards";
  if (density === "custom") return parseCustomThreadLayout(customLayout).base;
  return "text";
}

export function resolveThreadRowOptions(
  density: ThreadDensity,
  customLayout?: CustomThreadLayout,
): ThreadRowOptions {
  if (density !== "custom") return { showAge: true, showUnread: true, showMeta: true };
  const cfg = parseCustomThreadLayout(customLayout);
  return { showAge: cfg.showAge, showUnread: cfg.showUnread, showMeta: cfg.showMeta };
}

const memoryByStorage = new WeakMap<DensityStorage, ThreadDensity>();
let memoryNoStorage: ThreadDensity | null = null;
const customMemoryByStorage = new WeakMap<DensityStorage, CustomThreadLayout>();
let customMemoryNoStorage: CustomThreadLayout | null = null;
let cachedCustomRaw: string | null | undefined;
let cachedCustomValue: CustomThreadLayout = { ...DEFAULT_CUSTOM_THREAD_LAYOUT };

export function loadThreadDensity(storage: DensityStorage | undefined = defaultStorage()): ThreadDensity {
  if (!storage) return memoryNoStorage ?? DEFAULT_THREAD_DENSITY;
  const fallback = memoryByStorage.get(storage);
  if (fallback !== undefined) return fallback;
  try {
    return parseThreadDensity(storage.getItem(THREAD_DENSITY_STORAGE_KEY));
  } catch {
    return DEFAULT_THREAD_DENSITY;
  }
}

export function loadCustomThreadLayout(
  storage: DensityStorage | undefined = defaultStorage(),
): CustomThreadLayout {
  if (!storage) return customMemoryNoStorage ?? DEFAULT_CUSTOM_THREAD_LAYOUT;
  const fallback = customMemoryByStorage.get(storage);
  if (fallback !== undefined) return fallback;
  try {
    const raw = storage.getItem(THREAD_CUSTOM_LAYOUT_STORAGE_KEY);
    if (storage === defaultStorage()) {
      if (raw === cachedCustomRaw) return cachedCustomValue;
      cachedCustomRaw = raw;
      cachedCustomValue = parseCustomThreadLayout(raw);
      return cachedCustomValue;
    }
    return parseCustomThreadLayout(raw);
  } catch {
    return DEFAULT_CUSTOM_THREAD_LAYOUT;
  }
}

export function saveThreadDensity(
  density: ThreadDensity,
  storage: DensityStorage | undefined = defaultStorage(),
): void {
  const normalized = parseThreadDensity(density);
  if (!storage) {
    memoryNoStorage = normalized;
  } else {
    try {
      storage.setItem(THREAD_DENSITY_STORAGE_KEY, normalized);
      memoryByStorage.delete(storage);
    } catch {
      /* storage unavailable or read-only: keep the choice in memory for this session */
      memoryByStorage.set(storage, normalized);
    }
  }
  if (typeof window !== "undefined" && typeof window.dispatchEvent === "function") {
    window.dispatchEvent(new Event(THREAD_DENSITY_EVENT));
  }
}

export function saveCustomThreadLayout(
  layout: Partial<CustomThreadLayout>,
  storage: DensityStorage | undefined = defaultStorage(),
): CustomThreadLayout {
  const normalized = parseCustomThreadLayout({ ...loadCustomThreadLayout(storage), ...layout });
  const serialized = JSON.stringify(normalized);
  if (!storage) {
    customMemoryNoStorage = normalized;
  } else {
    try {
      storage.setItem(THREAD_CUSTOM_LAYOUT_STORAGE_KEY, serialized);
      customMemoryByStorage.delete(storage);
      if (storage === defaultStorage()) {
        cachedCustomRaw = serialized;
        cachedCustomValue = normalized;
      }
    } catch {
      customMemoryByStorage.set(storage, normalized);
    }
  }
  if (typeof window !== "undefined" && typeof window.dispatchEvent === "function") {
    window.dispatchEvent(new Event(THREAD_DENSITY_EVENT));
  }
  return normalized;
}

export function otherThreadDensity(density: ThreadDensity): ThreadDensityPreset {
  return density === "text" ? "cards" : "text";
}

function subscribe(onChange: () => void): () => void {
  if (typeof window === "undefined") return () => undefined;
  const onStorage = (event: StorageEvent) => {
    if (
      event.key === null ||
      event.key === THREAD_DENSITY_STORAGE_KEY ||
      event.key === THREAD_CUSTOM_LAYOUT_STORAGE_KEY
    ) {
      onChange();
    }
  };
  window.addEventListener(THREAD_DENSITY_EVENT, onChange);
  window.addEventListener("storage", onStorage);
  return () => {
    window.removeEventListener(THREAD_DENSITY_EVENT, onChange);
    window.removeEventListener("storage", onStorage);
  };
}

const getSnapshot = () => loadThreadDensity();
const getServerSnapshot = () => DEFAULT_THREAD_DENSITY;
const getCustomSnapshot = () => loadCustomThreadLayout();
const getCustomServerSnapshot = () => DEFAULT_CUSTOM_THREAD_LAYOUT;

/** Read and update the persisted density; every mounted view re-renders on change. */
export function useThreadDensity(): [ThreadDensity, (density: ThreadDensity) => void] {
  const density = useSyncExternalStore(subscribe, getSnapshot, getServerSnapshot);
  const set = useCallback((next: ThreadDensity) => saveThreadDensity(next), []);
  return [density, set];
}

/** Read and update the persisted custom thread layout; every mounted view re-renders on change. */
export function useCustomThreadLayout(): [CustomThreadLayout, (layout: Partial<CustomThreadLayout>) => void] {
  const layout = useSyncExternalStore(subscribe, getCustomSnapshot, getCustomServerSnapshot);
  const set = useCallback((next: Partial<CustomThreadLayout>) => { saveCustomThreadLayout(next); }, []);
  return [layout, set];
}

/**
 * Next focus index for arrow-key navigation through a thread list.
 * Returns `null` for keys the list does not handle so callers leave the event alone.
 */
export function nextThreadFocusIndex(count: number, current: number, key: string): number | null {
  if (!Number.isInteger(count) || count <= 0) return null;
  const from = Number.isInteger(current) && current >= 0 && current < count ? current : -1;
  switch (key) {
    case "ArrowDown":
    case "j":
      return from < 0 ? 0 : Math.min(count - 1, from + 1);
    case "ArrowUp":
    case "k":
      return from < 0 ? count - 1 : Math.max(0, from - 1);
    case "Home":
      return 0;
    case "End":
      return count - 1;
    default:
      return null;
  }
}
