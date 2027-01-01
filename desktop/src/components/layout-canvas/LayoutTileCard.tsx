import type { CSSProperties, ReactNode } from "react";
import { TileChildElements } from "./ChildElements";
import type { LayoutActions } from "./layoutActions";
import {
  getModuleSpec,
  MAX_COL_SPAN,
  MIN_COL_SPAN,
  MIN_ROW_SPAN,
  type LayoutChildElement,
  type LayoutModuleSpec,
  type LayoutTile,
} from "./layoutCanvasState";
import { TileEditBar } from "./TileEditBar";
import type { TileGestureHandlers } from "./tileGestureHandlers";
import { TileResizeHandles } from "./TileResizeHandles";
import type { CanvasInteraction } from "./useCanvasInteraction";

export interface TileSizing {
  canResize: boolean;
  displayedColSpan: number;
  effectiveMinCol: number;
  effectiveMaxCol: number;
  effectiveMinRow: number;
}

function DefaultModuleBody({ tile, spec }: { tile: LayoutTile; spec: LayoutModuleSpec }) {
  return (
    <div className="lc-default-module" data-module-body={tile.moduleId}>
      <p className="lc-default-module-desc">{spec.description}</p>
      <div className="lc-default-module-meta">
        <span className="lc-meta-pill">{spec.category}</span>
        <span className="lc-meta-pill">
          {tile.colSpan}/12 cols · {tile.rowSpan} {tile.rowSpan === 1 ? "row" : "rows"}
        </span>
      </div>
    </div>
  );
}

export interface LayoutTileCardProps {
  tile: LayoutTile;
  index: number;
  tileCount: number;
  childElements: readonly LayoutChildElement[];
  tileIdSet: ReadonlySet<string>;
  interaction: CanvasInteraction;
  actions: LayoutActions;
  handlers: TileGestureHandlers;
  onOpenPickerAt: (slotIndex: number | null, invoker: HTMLButtonElement) => void;
  renderModule?: (tile: LayoutTile, spec: LayoutModuleSpec) => ReactNode;
  renderElement?: (element: LayoutChildElement) => ReactNode;
}

/** One module tile: header, edit controls, body, nested elements and resize handles. */
export function LayoutTileCard({
  tile,
  index,
  tileCount,
  childElements,
  tileIdSet,
  interaction,
  actions,
  handlers,
  onOpenPickerAt,
  renderModule,
  renderElement,
}: LayoutTileCardProps) {
  const { editMode, effectiveColumns, dragSourceId, dragTargetId, dragElementId, resizingTileId } = interaction;
  const { handleToggleMinimize, handleRemoveTile } = actions;
  const {
    onTileDragStart,
    onTileDragOver,
    onTileDragLeave,
    onTileDrop,
    onTileDragEnd,
    onTilePointerEnter,
    onTilePointerLeave,
    onTilePointerUp,
    onDragHandlePointerDown,
  } = handlers;
  const spec = getModuleSpec(tile.moduleId);
  const minimized = tile.minimized === true;
  const bodyId = `lc-tile-body-${tile.id}`;
  const effectiveMinCol = Math.max(MIN_COL_SPAN, spec.minColSpan);
  const effectiveMaxCol = Math.min(MAX_COL_SPAN, effectiveColumns);
  const displayedColSpan = Math.min(tile.colSpan, effectiveMaxCol);
  const effectiveMinRow = Math.max(MIN_ROW_SPAN, spec.minRowSpan);
  const canResize = effectiveColumns > 1;
  const isDragging = dragSourceId === tile.id;
  const isDropTarget = dragTargetId === tile.id;
  const isResizing = resizingTileId === tile.id;

  const tileStyle: CSSProperties & {
    "--lc-col-span"?: number;
    "--lc-row-span"?: number;
  } = {
    gridColumn: `span ${tile.colSpan}`,
    gridRow: minimized ? "span 1" : `span ${tile.rowSpan}`,
    "--lc-col-span": tile.colSpan,
    "--lc-row-span": minimized ? 1 : tile.rowSpan,
  };
  const sizing: TileSizing = { canResize, displayedColSpan, effectiveMinCol, effectiveMaxCol, effectiveMinRow };

  return (
    <article
        className={`lc-tile${minimized ? " is-minimized" : ""}${isDragging ? " is-dragging" : ""}${isDropTarget ? " is-drop-target" : ""}${isResizing ? " is-resizing" : ""}`}
        style={tileStyle}
        draggable={editMode}
        data-tile-id={tile.id}
        data-module-id={tile.moduleId}
        data-col-span={tile.colSpan}
        data-row-span={tile.rowSpan}
        data-order={index}
        data-minimized={minimized ? "true" : "false"}
        data-drop-target={isDropTarget ? "true" : "false"}
        onDragStart={(event) => onTileDragStart(event, tile)}
        onDragOver={(event) => onTileDragOver(event, tile)}
        onDragLeave={() => onTileDragLeave(tile)}
        onDrop={(event) => onTileDrop(event, tile)}
        onDragEnd={onTileDragEnd}
        onPointerEnter={(event) => onTilePointerEnter(event, tile)}
        onPointerLeave={(event) => onTilePointerLeave(event, tile)}
        onPointerUp={(event) => onTilePointerUp(event, tile)}
      >
        {editMode && (
          <button
            type="button"
            className="lc-insert-slot lc-insert-before"
            data-insert-slot={index}
            aria-label={`Insert module before ${spec.label} at position ${index + 1}`}
            onClick={(event) => {
              event.stopPropagation();
              onOpenPickerAt(index, event.currentTarget);
            }}
          >
            + Insert Here
          </button>
        )}

        <header className="lc-tile-header">
          {editMode && (
            <span
              className="lc-drag-grip"
              data-drag-handle={tile.id}
              aria-hidden="true"
              title={`Drag to move ${spec.label}`}
              onPointerDown={(event) => onDragHandlePointerDown(event, tile)}
            >
              ::
            </span>
          )}

          <button
            type="button"
            className="lc-tile-title-btn"
            data-testid={`tile-header-${tile.id}`}
            aria-expanded={!minimized}
            aria-controls={bodyId}
            onClick={() => handleToggleMinimize(tile)}
          >
            <span className="lc-tile-title">{spec.label}</span>
            {minimized ? (
              <span className="lc-tile-min-hint">Minimized · click bar to open</span>
            ) : (
              <span className="lc-tile-span-badge">
                {tile.colSpan}×{tile.rowSpan}
              </span>
            )}
          </button>

          {editMode && (
            <button
              type="button"
              className="lc-remove-btn"
              data-remove-tile={tile.id}
              aria-label={`Remove ${spec.label}`}
              onClick={(event) => {
                event.stopPropagation();
                handleRemoveTile(tile);
              }}
            >
              Remove
            </button>
          )}
        </header>


      {editMode && (
        <TileEditBar
          tile={tile}
          index={index}
          tileCount={tileCount}
          spec={spec}
          sizing={sizing}
          actions={actions}
        />
      )}

      {!minimized && (
        <div className="lc-tile-body" id={bodyId}>
          {renderModule ? renderModule(tile, spec) : <DefaultModuleBody tile={tile} spec={spec} />}
          <TileChildElements
            tile={tile}
            childElements={childElements}
            editMode={editMode}
            dragElementId={dragElementId}
            tileIdSet={tileIdSet}
            renderElement={renderElement}
            actions={actions}
            handlers={handlers}
          />
        </div>
      )}

      {editMode && !minimized && canResize && (
        <TileResizeHandles tile={tile} spec={spec} sizing={sizing} handlers={handlers} />
      )}
    </article>
  );
}
