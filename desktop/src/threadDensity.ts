// Persisted thread layout density shared by the Threads drawer and conversation views.
// "text" is the default T3-style text-first layout; "cards" restores the earlier card chrome.

import { useCallback, useSyncExternalStore } from "react";

export type ThreadDensity = "text" | "cards";

export const THREAD_DENSITY_STORAGE_KEY = "orbis.threadDensity.v1";
export const DEFAULT_THREAD_DENSITY: ThreadDensity = "text";
/** Same-tab change event; cross-tab changes arrive through the `storage` event. */
export const THREAD_DENSITY_EVENT = "orbis:thread-density";

export const THREAD_DENSITY_LABEL: Record<ThreadDensity, string> = {
  text: "Text",
  cards: "Cards",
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
  return raw === "cards" ? "cards" : DEFAULT_THREAD_DENSITY;
}

const memoryByStorage = new WeakMap<DensityStorage, ThreadDensity>();
let memoryNoStorage: ThreadDensity | null = null;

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

export function otherThreadDensity(density: ThreadDensity): ThreadDensity {
  return density === "text" ? "cards" : "text";
}

function subscribe(onChange: () => void): () => void {
  if (typeof window === "undefined") return () => undefined;
  const onStorage = (event: StorageEvent) => {
    if (event.key === null || event.key === THREAD_DENSITY_STORAGE_KEY) onChange();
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

/** Read and update the persisted density; every mounted view re-renders on change. */
export function useThreadDensity(): [ThreadDensity, (density: ThreadDensity) => void] {
  const density = useSyncExternalStore(subscribe, getSnapshot, getServerSnapshot);
  const set = useCallback((next: ThreadDensity) => saveThreadDensity(next), []);
  return [density, set];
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
