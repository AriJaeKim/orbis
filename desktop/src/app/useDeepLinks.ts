// Opens the view named by an `orbis://view/<name>` link that the Tauri shell stored.

import { useEffect, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { isLiveTauri } from "../api";
import { resolveRoute, type Route } from "../routeRegistry";

/// Raised by the Tauri shell after it stores an allowlisted `orbis://view/<name>` link.
const DEEP_LINK_EVENT = "orbis:deep-link";

export function useDeepLinks(selectView: (id: Route) => void, onViewIntent: (id: Route) => void, openEstop: () => void) {
  const selectViewRef = useRef(selectView);
  selectViewRef.current = selectView;
  // eslint-disable-next-line no-restricted-syntax -- Tauri deep-link event subscription.
  useEffect(() => {
    if (!isLiveTauri()) return undefined;
    const openLinkedView = async () => {
      try {
        // Rust only hands out names from its allowlist; an unknown one is still ignored here.
        const name = await invoke<string | null>("take_deep_link");
        if (name === "estop") openEstop();
        const target = resolveRoute(name === "estop" ? "panels" : name);
        if (!target) return;
        onViewIntent(target);
        selectViewRef.current(target);
      } catch {
        // An older shell has no deep-link command; the current view stays.
      }
    };
    const onLink = () => void openLinkedView();
    onLink();
    window.addEventListener(DEEP_LINK_EVENT, onLink);
    return () => window.removeEventListener(DEEP_LINK_EVENT, onLink);
  }, []);
}
