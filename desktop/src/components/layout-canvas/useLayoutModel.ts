// Owns the active layout: loading, commits, persistence and parent notification.

import { useEffect, useRef, useState } from "react";
import {
  loadLayoutCanvasState,
  normalizeChildElements,
  saveLayoutCanvasState,
  type LayoutCanvasState,
  type LayoutChildElement,
  type LayoutPresetId,
  type StorageLike,
} from "./layoutCanvasState";

export interface LayoutModelOptions {
  storage?: StorageLike | null;
  initialPreset: LayoutPresetId;
  initialElements?: readonly LayoutChildElement[];
  onLayoutChange?: (nextState: LayoutCanvasState) => void;
}

export function useLayoutModel({
  storage,
  initialPreset,
  initialElements,
  onLayoutChange,
}: LayoutModelOptions) {
  const [layoutState, setLayoutState] = useState<LayoutCanvasState>(() => {
    const loaded = loadLayoutCanvasState(storage, initialPreset);
    if (!loaded.elements && initialElements && initialElements.length > 0) {
      return {
        ...loaded,
        elements: normalizeChildElements(initialElements, loaded.tiles),
      };
    }
    return loaded;
  });
  const [selectedSavedLayout, setSelectedSavedLayout] = useState("");
  const [previewedSavedLayoutName, setPreviewedSavedLayoutName] = useState<string | null>(null);
  const [announcement, setAnnouncement] = useState<string>("");
  const [storageWarning, setStorageWarning] = useState(false);

  const stateRef = useRef<LayoutCanvasState>(layoutState);
  stateRef.current = layoutState;
  const lastPersistedStateRef = useRef<LayoutCanvasState>(layoutState);
  const lastNotifiedStateRef = useRef<LayoutCanvasState>(layoutState);
  const onLayoutChangeRef = useRef(onLayoutChange);
  onLayoutChangeRef.current = onLayoutChange;

  const commitState = (
    updater: (prev: LayoutCanvasState) => LayoutCanvasState,
    statusText?: string,
  ) => {
    setLayoutState((prev) => updater(prev));
    setSelectedSavedLayout("");
    setPreviewedSavedLayoutName(null);
    if (statusText) {
      setAnnouncement(statusText);
    }
  };

  // Persist layout changes and notify parent strictly after commit (StrictMode-safe).
  // eslint-disable-next-line no-restricted-syntax -- Writes to external localStorage and notifies the parent only after commit.
  useEffect(() => {
    if (lastPersistedStateRef.current !== layoutState) {
      const saved = saveLayoutCanvasState(layoutState, storage);
      if (saved) lastPersistedStateRef.current = layoutState;
      setStorageWarning(!saved);
    }
    if (lastNotifiedStateRef.current !== layoutState) {
      lastNotifiedStateRef.current = layoutState;
      onLayoutChangeRef.current?.(layoutState);
    }
  }, [layoutState, storage]);

  return {
    layoutState,
    stateRef,
    lastPersistedStateRef,
    commitState,
    selectedSavedLayout,
    setSelectedSavedLayout,
    previewedSavedLayoutName,
    setPreviewedSavedLayoutName,
    announcement,
    setAnnouncement,
    storageWarning,
    setStorageWarning,
  };
}

export type LayoutModel = ReturnType<typeof useLayoutModel>;
