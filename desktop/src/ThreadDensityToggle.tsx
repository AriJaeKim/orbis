// Shared layout toggle (and optional custom layout editor) for thread surfaces.

import { useRef, useState } from "react";
import {
  CUSTOM_THREAD_LAYOUT_NAME_MAX_CHARS,
  DEFAULT_CUSTOM_THREAD_LAYOUT,
  THREAD_DENSITY_LABEL,
  otherThreadDensity,
  type CustomThreadLayout,
  type ThreadDensity,
  type ThreadDensityPreset,
} from "./threadDensity";

export interface ThreadDensityToggleProps {
  density: ThreadDensity;
  onChange: (density: ThreadDensity) => void;
  customLayout?: CustomThreadLayout;
  onCustomLayoutChange?: (layout: CustomThreadLayout) => void;
  className?: string;
}

export function ThreadDensityToggle({
  density,
  onChange,
  customLayout,
  onCustomLayoutChange,
  className,
}: ThreadDensityToggleProps) {
  const next = otherThreadDensity(density);
  const activeCustom = customLayout ?? DEFAULT_CUSTOM_THREAD_LAYOUT;
  const activeLabel = density === "custom" ? activeCustom.name : THREAD_DENSITY_LABEL[density];
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState<CustomThreadLayout>(activeCustom);

  const editButton = useRef<HTMLButtonElement>(null);
  function closeEditor() {
    setEditing(false);
    editButton.current?.focus();
  }

  const toggleBtn = (
    <button
      type="button"
      className={`btn threads-density-toggle${className ? ` ${className}` : ""}`}
      data-action="toggle-density"
      data-density={density}
      aria-label={`Switch to ${THREAD_DENSITY_LABEL[next]} layout`}
      title={`Layout: ${activeLabel}`}
      onClick={() => onChange(next)}
    >
      {THREAD_DENSITY_LABEL[next]}
    </button>
  );

  if (!onCustomLayoutChange) return toggleBtn;

  return (
    <span className="threads-layout-controls">
      {toggleBtn}
      <button
        type="button"
        className="btn threads-density-toggle threads-layout-edit-btn"
        data-action="edit-thread-layout"
        data-custom-active={density === "custom" ? "true" : "false"}
        ref={editButton}
        aria-expanded={editing}
        aria-label="Edit custom thread layout"
        title={`Edit custom layout (${activeCustom.name})`}
        onClick={() => {
          setDraft(activeCustom);
          setEditing((prev) => !prev);
        }}
      >
        Layout
      </button>
      {editing && (
        <form
          className="threads-layout-editor"
          aria-label="Custom thread layout"
          onKeyDown={(event) => {
            if (event.key === "Escape" && !event.nativeEvent.isComposing) {
              event.preventDefault();
              event.stopPropagation();
              closeEditor();
            }
          }}
          onSubmit={(event) => {
            event.preventDefault();
            const saved: CustomThreadLayout = {
              ...draft,
              name: draft.name.trim().slice(0, CUSTOM_THREAD_LAYOUT_NAME_MAX_CHARS) || DEFAULT_CUSTOM_THREAD_LAYOUT.name,
            };
            onCustomLayoutChange(saved);
            onChange("custom");
            closeEditor();
          }}
        >
          <input
            autoFocus
            type="text"
            aria-label="Layout name"
            maxLength={CUSTOM_THREAD_LAYOUT_NAME_MAX_CHARS}
            value={draft.name}
            onChange={(event) => setDraft({ ...draft, name: event.currentTarget.value })}
          />
          <select
            aria-label="Base density"
            value={draft.base}
            onChange={(event) => setDraft({ ...draft, base: event.currentTarget.value as ThreadDensityPreset })}
          >
            <option value="text">Text</option>
            <option value="cards">Cards</option>
          </select>
          <label>
            <input
              type="checkbox"
              checked={draft.showAge}
              onChange={(event) => setDraft({ ...draft, showAge: event.currentTarget.checked })}
            />
            Show age
          </label>
          <label>
            <input
              type="checkbox"
              checked={draft.showUnread}
              onChange={(event) => setDraft({ ...draft, showUnread: event.currentTarget.checked })}
            />
            Show unread
          </label>
          <label>
            <input
              type="checkbox"
              checked={draft.showMeta}
              onChange={(event) => setDraft({ ...draft, showMeta: event.currentTarget.checked })}
            />
            Show meta
          </label>
          <button type="submit" className="btn">Save layout</button>
          <button type="button" className="btn" onClick={closeEditor}>Cancel</button>
        </form>
      )}
    </span>
  );
}
