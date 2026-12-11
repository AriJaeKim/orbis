import { useId, useRef, useState, type FocusEvent, type KeyboardEvent } from "react";
import {
  getModelOptions,
  moveFallbackModel,
  parseFallbackChain,
  toggleFallbackModel,
} from "./proRoutingModel";

const CUSTOM_OPTION_VALUE = "__custom__";
const MAX_TRIGGER_PILLS = 3;

export interface ModelMultiSelectProps {
  /** Ordered chain of selected models. */
  selected: readonly string[];
  onChange: (next: string[]) => void;
  testId: string;
  /** Id of the visible label element, used as the accessible name of the trigger. */
  labelledBy: string;
  /** Render the dropdown open on first render (used for deterministic SSR tests). */
  defaultOpen?: boolean;
}

/// Checkbox dropdown for an ordered model chain, with reorder buttons and an inline custom-model input.
export function ModelMultiSelect(props: ModelMultiSelectProps) {
  const { selected, onChange, testId, labelledBy } = props;
  const [open, setOpen] = useState(props.defaultOpen ?? false);
  const [customDraft, setCustomDraft] = useState("");
  const triggerRef = useRef<HTMLButtonElement>(null);
  const uid = useId();
  const triggerId = `${uid}-trigger`;
  const menuId = `${uid}-menu`;
  // Selected models first in exact chain order, then the remaining catalog options.
  const selectedRows = selected.filter((m, i) => m.trim() && selected.indexOf(m) === i);
  const options = [
    ...selectedRows,
    ...getModelOptions(selected).filter((m) => !selectedRows.includes(m)),
  ];

  const addCustom = () => {
    let next = [...selected];
    for (const model of parseFallbackChain(customDraft)) {
      if (!next.includes(model)) {
        next = toggleFallbackModel(next, model);
      }
    }
    if (next.length !== selected.length) {
      onChange(next);
    }
    setCustomDraft("");
  };

  const handleKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (e.key === "Escape" && open) {
      e.stopPropagation();
      setOpen(false);
      triggerRef.current?.focus();
    }
  };

  const handleBlur = (e: FocusEvent<HTMLDivElement>) => {
    if (!e.currentTarget.contains(e.relatedTarget as Node | null)) {
      setOpen(false);
    }
  };

  const pills = selected.slice(0, MAX_TRIGGER_PILLS);
  const hiddenCount = selected.length - pills.length;

  return (
    <div className="pr-ms" data-testid={testId} onKeyDown={handleKeyDown} onBlur={handleBlur}>
      <button
        ref={triggerRef}
        id={triggerId}
        type="button"
        className="pr-ms-trigger"
        aria-expanded={open}
        aria-controls={open ? menuId : undefined}
        aria-labelledby={`${labelledBy} ${triggerId}`}
        data-testid={`${testId}-trigger`}
        onClick={() => setOpen((v) => !v)}
      >
        <span className="pr-ms-summary">
          {selected.length === 0 ? (
            <span className="pr-ms-placeholder">None selected</span>
          ) : (
            <>
              {pills.map((model) => (
                <span key={model} className="pr-ms-pill">
                  {model}
                </span>
              ))}
              {hiddenCount > 0 && <span className="pr-ms-pill">+{hiddenCount}</span>}
            </>
          )}
        </span>
        <span className="pr-ms-count" data-testid={`${testId}-count`}>
          {selected.length} selected
        </span>
        <span className="pr-ms-caret" aria-hidden="true">
          ▾
        </span>
      </button>

      {open && (
        <div
          id={menuId}
          role="group"
          aria-labelledby={labelledBy}
          tabIndex={-1}
          className="pr-ms-menu"
          data-testid={`${testId}-menu`}
        >
          <ul className="pr-ms-list">
            {options.map((model) => {
              const index = selected.indexOf(model);
              const checked = index >= 0;
              return (
                <li key={model} className="pr-ms-option">
                  <label className="pr-ms-check">
                    <input
                      type="checkbox"
                      checked={checked}
                      data-testid={`${testId}-option-${model}`}
                      onChange={() => onChange(toggleFallbackModel(selected, model))}
                    />
                    {checked && (
                      <span className="pr-ms-position" data-testid={`${testId}-position-${model}`}>
                        #{index + 1}
                      </span>
                    )}
                    <span>{model}</span>
                  </label>
                  {checked && (
                    <span className="pr-ms-order">
                      <button
                        type="button"
                        className="pr-btn"
                        aria-label={`Move ${model} earlier in fallback order`}
                        disabled={index === 0}
                        data-testid={`${testId}-up-${model}`}
                        onClick={() => onChange(moveFallbackModel(selected, model, "up"))}
                      >
                        ↑
                      </button>
                      <button
                        type="button"
                        className="pr-btn"
                        aria-label={`Move ${model} later in fallback order`}
                        disabled={index === selected.length - 1}
                        data-testid={`${testId}-down-${model}`}
                        onClick={() => onChange(moveFallbackModel(selected, model, "down"))}
                      >
                        ↓
                      </button>
                    </span>
                  )}
                </li>
              );
            })}
          </ul>
          <div className="pr-ms-custom">
            <input
              type="text"
              className="pr-input"
              placeholder="+ Custom model"
              aria-label="Add custom model"
              data-testid={`${testId}-custom-input`}
              value={customDraft}
              onChange={(e) => setCustomDraft(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter") {
                  e.preventDefault();
                  addCustom();
                }
              }}
            />
            <button
              type="button"
              className="pr-btn"
              disabled={parseFallbackChain(customDraft).length === 0}
              data-testid={`${testId}-custom-add`}
              onClick={addCustom}
            >
              Add
            </button>
          </div>
        </div>
      )}
    </div>
  );
}

export interface ModelSelectProps {
  value: string;
  onChange: (value: string) => void;
  testId: string;
  labelledBy: string;
  /** Start in custom-model mode (used for deterministic SSR tests). */
  defaultCustom?: boolean;
}

/// Single-model select over the known catalog, plus a "+ Custom model" option that reveals a text input.
export function ModelSelect(props: ModelSelectProps) {
  const { value, onChange, testId, labelledBy } = props;
  const [customMode, setCustomMode] = useState(props.defaultCustom ?? false);
  // Keep the exact (untrimmed) stored value so the <select> always matches it.
  // A padded value (e.g. "  codex ") replaces its trimmed catalog twin so it is never listed twice.
  const options = getModelOptions([]).filter((model) => model === value || model !== value.trim());
  if (value && !options.includes(value)) {
    options.push(value);
  }

  return (
    <>
      <select
        className="pr-select"
        aria-labelledby={labelledBy}
        data-testid={testId}
        value={customMode ? CUSTOM_OPTION_VALUE : value}
        onChange={(e) => {
          if (e.target.value === CUSTOM_OPTION_VALUE) {
            setCustomMode(true);
            return;
          }
          setCustomMode(false);
          onChange(e.target.value);
        }}
      >
        {!value && !customMode && (
          <option value="" disabled>
            Select a model…
          </option>
        )}
        {options.map((model) => (
          <option key={model} value={model}>
            {model}
          </option>
        ))}
        <option value={CUSTOM_OPTION_VALUE}>+ Custom model…</option>
      </select>
      {customMode && (
        <input
          type="text"
          className="pr-input"
          placeholder="Custom model id"
          aria-label="Custom primary model"
          data-testid={`${testId}-custom-input`}
          value={value}
          onChange={(e) => onChange(e.target.value)}
        />
      )}
    </>
  );
}
