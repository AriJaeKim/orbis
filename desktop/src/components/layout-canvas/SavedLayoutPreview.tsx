import type { CSSProperties } from "react";
import { getModuleSpec, type SavedLayout } from "./layoutCanvasState";

export interface SavedLayoutPreviewProps {
  layout: SavedLayout;
  effectiveColumns: number;
  onApply: () => void;
  onCancel: () => void;
}

/** Read-only preview of a saved layout. The live canvas does not change until Apply. */
export function SavedLayoutPreview({ layout, effectiveColumns, onApply, onCancel }: SavedLayoutPreviewProps) {
  return (
    <div
      className="lc-layout-preview"
      role="region"
      aria-label={`Preview of saved layout ${layout.name}`}
      data-testid="saved-layout-preview"
      data-preview-layout={layout.name}
      data-preview-columns={effectiveColumns}
      onKeyDown={(event) => {
        if (event.key === "Escape") {
          event.preventDefault();
          onCancel();
        }
      }}
    >
      <div className="lc-layout-preview-head">
        <div className="lc-layout-preview-meta">
          <strong className="lc-layout-preview-title">
            Preview: {layout.name}
          </strong>
          <span className="lc-meta-pill">{layout.state.preset}</span>
          <span className="lc-meta-pill">
            {layout.state.tiles.length}{" "}
            {layout.state.tiles.length === 1 ? "tile" : "tiles"}
          </span>
          <span className="lc-layout-preview-note">
            Live dashboard unchanged until applied
          </span>
        </div>
        <div className="lc-layout-preview-actions">
          <button
            type="button"
            className="lc-btn lc-preview-apply-btn"
            data-testid="apply-saved-layout-preview"
            onClick={onApply}
          >
            Apply
          </button>
          <button
            type="button"
            className="lc-btn lc-preview-cancel-btn"
            data-testid="cancel-saved-layout-preview"
            onClick={onCancel}
          >
            Cancel
          </button>
        </div>
      </div>

      {layout.state.tiles.length === 0 ? (
        <div className="lc-layout-preview-empty" data-testid="saved-layout-preview-empty">
          Empty canvas ({layout.state.preset} preset)
        </div>
      ) : (
        <div
          className="lc-layout-preview-grid"
          data-testid="saved-layout-preview-grid"
          style={{
            gridTemplateColumns: `repeat(${effectiveColumns}, minmax(0, 1fr))`,
          }}
        >
          {layout.state.tiles.map((tile, index) => {
            const spec = getModuleSpec(tile.moduleId);
            const minimized = tile.minimized === true;
            const previewColSpan = Math.min(tile.colSpan, effectiveColumns);
            const previewRowSpan = minimized ? 1 : tile.rowSpan;
            const previewTileStyle: CSSProperties & {
              "--lc-preview-col-span"?: number;
              "--lc-preview-row-span"?: number;
            } = {
              gridColumn: effectiveColumns === 1 ? "1 / -1" : `span ${previewColSpan}`,
              gridRow: effectiveColumns === 1 ? "auto" : `span ${previewRowSpan}`,
              "--lc-preview-col-span": tile.colSpan,
              "--lc-preview-row-span": previewRowSpan,
            };
            return (
              <div
                key={tile.id}
                className={`lc-layout-preview-tile${minimized ? " is-minimized" : ""}`}
                style={previewTileStyle}
                data-preview-tile-id={tile.id}
                data-preview-module-id={tile.moduleId}
                data-preview-col-span={tile.colSpan}
                data-preview-row-span={tile.rowSpan}
                data-preview-order={index}
                data-preview-minimized={minimized ? "true" : "false"}
              >
                <span className="lc-layout-preview-tile-name">{spec.label}</span>
                <span className="lc-layout-preview-tile-geo">
                  {tile.colSpan}×{tile.rowSpan}
                  {minimized ? " · Minimized" : ""}
                </span>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
