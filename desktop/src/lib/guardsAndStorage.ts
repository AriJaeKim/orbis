// Shared plain-object type guard and SSR/Node-safe browser storage accessor.

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem?(key: string): void;
}

export function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function getBrowserStorage(): StorageLike | null {
  try {
    if (typeof globalThis !== "undefined" && "localStorage" in globalThis && globalThis.localStorage) {
      return globalThis.localStorage as StorageLike;
    }
  } catch {
    // Ignore storage security errors and check window fallback below.
  }
  try {
    if (typeof window !== "undefined" && window.localStorage) {
      return window.localStorage as StorageLike;
    }
  } catch {
    return null;
  }
  return null;
}
