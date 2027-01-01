import { useOnReshow } from "../../KeepAlive";
import { useCallback, useEffect, useId, useMemo, useRef, useState, type FormEvent } from "react";
import { CollapsibleCard } from "../../CollapsibleCard";
import { isObj } from "../../daemonValues";
import {
  fetchBurnModeModels,
  patchBurnModeModels,
  type BurnModeModelsMap,
  type BurnModeModelsPatch,
  type BurnModeModelsResponse,
} from "../../daemonApi";
import {
  BURN_MODE_MODELS_CARD_ID,
  MAX_BURN_MODE_MODELS,
  MAX_MODEL_KEY_LEN,
  SUGGESTED_BURN_MODE_MODELS,
  addBurnModeModel,
  removeBurnModeModel,
  setBurnModeModel,
  sortedBurnModeModelRows,
  summarizeBurnModeModels,
  validateModelKey,
} from "./burnModeModelsModel";
import "./burnModeModels.css";

export interface BurnModeModelsCardProps {
  minimized?: boolean;
  onToggleMinimize?: (id: string) => void;
  /** Optional starting map (tests/demos); skips initial daemon fetch when provided. */
  initialModels?: BurnModeModelsMap;
  /** Injectable loader (defaults to `fetchBurnModeModels`). */
  loadModels?: () => Promise<BurnModeModelsResponse>;
  /** Injectable saver (defaults to `patchBurnModeModels`). */
  saveModels?: (patch: BurnModeModelsPatch) => Promise<BurnModeModelsMap>;
}

type DraftBurnChoice = "on" | "off";

function checkedModels(raw: unknown): BurnModeModelsMap | null {
  if (!isObj(raw) || Object.keys(raw).length > MAX_BURN_MODE_MODELS) return null;
  // Model IDs such as "__proto__" must be stored as ordinary keys.
  const models: BurnModeModelsMap = Object.create(null);
  for (const [key, value] of Object.entries(raw)) {
    if (typeof value !== "boolean" || validateModelKey(key).normalizedKey !== key) return null;
    models[key] = value;
  }
  return models;
}

export function BurnModeModelsCard(props: BurnModeModelsCardProps) {
  const {
    minimized: controlledMinimized,
    onToggleMinimize,
    initialModels,
    loadModels = fetchBurnModeModels,
    saveModels = patchBurnModeModels,
  } = props;

  const [uncontrolledMinimized, setUncontrolledMinimized] = useState(false);
  const minimized = controlledMinimized ?? uncontrolledMinimized;
  const handleToggleMinimize = useCallback(
    (id: string) => {
      if (onToggleMinimize) {
        onToggleMinimize(id);
      } else {
        setUncontrolledMinimized((prev) => !prev);
      }
    },
    [onToggleMinimize],
  );

  const [confirmed, setModels] = useState(() => checkedModels(initialModels));
  const [draftModel, setDraftModel] = useState("");
  const [draftChoice, setDraftChoice] = useState<DraftBurnChoice>("on");
  const [readFailed, setReadFailed] = useState(!!initialModels && !confirmed);
  const loading = !confirmed && !readFailed;
  const [pending, setPending] = useState<BurnModeModelsMap | null>(null);
  const models = pending ?? confirmed ?? {};
  const locked = pending !== null || (readFailed && !confirmed);
  const readRevision = useRef(0);
  const [error, setError] = useState<string | null>(null);

  const inputId = useId();
  const selectId = useId();

  const refresh = useCallback(async () => {
    if (initialModels) return;
    const read = ++readRevision.current;
    try {
      const res = await loadModels();
      if (read !== readRevision.current) return;
      const next = res.ok === true ? checkedModels(res.burn_mode_models) : null;
      if (!next) throw new Error("Burn overrides unavailable");
      setModels(next);
      setReadFailed(false);
    } catch {
      if (read === readRevision.current) setReadFailed(true);
    }
  }, [initialModels, loadModels]);

  // eslint-disable-next-line no-restricted-syntax -- read per-model overrides from the daemon and drop late replies on cleanup.
  useEffect(() => {
    void refresh();
    return () => { readRevision.current += 1; };
  }, [refresh]);
  useOnReshow(refresh);

  const commitChange = useCallback(
    async (next: BurnModeModelsMap, patch: BurnModeModelsPatch, clearDraft = false) => {
      if (locked) return;
      setPending(next);
      setError(null);
      try {
        const persisted = checkedModels(await saveModels(patch));
        if (!persisted) throw new Error("The daemon did not confirm per-model burn overrides.");
        for (const [key, value] of Object.entries(patch)) {
          if (value === null ? Object.prototype.hasOwnProperty.call(persisted, key) : persisted[key] !== value) {
            throw new Error("The daemon did not confirm the burn override change.");
          }
        }
        readRevision.current += 1;
        setModels(persisted);
        setReadFailed(false);
        if (clearDraft) setDraftModel("");
      } catch (err) {
        setError(err instanceof Error ? err.message : "Failed to save burn_mode_models.");
      } finally {
        setPending(null);
      }
    },
    [locked, saveModels],
  );

  const handleToggle = (model: string, nextEnabled: boolean) => {
    const result = setBurnModeModel(models, model, nextEnabled);
    if (!result.ok || !result.patch) {
      setError(result.error);
      return;
    }
    void commitChange(result.next, result.patch);
  };

  const handleRemove = (model: string) => {
    const result = removeBurnModeModel(models, model);
    if (!result.ok || !result.patch) {
      setError(result.error);
      return;
    }
    void commitChange(result.next, result.patch);
  };

  const handleAdd = (modelInput: string, enabled: boolean, clearDraft: boolean) => {
    const result = addBurnModeModel(models, modelInput, enabled);
    if (!result.ok || !result.patch) {
      setError(result.error);
      return;
    }
    void commitChange(result.next, result.patch, clearDraft);
  };

  const handleSubmit = (e: FormEvent) => {
    e.preventDefault();
    handleAdd(draftModel, draftChoice === "on", true);
  };

  const rows = useMemo(() => sortedBurnModeModelRows(models), [models]);
  const summary = useMemo(() => summarizeBurnModeModels(models), [models]);
  const summaryText = confirmed || pending
    ? `${readFailed ? "Stale · " : ""}${summary.text}`
    : loading ? "Loading…" : "Unavailable";
  const availablePresets = useMemo(
    () => SUGGESTED_BURN_MODE_MODELS.filter((p) => !Object.prototype.hasOwnProperty.call(models, p.model)),
    [models],
  );

  return (
    <CollapsibleCard
      id={BURN_MODE_MODELS_CARD_ID}
      title="Per-Model Burn Mode Overrides"
      summary={summaryText}
      headerExtra={
        <div className="bmm-header-pills">
          <span className={`bmm-pill${summary.enabledCount > 0 ? " bmm-pill-on" : ""}`}>
            {summaryText}
          </span>
        </div>
      }
      minimized={minimized}
      onToggleMinimize={handleToggleMinimize}
    >
      <div className="bmm-body" data-testid="burn-mode-models-card">
        <p className="bmm-desc">
          Override <code>burn_mode</code> per model (persisted in <code>burn_mode_models</code>). Toggle individual
          models ON or OFF, or add custom model IDs.
        </p>

        {readFailed && (
          <p className="bmm-error" role="alert">
            {confirmed ? "Burn overrides are stale. Showing the last confirmed settings." : "Burn overrides are unavailable."}
          </p>
        )}
        {error && (
          <p className="bmm-error" role="alert" data-testid="burn-mode-models-error">
            {error}
          </p>
        )}

        {loading ? (
          <p className="muted small">Loading per-model burn overrides…</p>
        ) : !confirmed ? null : rows.length === 0 ? (
          <div className="bmm-empty" data-testid="burn-mode-models-empty">
            No per-model burn overrides yet. Add a model below or pick a quick preset.
          </div>
        ) : (
          <div className="bmm-list" role="list" aria-label="Per-model burn mode overrides">
            {rows.map((row) => (
              <div
                key={row.model}
                className="bmm-row"
                role="listitem"
                data-testid={`burn-model-row-${row.model}`}
              >
                <div className="bmm-row-info">
                  <span className="bmm-model-name">{row.model}</span>
                  <span className={`bmm-state-badge${row.enabled ? " is-on" : ""}`}>
                    {row.enabled ? "ON" : "OFF"}
                  </span>
                </div>
                <div className="bmm-row-actions">
                  <input
                    type="checkbox"
                    className="bmm-toggle"
                    aria-label={`Burn mode for ${row.model}`}
                    checked={row.enabled}
                    disabled={locked}
                    onChange={(e) => handleToggle(row.model, e.target.checked)}
                  />
                  <button
                    type="button"
                    className="bmm-remove-btn"
                    aria-label={`Remove ${row.model} override`}
                    disabled={locked}
                    onClick={() => handleRemove(row.model)}
                  >
                    Remove
                  </button>
                </div>
              </div>
            ))}
          </div>
        )}

        <form className="bmm-form" onSubmit={handleSubmit} aria-label="Add custom model burn override">
          <label htmlFor={inputId} className="sr-only">
            Model ID
          </label>
          <input
            id={inputId}
            type="text"
            className="bmm-input"
            value={draftModel}
            maxLength={MAX_MODEL_KEY_LEN}
            placeholder="Custom model ID (e.g. gemini-4-neon)"
            autoComplete="off"
            spellCheck={false}
            disabled={locked}
            onChange={(e) => {
              setDraftModel(e.target.value);
              if (error) setError(null);
            }}
            data-testid="burn-mode-model-input"
          />
          <label htmlFor={selectId} className="sr-only">
            Initial burn mode state
          </label>
          <select
            id={selectId}
            className="bmm-select"
            value={draftChoice}
            disabled={locked}
            onChange={(e) => setDraftChoice(e.target.value as DraftBurnChoice)}
            data-testid="burn-mode-model-choice"
          >
            <option value="on">Burn ON</option>
            <option value="off">Burn OFF</option>
          </select>
          <button
            type="submit"
            className="bmm-btn"
            disabled={locked}
            data-testid="burn-mode-model-add-btn"
          >
            Add model
          </button>
        </form>

        {availablePresets.length > 0 && (
          <div className="bmm-presets" aria-label="Quick-add model presets">
            <span className="bmm-presets-label">Quick add:</span>
            {availablePresets.map((preset) => (
              <button
                key={preset.model}
                type="button"
                className="bmm-preset-btn"
                disabled={locked}
                onClick={() => handleAdd(preset.model, preset.defaultEnabled, false)}
                data-testid={`burn-mode-preset-${preset.model}`}
              >
                + {preset.model} ({preset.defaultEnabled ? "ON" : "OFF"})
              </button>
            ))}
          </div>
        )}
      </div>
    </CollapsibleCard>
  );
}
