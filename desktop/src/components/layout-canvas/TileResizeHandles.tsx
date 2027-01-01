import type { LayoutModuleSpec, LayoutTile } from "./layoutCanvasState";
import type { TileSizing } from "./LayoutTileCard";
import type { TileGestureHandlers } from "./tileGestureHandlers";

export interface TileResizeHandlesProps {
  tile: LayoutTile;
  spec: LayoutModuleSpec;
  sizing: TileSizing;
  handlers: TileGestureHandlers;
}

/** Edge (width) and corner (width and height) resize separators. */
export function TileResizeHandles({ tile, spec, sizing, handlers }: TileResizeHandlesProps) {
  const { displayedColSpan, effectiveMinCol, effectiveMaxCol } = sizing;
  const { onResizePointerDown, onResizePointerMove, onResizePointerUp, onResizeKeyDown } = handlers;
  return (
    <>
      <div
        role="separator"
        tabIndex={0}
        aria-orientation="vertical"
        aria-label={`Resize ${spec.label} width`}
        aria-valuemin={effectiveMinCol}
        aria-valuemax={effectiveMaxCol}
        aria-valuenow={displayedColSpan}
        className="lc-resize-edge"
        data-resize-handle="col"
        data-resize-tile={tile.id}
        onPointerDown={(event) => onResizePointerDown(event, tile, "col")}
        onPointerMove={onResizePointerMove}
        onPointerUp={onResizePointerUp}
        onKeyDown={(event) => onResizeKeyDown(event, tile, "col")}
      />
      <div
        role="separator"
        tabIndex={0}
        aria-label={`Resize ${spec.label} width and height`}
        aria-valuemin={effectiveMinCol}
        aria-valuemax={effectiveMaxCol}
        aria-valuenow={displayedColSpan}
        className="lc-resize-corner"
        data-resize-handle="both"
        data-resize-tile={tile.id}
        onPointerDown={(event) => onResizePointerDown(event, tile, "both")}
        onPointerMove={onResizePointerMove}
        onPointerUp={onResizePointerUp}
        onKeyDown={(event) => onResizeKeyDown(event, tile, "both")}
      />
    </>
  );
}
