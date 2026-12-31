import { useMemo, useSyncExternalStore } from "react";

const QUERY = "(prefers-reduced-motion: reduce)";

export function useReducedMapMotion() {
  const motion = useMemo(() => {
    const media = typeof window !== "undefined" ? window.matchMedia?.(QUERY) : undefined;
    return {
      subscribe(listener: () => void) {
        media?.addEventListener?.("change", listener);
        return () => media?.removeEventListener?.("change", listener);
      },
      read: () => media?.matches ?? false,
    };
  }, []);
  return useSyncExternalStore(motion.subscribe, motion.read, () => false);
}
