import {
  filterModuleCatalog,
  LAYOUT_MODULE_CATEGORIES,
  type LayoutCanvasState,
  type LayoutModuleId,
} from "./layoutCanvasState";
import type { ModulePickerState } from "./useModulePicker";

export interface ModulePickerProps {
  layoutState: LayoutCanvasState;
  picker: ModulePickerState;
  onInsertModule: (moduleId: LayoutModuleId) => void;
}

/** The "+ Add Element" button and its searchable module popover. */
export function ModulePicker({ layoutState, picker, onInsertModule }: ModulePickerProps) {
  const {
    pickerOpen,
    insertSlotIndex,
    searchQuery,
    setSearchQuery,
    selectedCategory,
    setSelectedCategory,
    pickerRef,
    pickerSearchRef,
    addElementRef,
    closePicker,
    handleOpenPickerAt,
  } = picker;
  const filteredModules = filterModuleCatalog(searchQuery, selectedCategory);
  const activeCounts = layoutState.tiles.reduce<Record<string, number>>((acc, tile) => {
    acc[tile.moduleId] = (acc[tile.moduleId] ?? 0) + 1;
    return acc;
  }, {});

  const resolvedSlotLabel =
    insertSlotIndex === null
      ? `End of canvas (Position #${layoutState.tiles.length + 1})`
      : `Position #${insertSlotIndex + 1}`;

  return (
    <div className="lc-picker-anchor" ref={pickerRef}>
      <button
        ref={addElementRef}
        type="button"
        className="lc-btn lc-add-btn"
        aria-haspopup="dialog"
        aria-expanded={pickerOpen}
        aria-controls="lc-add-element-popover"
        data-testid="add-element-btn"
        onClick={(event) => {
          if (pickerOpen) {
            closePicker();
          } else {
            handleOpenPickerAt(null, event.currentTarget);
          }
        }}
      >
        + Add Element
      </button>

      {pickerOpen && (
        <div
          id="lc-add-element-popover"
          className="lc-picker-popover"
          role="dialog"
          aria-label="Add module to canvas"
          data-testid="add-element-popover"
          data-insert-slot={insertSlotIndex ?? layoutState.tiles.length}
        >
          <div className="lc-picker-head">
            <div className="lc-picker-title-row">
              <strong className="lc-picker-title">Add Module</strong>
              <button
                type="button"
                className="lc-picker-close"
                aria-label="Close module picker"
                onClick={closePicker}
              >
                Close
              </button>
            </div>
            <div className="lc-picker-slot-note" data-testid="picker-slot-note">
              Inserting at: <strong>{resolvedSlotLabel}</strong>
            </div>
            <input
              ref={pickerSearchRef}
              type="search"
              className="lc-picker-search"
              placeholder="Search modules..."
              aria-label="Search modules"
              value={searchQuery}
              onChange={(event) => setSearchQuery(event.target.value)}
            />
            <div className="lc-picker-cats" role="group" aria-label="Filter modules by category">
              <button
                type="button"
                className={`lc-cat-chip${selectedCategory === "all" ? " is-active" : ""}`}
                aria-pressed={selectedCategory === "all"}
                onClick={() => setSelectedCategory("all")}
              >
                All
              </button>
              {LAYOUT_MODULE_CATEGORIES.map((cat) => (
                <button
                  key={cat.id}
                  type="button"
                  className={`lc-cat-chip${selectedCategory === cat.id ? " is-active" : ""}`}
                  aria-pressed={selectedCategory === cat.id}
                  onClick={() => setSelectedCategory(cat.id)}
                >
                  {cat.label}
                </button>
              ))}
            </div>
          </div>

          <div className="lc-picker-list" role="list">
            {filteredModules.length === 0 ? (
              <div className="lc-picker-empty">No modules match "{searchQuery}".</div>
            ) : (
              filteredModules.map((spec) => {
                const count = activeCounts[spec.id] ?? 0;
                return (
                  <div key={spec.id} role="listitem">
                    <button
                      type="button"
                      className="lc-picker-item"
                      data-pick-module={spec.id}
                      onClick={() => onInsertModule(spec.id)}
                    >
                      <span className="lc-picker-item-main">
                        <span className="lc-picker-item-title">{spec.label}</span>
                        <span className="lc-picker-item-desc">{spec.description}</span>
                      </span>
                      <span className="lc-picker-item-meta">
                        <span className="lc-meta-pill">{spec.defaultColSpan}/12</span>
                        {count > 0 && (
                          <span className="lc-meta-pill is-on-canvas">
                            On canvas ({count})
                          </span>
                        )}
                      </span>
                    </button>
                  </div>
                );
              })
            )}
          </div>
        </div>
      )}
    </div>
  );
}
