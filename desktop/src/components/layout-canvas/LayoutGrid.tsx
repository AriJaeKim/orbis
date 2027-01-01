import type { ReactNode } from "react";
import { DetachedElementCard } from "./ChildElements";
import type { LayoutActions } from "./layoutActions";
import type {
  LayoutCanvasState,
  LayoutChildElement,
  LayoutModuleSpec,
  LayoutTile,
} from "./layoutCanvasState";
import { LayoutTileCard } from "./LayoutTileCard";
import type { TileGestureHandlers } from "./tileGestureHandlers";
import type { CanvasInteraction } from "./useCanvasInteraction";

export interface LayoutGridProps {
  layoutState: LayoutCanvasState;
  interaction: CanvasInteraction;
  actions: LayoutActions;
  handlers: TileGestureHandlers;
  onOpenPickerAt: (slotIndex: number | null, invoker: HTMLButtonElement) => void;
  renderModule?: (tile: LayoutTile, spec: LayoutModuleSpec) => ReactNode;
  renderElement?: (element: LayoutChildElement) => ReactNode;
}

/** The 12-column grid: tiles, detached elements, element dropzone and the end insert slot. */
export function LayoutGrid({
  layoutState,
  interaction,
  actions,
  handlers,
  onOpenPickerAt,
  renderModule,
  renderElement,
}: LayoutGridProps) {
  const { editMode, dragElementId, gridDropActive, setGridDropActive, gridRef } = interaction;
  const { onGridDropElement } = handlers;
  const childElements = layoutState.elements ?? [];
  const detachedElements = childElements.filter((el) => el.parentTileId === null);
  const tileIdSet = new Set(layoutState.tiles.map((tile) => tile.id));

  return (
    <div
      ref={gridRef}
      className={`lc-grid${gridDropActive ? " is-element-drop-target" : ""}`}
      data-testid="layout-grid"
      data-tile-count={layoutState.tiles.length}
      onDragOver={(event) => {
        if (!editMode || !dragElementId) return;
        event.preventDefault();
        if (!gridDropActive) setGridDropActive(true);
      }}
      onDragLeave={(event) => {
        if (event.currentTarget === event.target) setGridDropActive(false);
      }}
      onDrop={onGridDropElement}
    >
      {layoutState.tiles.map((tile, index) => (
        <LayoutTileCard
          key={tile.id}
          tile={tile}
          index={index}
          tileCount={layoutState.tiles.length}
          childElements={childElements}
          tileIdSet={tileIdSet}
          interaction={interaction}
          actions={actions}
          handlers={handlers}
          onOpenPickerAt={onOpenPickerAt}
          renderModule={renderModule}
          renderElement={renderElement}
        />
      ))}

      {detachedElements.map((el) => (
        <DetachedElementCard
          key={el.id}
          element={el}
          editMode={editMode}
          dragElementId={dragElementId}
          tileIdSet={tileIdSet}
          renderElement={renderElement}
          actions={actions}
          handlers={handlers}
        />
      ))}

      {editMode && dragElementId && (
        <div
          className={`lc-grid-dropzone${gridDropActive ? " is-active" : ""}`}
          data-testid="layout-grid-dropzone"
          onDragOver={(event) => {
            event.preventDefault();
            setGridDropActive(true);
          }}
          onDragLeave={() => setGridDropActive(false)}
          onDrop={onGridDropElement}
        >
          Drop element here to place it directly on the main layout grid
        </div>
      )}

      {editMode && (
        <button
          type="button"
          className="lc-insert-slot lc-insert-end"
          data-insert-slot={layoutState.tiles.length}
          aria-label={`Insert module at end of canvas (position ${layoutState.tiles.length + 1})`}
          onClick={(event) => onOpenPickerAt(layoutState.tiles.length, event.currentTarget)}
        >
          + Insert Here
        </button>
      )}
    </div>
  );
}
