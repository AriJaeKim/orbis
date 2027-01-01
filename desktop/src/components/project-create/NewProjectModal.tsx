import { useEffect, useId, useRef, useState, type FormEvent } from "react";
import {
  AUTOMATIC_ORCHESTRATOR_ID,
  AUTOMATIC_ORCHESTRATOR_LABEL,
  MAX_PROJECT_GOAL_LENGTH,
  MAX_PROJECT_NAME_LENGTH,
  ORCHESTRATOR_OPTIONS,
  formatPriorityLabel,
  getDefaultPriorityForMode,
  getPriorityOptionsForMode,
  isDefaultUiMode,
  isOrchestratorLockedAutomatic,
  resolveOrchestratorChoice,
  type TechnicalPriorityCode,
  type UiComplexityMode,
} from "../../releaseUx";
import "./newProject.css";

const PROJECT_GOAL_ROWS = 3;

export interface CreatedProjectPayload {
  orchestratorThreadId?: string;
  id: string;
  name: string;
  goal: string;
  priority: TechnicalPriorityCode;
  orchestrator: string;
  /** A daemon workspace root the project works in. Omitted when none was picked. */
  workspace?: string;
}

export interface NewProjectModalProps {
  open: boolean;
  mode: UiComplexityMode;
  onClose: () => void;
  /** Sync handlers close the dialog at once; a Promise keeps it open until the daemon answers (null = saved, text = why not). */
  onCreate: (project: CreatedProjectPayload) => void | Promise<string | null>;
}

export function NewProjectModal({ open, mode, onClose, onCreate }: NewProjectModalProps) {
  const baseId = useId();
  const nameInputRef = useRef<HTMLInputElement | null>(null);
  const [name, setName] = useState("");
  const [goal, setGoal] = useState("");
  const [priority, setPriority] = useState<TechnicalPriorityCode>(() => getDefaultPriorityForMode(mode));
  const [orchestrator, setOrchestrator] = useState<string>(AUTOMATIC_ORCHESTRATOR_ID);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  const lockedAuto = isOrchestratorLockedAutomatic(mode);
  const prominent = isDefaultUiMode(mode);
  const priorityOptions = getPriorityOptionsForMode(mode);

  // Opening, or changing mode while open, starts a fresh draft.
  const [synced, setSynced] = useState({ open, mode });
  if (synced.open !== open || synced.mode !== mode) {
    setSynced({ open, mode });
    if (open) {
      setName("");
      setGoal("");
      setPriority(getDefaultPriorityForMode(mode));
      setOrchestrator(AUTOMATIC_ORCHESTRATOR_ID);
      setError(null);
      setSaving(false);
    }
  }

  // eslint-disable-next-line no-restricted-syntax -- move focus to the name field when a fresh draft starts.
  useEffect(() => {
    if (open) nameInputRef.current?.focus();
  }, [open, mode]);

  // eslint-disable-next-line no-restricted-syntax -- document Escape listener while the dialog is open.
  useEffect(() => {
    if (!open || typeof document === "undefined") return undefined;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        onClose();
      }
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [open, onClose]);

  if (!open) return null;

  const selectedPriorityValue = priorityOptions.some((opt) => opt.value === priority)
    ? priority
    : getDefaultPriorityForMode(mode);
  const effectiveOrchestrator = resolveOrchestratorChoice(mode, orchestrator);

  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const trimmedName = name.trim();
    if (!trimmedName) {
      setError("Enter a project name to continue.");
      return;
    }
    const id = `proj-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
    const pending = onCreate({
      id,
      name: trimmedName.slice(0, MAX_PROJECT_NAME_LENGTH),
      goal: goal.trim().slice(0, MAX_PROJECT_GOAL_LENGTH),
      priority: selectedPriorityValue,
      orchestrator: effectiveOrchestrator,
    });
    if (!pending) {
      onClose();
      return;
    }
    setSaving(true);
    setError(null);
    void pending.then((failure) => {
      setSaving(false);
      if (failure) setError(failure);
      else onClose();
    });
  };

  return (
    <div
      className="np-backdrop"
      role="dialog"
      aria-modal="true"
      aria-labelledby={`${baseId}-title`}
      data-testid="new-project-modal"
      data-prominent={prominent ? "true" : "false"}
    >
      <div className={`np-modal${prominent ? " is-prominent" : ""}`}>
        <form className="np-form" onSubmit={handleSubmit}>
          <header className="np-head">
            <div>
              <h2 id={`${baseId}-title`} className="np-title">New Project</h2>
              <p className="np-sub">
                Create a focused workspace with clear priority and automatic coordination.
              </p>
            </div>
            <button
              type="button"
              className="btn np-close-btn"
              aria-label="Close new project dialog"
              onClick={onClose}
            >
              Close
            </button>
          </header>

          <div className="np-body">
            <label className="np-field" htmlFor={`${baseId}-name`}>
              <span className="np-label">Project Name</span>
              <input
                ref={nameInputRef}
                id={`${baseId}-name`}
                type="text"
                className="np-input"
                maxLength={MAX_PROJECT_NAME_LENGTH}
                placeholder="e.g. Launch Website Refresh"
                value={name}
                onChange={(event) => {
                  setName(event.target.value);
                  setError(null);
                }}
              />
            </label>

            <label className="np-field" htmlFor={`${baseId}-goal`}>
              <span className="np-label">Goal (optional)</span>
              <textarea
                id={`${baseId}-goal`}
                className="np-input np-textarea"
                rows={PROJECT_GOAL_ROWS}
                maxLength={MAX_PROJECT_GOAL_LENGTH}
                placeholder="What should this project deliver?"
                value={goal}
                onChange={(event) => setGoal(event.target.value)}
              />
            </label>

            <label className="np-field" htmlFor={`${baseId}-priority`}>
              <span className="np-label">Priority</span>
              <select
                id={`${baseId}-priority`}
                className="np-input np-select"
                data-testid="project-priority-select"
                value={selectedPriorityValue}
                onChange={(event) => setPriority(event.target.value as TechnicalPriorityCode)}
              >
                {priorityOptions.map((opt) => (
                  <option key={opt.value} value={opt.value}>
                    {opt.label}
                  </option>
                ))}
              </select>
              <span className="np-hint">
                Current priority: {formatPriorityLabel(selectedPriorityValue, mode)}
              </span>
            </label>

            {lockedAuto ? (
              <div
                className="np-orchestrator-locked"
                data-testid="project-orchestrator-auto"
                data-orchestrator-locked="true"
                role="status"
              >
                <span className="np-label">Orchestrator</span>
                <span className="np-auto-pill">{AUTOMATIC_ORCHESTRATOR_LABEL}</span>
                <span className="np-hint">
                  Managed automatically so you do not need to pick an orchestrator manually.
                </span>
              </div>
            ) : (
              <label className="np-field" htmlFor={`${baseId}-orchestrator`}>
                <span className="np-label">Orchestrator</span>
                <select
                  id={`${baseId}-orchestrator`}
                  className="np-input np-select"
                  data-testid="project-orchestrator-select"
                  value={effectiveOrchestrator}
                  onChange={(event) => setOrchestrator(event.target.value)}
                >
                  {ORCHESTRATOR_OPTIONS.map((opt) => (
                    <option key={opt.id} value={opt.id}>
                      {opt.label}
                    </option>
                  ))}
                </select>
              </label>
            )}

            {error && (
              <p className="np-error" role="alert">
                {error}
              </p>
            )}
          </div>

          <footer className="np-foot">
            <button type="button" className="btn np-cancel-btn" onClick={onClose}>
              Cancel
            </button>
            <button
              type="submit"
              className="btn primary np-submit-btn"
              data-testid="create-project-submit"
              disabled={saving}
            >
              {saving ? "Saving..." : "+ Create Project"}
            </button>
          </footer>
        </form>
      </div>
    </div>
  );
}
