import type { LayoutActions } from "./layoutActions";
import { MAX_ROW_SPAN, QUICK_COL_CHIPS, type LayoutModuleSpec, type LayoutTile } from "./layoutCanvasState";
import type { TileSizing } from "./LayoutTileCard";

export interface TileEditBarProps {
  tile: LayoutTile;
  index: number;
  tileCount: number;
  spec: LayoutModuleSpec;
  sizing: TileSizing;
  actions: LayoutActions;
}

/** Quick-width chips and keyboard move/resize buttons shown on a tile in edit mode. */
export function TileEditBar({ tile, index, tileCount, spec, sizing, actions }: TileEditBarProps) {
  const { canResize, displayedColSpan, effectiveMinCol, effectiveMaxCol, effectiveMinRow } = sizing;
  const { handleMoveBy, handleResize } = actions;
  return (
    <div
      className="lc-edit-bar"
      aria-label={`${spec.label} layout controls`}
      onClick={(event) => event.stopPropagation()}
    >
      {canResize && (
        <div className="lc-quick-chips" role="group" aria-label={`Quick width for ${spec.label}`}>
          {QUICK_COL_CHIPS.map((chip) => {
            const disabled =
              chip.colSpan < effectiveMinCol || chip.colSpan > effectiveMaxCol;
            const active = displayedColSpan === chip.colSpan;
            return (
              <button
                key={chip.label}
                type="button"
                className={`lc-chip-btn${active ? " is-active" : ""}`}
                aria-pressed={active}
                disabled={disabled}
                data-quick-size={`${tile.id}:${chip.label}`}
                onClick={() => handleResize(tile, chip.colSpan, tile.rowSpan)}
              >
                {chip.label}
              </button>
            );
          })}
        </div>
      )}

      <div className="lc-a11y-controls" role="group" aria-label={`Keyboard layout controls for ${spec.label}`}>
        <button
          type="button"
          className="lc-step-btn"
          disabled={index === 0}
          aria-label={`Move ${spec.label} Left`}
          data-action={`move-left:${tile.id}`}
          onClick={() => handleMoveBy(tile, -1)}
        >
          Move Left
        </button>
        <button
          type="button"
          className="lc-step-btn"
          disabled={index === tileCount - 1}
          aria-label={`Move ${spec.label} Right`}
          data-action={`move-right:${tile.id}`}
          onClick={() => handleMoveBy(tile, 1)}
        >
          Move Right
        </button>
        {canResize && (
          <>
            <button
              type="button"
              className="lc-step-btn"
              disabled={displayedColSpan <= effectiveMinCol}
              aria-label={`Make ${spec.label} Narrower`}
              data-action={`narrower:${tile.id}`}
              onClick={() => handleResize(tile, displayedColSpan - 1, tile.rowSpan)}
            >
              Narrower
            </button>
            <button
              type="button"
              className="lc-step-btn"
              disabled={displayedColSpan >= effectiveMaxCol}
              aria-label={`Make ${spec.label} Wider`}
              data-action={`wider:${tile.id}`}
              onClick={() => handleResize(tile, displayedColSpan + 1, tile.rowSpan)}
            >
              Wider
            </button>
            <button
              type="button"
              className="lc-step-btn"
              disabled={tile.rowSpan <= effectiveMinRow}
              aria-label={`Make ${spec.label} Shorter`}
              data-action={`shorter:${tile.id}`}
              onClick={() => handleResize(tile, null, tile.rowSpan - 1)}
            >
              Shorter
            </button>
            <button
              type="button"
              className="lc-step-btn"
              disabled={tile.rowSpan >= MAX_ROW_SPAN}
              aria-label={`Make ${spec.label} Taller`}
              data-action={`taller:${tile.id}`}
              onClick={() => handleResize(tile, null, tile.rowSpan + 1)}
            >
              Taller
            </button>
          </>
        )}
      </div>
    </div>
  );
}
