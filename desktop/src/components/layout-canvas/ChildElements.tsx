import type { CSSProperties, ReactNode } from "react";
import type { LayoutActions } from "./layoutActions";
import {
  DETACHED_ELEMENT_DEFAULT_COL_SPAN,
  DETACHED_ELEMENT_DEFAULT_ROW_SPAN,
  type LayoutChildElement,
  type LayoutTile,
} from "./layoutCanvasState";
import type { TileGestureHandlers } from "./tileGestureHandlers";

interface SharedElementProps {
  editMode: boolean;
  dragElementId: string | null;
  tileIdSet: ReadonlySet<string>;
  renderElement?: (element: LayoutChildElement) => ReactNode;
  actions: LayoutActions;
  handlers: TileGestureHandlers;
}

export interface TileChildElementsProps extends SharedElementProps {
  tile: LayoutTile;
  childElements: readonly LayoutChildElement[];
}

/** Child elements currently nested inside one container tile. */
export function TileChildElements({
  tile,
  childElements,
  editMode,
  dragElementId,
  tileIdSet,
  renderElement,
  actions,
  handlers,
}: TileChildElementsProps) {
  const { handleDetachElement, handleReturnElement } = actions;
  const { onElementDragStart, onTileDragEnd } = handlers;
  if (!childElements.some((el) => el.parentTileId === tile.id)) return null;
  return (
    <div className="lc-child-elements" data-tile-elements={tile.id}>
      {childElements
        .filter((el) => el.parentTileId === tile.id)
        .map((el) => {
          const movedFromOrigin = el.parentTileId !== el.originTileId;
          const canReturn = movedFromOrigin && tileIdSet.has(el.originTileId);
          return (
            <div
              key={el.id}
              className={`lc-child-element${dragElementId === el.id ? " is-dragging" : ""}`}
              draggable={editMode}
              data-child-element-id={el.id}
              data-origin-tile-id={el.originTileId}
              data-parent-tile-id={tile.id}
              onDragStart={(event) => onElementDragStart(event, el)}
              onDragEnd={onTileDragEnd}
            >
              <div className="lc-child-element-head">
                <span className="lc-child-element-title">{el.label}</span>
                {editMode && (
                  <div className="lc-child-element-actions">
                    <button
                      type="button"
                      className="lc-step-btn"
                      data-detach-element={el.id}
                      onClick={() => handleDetachElement(el)}
                    >
                      Move to Grid
                    </button>
                    {canReturn && (
                      <button
                        type="button"
                        className="lc-step-btn"
                        data-return-element={el.id}
                        onClick={() => handleReturnElement(el)}
                      >
                        Return
                      </button>
                    )}
                  </div>
                )}
              </div>
              {renderElement && (
                <div className="lc-child-element-body">{renderElement(el)}</div>
              )}
            </div>
          );
        })}
    </div>
  );
}

export interface DetachedElementCardProps extends SharedElementProps {
  element: LayoutChildElement;
}

/** A child element placed directly on the main grid. */
export function DetachedElementCard({
  element: el,
  editMode,
  dragElementId,
  tileIdSet,
  renderElement,
  actions,
  handlers,
}: DetachedElementCardProps) {
  const { handleReturnElement } = actions;
  const { onElementDragStart, onTileDragEnd } = handlers;
  const colSpan = el.colSpan ?? DETACHED_ELEMENT_DEFAULT_COL_SPAN;
  const rowSpan = el.rowSpan ?? DETACHED_ELEMENT_DEFAULT_ROW_SPAN;
  const canReturn = tileIdSet.has(el.originTileId);
  const detachedStyle: CSSProperties & {
    "--lc-col-span"?: number;
    "--lc-row-span"?: number;
  } = {
    gridColumn: `span ${colSpan}`,
    gridRow: `span ${rowSpan}`,
    "--lc-col-span": colSpan,
    "--lc-row-span": rowSpan,
  };
  return (
    <div
      className={`lc-tile lc-detached-element${dragElementId === el.id ? " is-dragging" : ""}`}
      style={detachedStyle}
      draggable={editMode}
      data-detached-element-id={el.id}
      data-origin-tile-id={el.originTileId}
      onDragStart={(event) => onElementDragStart(event, el)}
      onDragEnd={onTileDragEnd}
    >
      <header className="lc-tile-header">
        <span className="lc-tile-title">{el.label}</span>
        <span className="lc-meta-pill">Detached</span>
        {canReturn && (
          <button
            type="button"
            className="lc-step-btn"
            data-return-element={el.id}
            onClick={() => handleReturnElement(el)}
          >
            Return
          </button>
        )}
      </header>
      {renderElement && <div className="lc-tile-body">{renderElement(el)}</div>}
    </div>
  );
}
