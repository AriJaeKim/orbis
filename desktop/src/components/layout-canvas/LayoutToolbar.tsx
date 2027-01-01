import type { LayoutActions } from "./layoutActions";
import { LAYOUT_PRESET_IDS, LAYOUT_PRESET_META, type LayoutCanvasState } from "./layoutCanvasState";
import { ModulePicker } from "./ModulePicker";
import type { ModulePickerState } from "./useModulePicker";
import type { SavedLayoutsState } from "./useSavedLayouts";

export interface LayoutToolbarProps {
  layoutState: LayoutCanvasState;
  editMode: boolean;
  onToggleEditMode: () => void;
  picker: ModulePickerState;
  saved: SavedLayoutsState;
  actions: LayoutActions;
}

/** Preset switcher, saved layouts, edit toggle, module picker and reset controls. */
export function LayoutToolbar({
  layoutState,
  editMode,
  onToggleEditMode,
  picker,
  saved,
  actions,
}: LayoutToolbarProps) {
  const {
    savedLayouts,
    savedLayoutName,
    setSavedLayoutName,
    savedLayoutSelectRef,
    previewedSavedLayoutName,
    activeSavedLayoutTarget,
    handleSaveNamedLayout,
    handleSelectSavedLayout,
    handleCancelSavedLayoutPreview,
    handleDeleteNamedLayout,
  } = saved;
  const { handleSelectPreset, handleResetPreset, handleInsertModule, handleResetAllElements } = actions;
  const hasMovedElements = (layoutState.elements ?? []).some((el) => el.parentTileId !== el.originTileId);

  return (
    <div className="lc-toolbar" role="toolbar" aria-label="Layout canvas controls">
      <div className="lc-toolbar-group lc-presets" role="group" aria-label="Layout presets">
        {LAYOUT_PRESET_IDS.map((presetId) => {
          const active = layoutState.preset === presetId;
          return (
            <button
              key={presetId}
              type="button"
              className={`lc-preset-btn${active ? " is-active" : ""}`}
              aria-pressed={active}
              title={LAYOUT_PRESET_META[presetId].tagline}
              data-preset-btn={presetId}
              onClick={() => handleSelectPreset(presetId)}
            >
              {presetId}
            </button>
          );
        })}
      </div>

      <div className="lc-toolbar-group lc-toolbar-actions">
        <div className="lc-saved-layouts" role="group" aria-label="Saved layouts">
          <input
            type="text"
            aria-label="Saved layout name"
            placeholder="Name this layout"
            maxLength={40}
            value={savedLayoutName}
            onChange={(event) => setSavedLayoutName(event.target.value)}
          />
          <button type="button" className="lc-btn" data-testid="save-named-layout" onClick={handleSaveNamedLayout}>
            Save Layout
          </button>
          <select
            ref={savedLayoutSelectRef}
            aria-label="Saved dashboard layout"
            value={activeSavedLayoutTarget}
            onChange={(event) => handleSelectSavedLayout(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Escape" && previewedSavedLayoutName) {
                event.preventDefault();
                handleCancelSavedLayoutPreview();
              }
            }}
          >
            <option value="">Saved layouts ({savedLayouts.length})</option>
            {savedLayouts.map((item) => <option key={item.name} value={item.name}>{item.name}</option>)}
          </select>
          <button type="button" className="lc-btn" data-testid="delete-named-layout" disabled={!activeSavedLayoutTarget} onClick={handleDeleteNamedLayout}>
            Delete
          </button>
        </div>
        <button
          type="button"
          className={`lc-btn lc-edit-toggle${editMode ? " is-unlocked" : ""}`}
          aria-pressed={editMode}
          data-testid="toggle-edit-layout"
          onClick={onToggleEditMode}
        >
          <span className="lc-lock-indicator" aria-hidden="true" />
          <span>Edit Layout</span>
          <span className="lc-mode-pill">{editMode ? "Unlocked" : "Locked"}</span>
        </button>

        <ModulePicker layoutState={layoutState} picker={picker} onInsertModule={handleInsertModule} />

        {hasMovedElements && (
          <button
            type="button"
            className="lc-btn"
            data-testid="reset-elements-btn"
            onClick={handleResetAllElements}
          >
            Return All Elements
          </button>
        )}

        <button
          type="button"
          className="lc-btn lc-reset-btn"
          data-testid="reset-preset-btn"
          onClick={handleResetPreset}
        >
          Reset Preset
        </button>
      </div>
    </div>
  );
}
