import type { ReactNode } from "react";
import { PUBLIC_BRAND_TITLE } from "../../releaseUx";
import { createLayoutActions } from "./layoutActions";
import type {
  LayoutCanvasState,
  LayoutChildElement,
  LayoutModuleSpec,
  LayoutPresetId,
  LayoutTile,
  StorageLike,
} from "./layoutCanvasState";
import { LayoutGrid } from "./LayoutGrid";
import { LayoutToolbar } from "./LayoutToolbar";
import { SavedLayoutPreview } from "./SavedLayoutPreview";
import { createTileGestureHandlers } from "./tileGestureHandlers";
import { useCanvasInteraction } from "./useCanvasInteraction";
import { useLayoutModel } from "./useLayoutModel";
import { useModulePicker } from "./useModulePicker";
import { useSavedLayouts } from "./useSavedLayouts";
import "./layout-canvas.css";

export interface DesktopLayoutCanvasProps {
  /** Optional custom renderer for each module tile body. */
  renderModule?: (tile: LayoutTile, spec: LayoutModuleSpec) => ReactNode;
  /** Optional nested elements inside container tiles that can be dragged out to other tiles or onto the main grid. */
  initialElements?: readonly LayoutChildElement[];
  /** Optional custom renderer for a nested or detached child element. */
  renderElement?: (element: LayoutChildElement) => ReactNode;
  /** Optional storage adapter (defaults to globalThis.localStorage when available). */
  storage?: StorageLike | null;
  /** Fallback preset when storage is empty or corrupt. Defaults to "Default". */
  initialPreset?: LayoutPresetId;
  /** Initial Edit Layout unlocked state. Defaults to false (locked). */
  initialEditMode?: boolean;
  /** Called whenever layout state changes (reorder, resize, add, remove, minimize, preset reset). */
  onLayoutChange?: (nextState: LayoutCanvasState) => void;
  /** Optional extra CSS class on the canvas root. */
  className?: string;
}

export function DesktopLayoutCanvas(props: DesktopLayoutCanvasProps) {
  const {
    renderModule,
    initialElements,
    renderElement,
    storage,
    initialPreset = "Default",
    initialEditMode = false,
    onLayoutChange,
    className = "",
  } = props;

  const model = useLayoutModel({ storage, initialPreset, initialElements, onLayoutChange });
  const interaction = useCanvasInteraction(model, initialEditMode);
  const picker = useModulePicker();
  const saved = useSavedLayouts(model, storage, picker.pickerOpen);
  const { layoutState, lastPersistedStateRef, announcement, storageWarning } = model;
  const { editMode, effectiveColumns } = interaction;
  const { handleOpenPickerAt } = picker;
  const actions = createLayoutActions(model, picker, effectiveColumns);
  const handlers = createTileGestureHandlers(model, interaction, actions);
  const { handleResetPreset } = actions;

  return (
    <section
      className={`lc-root${editMode ? " is-editing" : ""}${className ? ` ${className}` : ""}`}
      aria-label="Desktop modular layout canvas"
      data-edit-mode={editMode ? "true" : "false"}
      data-preset={layoutState.preset}
    >
      <LayoutToolbar
        layoutState={layoutState}
        editMode={editMode}
        onToggleEditMode={interaction.handleToggleEditMode}
        picker={picker}
        saved={saved}
        actions={actions}
      />

      <div className="sr-only" aria-live="polite" data-testid="layout-live-region">
        {announcement}
      </div>
      {storageWarning && (
        <div className="banner warn" role="alert">
          {lastPersistedStateRef.current !== layoutState
            ? "Layout changes could not be saved and are available only for this session."
            : "A layout change could not be written to local storage."}
        </div>
      )}

      {saved.previewedSavedLayout && (
        <SavedLayoutPreview
          layout={saved.previewedSavedLayout}
          effectiveColumns={effectiveColumns}
          onApply={saved.handleApplySavedLayoutPreview}
          onCancel={saved.handleCancelSavedLayoutPreview}
        />
      )}

      {layoutState.tiles.length === 0 ? (
        <div className="lc-empty-state" data-testid="layout-empty-state">
          <p className="lc-empty-title">No modules on the canvas yet.</p>
          <p className="lc-empty-sub">
            Insert any {PUBLIC_BRAND_TITLE} module or restore the {layoutState.preset} preset.
          </p>
          <div className="lc-empty-actions">
            <button
              type="button"
              className="lc-btn lc-add-btn"
              data-insert-slot={0}
              onClick={(event) => handleOpenPickerAt(0, event.currentTarget)}
            >
              + Insert Here
            </button>
            <button
              type="button"
              className="lc-btn lc-reset-btn"
              onClick={handleResetPreset}
            >
              Reset Preset
            </button>
          </div>
        </div>
      ) : (
        <LayoutGrid
          layoutState={layoutState}
          interaction={interaction}
          actions={actions}
          handlers={handlers}
          onOpenPickerAt={handleOpenPickerAt}
          renderModule={renderModule}
          renderElement={renderElement}
        />
      )}
    </section>
  );
}
