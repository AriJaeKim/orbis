// Named saved layouts: save, blind preview, apply, cancel and delete.

import { useEffect, useRef, useState } from "react";
import {
  deleteNamedLayout,
  loadSavedLayouts,
  MAX_SAVED_LAYOUTS,
  resolveLayoutStorage,
  saveNamedLayout,
  type LayoutCanvasState,
  type SavedLayout,
  type StorageLike,
} from "./layoutCanvasState";
import type { LayoutModel } from "./useLayoutModel";

function cloneLayoutCanvasState(state: LayoutCanvasState): LayoutCanvasState {
  return {
    version: state.version,
    preset: state.preset,
    tiles: state.tiles.map((tile) => ({ ...tile })),
    ...(state.elements && state.elements.length > 0
      ? { elements: state.elements.map((el) => ({ ...el })) }
      : {}),
  };
}

export function useSavedLayouts(
  model: LayoutModel,
  storage: StorageLike | null | undefined,
  pickerOpen: boolean,
) {
  const {
    stateRef,
    lastPersistedStateRef,
    commitState,
    selectedSavedLayout,
    setSelectedSavedLayout,
    previewedSavedLayoutName,
    setPreviewedSavedLayoutName,
    setAnnouncement,
    setStorageWarning,
  } = model;
  const [savedLayouts, setSavedLayouts] = useState<SavedLayout[]>(() => loadSavedLayouts(storage));
  const [savedLayoutName, setSavedLayoutName] = useState("");
  const savedLayoutSelectRef = useRef<HTMLSelectElement | null>(null);
  const restoreSavedLayoutFocusRef = useRef<boolean>(false);

  // Close saved-layout blind preview on Escape and restore focus to the layout picker on cancel.
  // eslint-disable-next-line no-restricted-syntax -- Subscribes to document Escape and restores DOM focus after the preview closes.
  useEffect(() => {
    if (!previewedSavedLayoutName) {
      if (restoreSavedLayoutFocusRef.current) {
        restoreSavedLayoutFocusRef.current = false;
        savedLayoutSelectRef.current?.focus();
      }
      return undefined;
    }
    if (typeof document === "undefined") return undefined;
    const onKeyDown = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape" && !pickerOpen) {
        event.preventDefault?.();
        restoreSavedLayoutFocusRef.current = true;
        setPreviewedSavedLayoutName(null);
        setAnnouncement("Canceled saved layout preview.");
      }
    };
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [previewedSavedLayoutName, pickerOpen]);

  const handleSaveNamedLayout = () => {
    const result = saveNamedLayout(savedLayoutName, stateRef.current, storage);
    if (result.status === "storage-error") {
      setStorageWarning(true);
      setAnnouncement("Could not save the named layout to local storage.");
      return;
    }
    if (result.status !== "saved") {
      setAnnouncement(result.status === "limit"
        ? `You can keep up to ${MAX_SAVED_LAYOUTS} saved layouts.`
        : "Enter a valid layout name.");
      return;
    }
    const name = savedLayoutName.trim();
    setStorageWarning(lastPersistedStateRef.current !== stateRef.current);
    setSavedLayouts(result.layouts);
    setPreviewedSavedLayoutName(null);
    setSelectedSavedLayout(name);
    setSavedLayoutName("");
    setAnnouncement(`Saved ${name} layout.`);
  };

  const previewedSavedLayout = previewedSavedLayoutName
    ? (savedLayouts.find((item) => item.name === previewedSavedLayoutName) ?? null)
    : null;
  const activeSavedLayoutTarget = previewedSavedLayoutName ?? selectedSavedLayout;

  const handleSelectSavedLayout = (name: string) => {
    if (!name) {
      setPreviewedSavedLayoutName(null);
      setSelectedSavedLayout("");
      return;
    }
    const selected = savedLayouts.find((item) => item.name === name);
    if (!selected) return;
    setPreviewedSavedLayoutName(selected.name);
    const tileCount = selected.state.tiles.length;
    setAnnouncement(
      `Previewing ${selected.name} layout (${tileCount} ${tileCount === 1 ? "tile" : "tiles"}). Apply to switch or Cancel to keep current layout.`,
    );
  };

  const handleApplySavedLayoutPreview = () => {
    if (!previewedSavedLayoutName) return;
    const store = resolveLayoutStorage(storage);
    const latestLayouts = store ? loadSavedLayouts(storage) : savedLayouts;
    const target = latestLayouts.find((item) => item.name === previewedSavedLayoutName) ?? null;
    if (store) {
      setSavedLayouts(latestLayouts);
    }
    if (!target) {
      if (
        selectedSavedLayout === previewedSavedLayoutName ||
        (selectedSavedLayout && !latestLayouts.some((item) => item.name === selectedSavedLayout))
      ) {
        setSelectedSavedLayout("");
      }
      restoreSavedLayoutFocusRef.current = true;
      setPreviewedSavedLayoutName(null);
      setAnnouncement(`Saved layout ${previewedSavedLayoutName} is no longer available.`);
      return;
    }
    const nextState = cloneLayoutCanvasState(target.state);
    restoreSavedLayoutFocusRef.current = false;
    commitState(() => nextState, `Applied ${target.name} layout.`);
    setSelectedSavedLayout(target.name);
  };

  const handleCancelSavedLayoutPreview = () => {
    if (!previewedSavedLayoutName) return;
    restoreSavedLayoutFocusRef.current = true;
    setPreviewedSavedLayoutName(null);
    setAnnouncement("Canceled saved layout preview.");
  };

  const handleDeleteNamedLayout = () => {
    const targetName = activeSavedLayoutTarget;
    if (!targetName) return;
    const next = deleteNamedLayout(targetName, storage);
    if (!next) {
      setStorageWarning(true);
      setAnnouncement("Could not delete the named layout from local storage.");
      return;
    }
    setStorageWarning(lastPersistedStateRef.current !== stateRef.current);
    setSavedLayouts(next);
    if (previewedSavedLayoutName === targetName) {
      setPreviewedSavedLayoutName(null);
    }
    if (selectedSavedLayout === targetName) {
      setSelectedSavedLayout("");
    }
    setAnnouncement(`Deleted ${targetName} layout.`);
  };

  return {
    savedLayouts,
    savedLayoutName,
    setSavedLayoutName,
    savedLayoutSelectRef,
    previewedSavedLayoutName,
    previewedSavedLayout,
    activeSavedLayoutTarget,
    handleSaveNamedLayout,
    handleSelectSavedLayout,
    handleApplySavedLayoutPreview,
    handleCancelSavedLayoutPreview,
    handleDeleteNamedLayout,
  };
}

export type SavedLayoutsState = ReturnType<typeof useSavedLayouts>;
