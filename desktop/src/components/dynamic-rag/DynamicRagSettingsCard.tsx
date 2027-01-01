import { useOnReshow } from "../../KeepAlive";
import { useCallback, useEffect, useId, useState, type FormEvent } from "react";
import type { Setting } from "../../panelWorkbench/panelFeeds";
import { CollapsibleCard } from "../../CollapsibleCard";
import {
  CUSTOM_SOURCE_KINDS,
  CUSTOM_SOURCE_KIND_LABELS,
  DYNAMIC_RAG_CARD_ID,
  MAX_CUSTOM_SOURCES,
  MAX_PROJECT_OVERRIDES,
  PROJECT_OVERRIDE_MODES,
  RAG_ENGINE_CATALOG,
  countEnabledEngines,
  formatDynamicRagSummary,
  loadDynamicRagConfig,
  reduceDynamicRagConfig,
  saveDynamicRagConfig,
  validateCustomSourceDraft,
  validateProjectOverrideDraft,
  type CustomRagSourceKind,
  type CustomSourceDraft,
  type DynamicRagAction,
  type DynamicRagConfig,
  type ProjectRagOverrideMode,
  type RagRoutingMode,
  type StorageLike,
} from "./dynamicRagModel";
import "./dynamicRag.css";

const MODE_OPTIONS: readonly { id: RagRoutingMode; label: string }[] = [
  { id: "auto", label: "Auto" },
  { id: "mix", label: "Mix-and-Match" },
  { id: "off", label: "Off" },
];

const PROJECT_MODE_LABELS: Readonly<Record<ProjectRagOverrideMode, string>> = {
  inherit: "Inherit Global",
  auto: "Auto",
  mix: "Mix-and-Match",
  off: "Off",
};

function RagRouterIcon() {
  return (
    <svg className="drag-icon" width={15} height={15} viewBox="0 0 16 16" fill="none" stroke="currentColor"
      strokeWidth={1.5} strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"
    >
      <circle cx={3.5} cy={8} r={2} />
      <circle cx={12.5} cy={3.5} r={2} />
      <circle cx={12.5} cy={12.5} r={2} />
      <path d="M5.4 7.1 10.6 4.4M5.4 8.9l5.2 2.7" />
    </svg>
  );
}

export interface DynamicRagSettingsCardViewProps {
  online?: boolean;
  config: DynamicRagConfig;
  minimized: boolean;
  onToggleMinimize: (id: string) => void;
  onDispatch: (action: DynamicRagAction) => void;
  sourceDraft: CustomSourceDraft;
  editingSourceId: string | null;
  sourceError: string | null;
  onSourceDraftChange: (draft: CustomSourceDraft) => void;
  onSubmitSource: () => void;
  onBeginEditSource: (id: string) => void;
  onCancelEditSource: () => void;
  projectDraftName: string;
  projectDraftMode: ProjectRagOverrideMode;
  editingProjectId: string | null;
  projectError: string | null;
  onProjectDraftNameChange: (name: string) => void;
  onProjectDraftModeChange: (mode: ProjectRagOverrideMode) => void;
  onSubmitProject: () => void;
  onBeginEditProject: (id: string) => void;
  onCancelEditProject: () => void;
}

export function DynamicRagSettingsCardView({
  config, online, minimized,
  onToggleMinimize,
  onDispatch,
  sourceDraft,
  editingSourceId,
  sourceError,
  onSourceDraftChange,
  onSubmitSource,
  onBeginEditSource,
  onCancelEditSource,
  projectDraftName,
  projectDraftMode,
  editingProjectId,
  projectError,
  onProjectDraftNameChange,
  onProjectDraftModeChange,
  onSubmitProject,
  onBeginEditProject,
  onCancelEditProject,
}: DynamicRagSettingsCardViewProps) {
  const idPrefix = useId();
  const available = online ? RAG_ENGINE_CATALOG.filter(({ id }) =>
    !["thread_history", "git_diff_pr", "test_receipts"].includes(id)) : RAG_ENGINE_CATALOG;
  const enabledCount = countEnabledEngines(config.engines);
  const ragOn = config.mode !== "off";
  const summary = formatDynamicRagSummary(config);

  const handleSourceSubmit = (e: FormEvent) => {
    e.preventDefault();
    onSubmitSource();
  };

  const handleProjectSubmit = (e: FormEvent) => {
    e.preventDefault();
    onSubmitProject();
  };

  return (
    <CollapsibleCard id={DYNAMIC_RAG_CARD_ID} title="Dynamic RAG Mode" summary={summary}
      headerExtra={
        <div className="drag-header-extra">
          <span className={`chip mono${ragOn ? " ok" : ""}`} data-testid="dynamic-rag-mode-badge">
            {config.mode === "off"
              ? "Off"
              : config.mode === "auto"
                ? "Auto · Task-Aware"
                : `Mix · ${enabledCount}/${available.length}`}
          </span>
        </div>
      }
      minimized={minimized} onToggleMinimize={onToggleMinimize}
    >
      <div className="drag-body" data-testid="dynamic-rag-card" data-rag-mode={config.mode}>
        <div className="drag-mode-bar">
          <div className="drag-mode-copy">
            <span className="drag-mode-title">Retrieval Router (Auto + Mix-and-Match)</span>
            <span className="drag-mode-sub">
              Choose task-aware Auto routing, compose individual engines, or switch RAG Off.
            </span>
          </div>
          <div className="drag-mode-controls">
            <div className="drag-segmented" role="radiogroup" aria-label="Dynamic RAG routing mode">
              {MODE_OPTIONS.map((opt) => {
                const active = config.mode === opt.id;
                return (
                  <button key={opt.id} type="button" role="radio" aria-checked={active}
                    data-rag-mode-option={opt.id}
                    className={`drag-seg-btn${active ? " is-active" : ""}`}
                    onClick={() => onDispatch({ type: "set_mode", mode: opt.id })}
                  >
                    {opt.label}
                  </button>
                );
              })}
            </div>
            <label className="drag-off-switch-wrap">
              <span>{ragOn ? "Enabled" : "Off"}</span>
              <button type="button" role="switch" aria-checked={ragOn} aria-label="Enable Dynamic RAG"
                data-testid="dynamic-rag-enabled-switch"
                className={`fw-switch${ragOn ? " is-on" : ""}`}
                onClick={() => onDispatch({ type: "toggle_enabled" })}
              />
            </label>
          </div>
        </div>

        {config.mode === "auto" && (
          <div className="drag-auto-note" role="status">
            <RagRouterIcon />
            <span>
              <strong>Auto mode active:</strong> Code tasks route to Symbol/AST, specs and UI route to Docs/Specs +
              Thread History, fuzzy queries use Hybrid Embeddings or Federated Peer, and trivial chat skips RAG.
              Toggle any engine below to customize your Mix-and-Match set.
            </span>
          </div>
        )}

        {config.mode === "off" && (
          <div className="drag-off-note" role="status">
            <span>
              <strong>Global RAG is Off:</strong> Zero retrieval latency or injected tokens unless a per-project
              override enables RAG below.
            </span>
          </div>
        )}

        <div className="drag-section">
          <div className="drag-section-head">
            <h3 className="drag-section-title">Composable RAG Engines ({enabledCount}/{available.length})</h3>
            <span className="muted small">
              {config.mode === "mix" ? "Mix-and-Match active" : config.mode === "auto" ? "Click any engine to switch to Mix-and-Match" : "Global Off"}
            </span>
          </div>
          <div className="drag-engine-grid" role="group" aria-label="Composable RAG engines">
            {available.map((engine) => {
              const checked = config.engines[engine.id];
              const disabled = config.mode === "off";
              return (
                <label key={engine.id}
                  className={`drag-engine-item${checked ? " is-checked" : ""}${disabled ? " is-disabled" : ""}`}
                  data-rag-engine={engine.id}
                >
                  <input type="checkbox" className="drag-engine-checkbox" checked={checked}
                    disabled={disabled} aria-label={engine.label}
                    onChange={(e) => onDispatch({ type: "toggle_engine", engineId: engine.id, enabled: e.target.checked })}
                  />
                  <span className="drag-engine-copy">
                    <span className="drag-engine-name">{engine.label}</span>
                    <span className="drag-engine-desc">{engine.description}</span>
                  </span>
                </label>
              );
            })}
          </div>
        </div>

        <div className="drag-section" data-section="custom-sources">
          <div className="drag-section-head">
            <h3 className="drag-section-title">
              Custom Sources ({config.customSources.length}/{MAX_CUSTOM_SOURCES})
            </h3>
            <span className="muted small">{online ? "Use a collection ID or an endpoint URL." : "Folders, SQLite indexes, or endpoints"}</span>
          </div>

          <form className="drag-form" onSubmit={handleSourceSubmit}>
            <input
              id={`${idPrefix}-source-name`} type="text" className="drag-input"
              aria-label="Custom source name" placeholder="Source name (e.g. Architecture ADRs)"
              value={sourceDraft.name}
              onChange={(e) => onSourceDraftChange({ ...sourceDraft, name: e.target.value })}
            />
            <select aria-label="Custom source kind" className="drag-select" value={sourceDraft.kind}
              onChange={(e) =>
                onSourceDraftChange({ ...sourceDraft, kind: e.target.value as CustomRagSourceKind })
              }
            >
              {CUSTOM_SOURCE_KINDS.filter(kind => !online || kind !== "sqlite").map((kind) => (
                <option key={kind} value={kind}>
                  {online && kind === "folder" ? "Collection" : CUSTOM_SOURCE_KIND_LABELS[kind]}
                </option>
              ))}
            </select>
            <input
              id={`${idPrefix}-source-target`} type="text" className="drag-input mono"
              aria-label="Custom source path or endpoint"
              placeholder={
                sourceDraft.kind === "endpoint"
                  ? "http://127.0.0.1:8787/rag"
                  : sourceDraft.kind === "sqlite"
                    ? "indexes/custom.sqlite3"
                    : online ? "collection-id" : "docs/architecture"
              }
              value={sourceDraft.target}
              onChange={(e) => onSourceDraftChange({ ...sourceDraft, target: e.target.value })}
            />
            <div className="drag-row-actions">
              <button type="submit" className="btn btn-sm" data-action="save-custom-source">
                {editingSourceId ? "Save Source" : "Add Source"}
              </button>
              {editingSourceId && (
                <button type="button" className="btn btn-sm" onClick={onCancelEditSource}>
                  Cancel
                </button>
              )}
            </div>
          </form>
          {sourceError && (
            <p className="drag-error" role="alert">
              {sourceError}
            </p>
          )}

          {config.customSources.length === 0 ? (
            <div className="drag-empty">No custom sources added yet.</div>
          ) : (
            <div className="drag-list" role="list" aria-label="Configured custom RAG sources">
              {config.customSources.map((src) => (
                <div key={src.id} className="drag-row" role="listitem" data-custom-source-id={src.id}>
                  <div className="drag-row-top">
                    <div className="drag-row-main">
                      <input type="checkbox" className="drag-engine-checkbox" checked={src.enabled}
                        aria-label={`Enable custom source ${src.name}`}
                        onChange={() => onDispatch({ type: "toggle_custom_source", id: src.id })}
                      />
                      <span className="strong">{src.name}</span>
                      <span className="chip">{online && src.kind === "folder" ? "Collection" : CUSTOM_SOURCE_KIND_LABELS[src.kind]}</span>
                      <span className="muted mono small wrap">{src.target}</span>
                    </div>
                    <div className="drag-row-actions">
                      <button type="button" className="btn btn-sm"
                        aria-label={`Edit custom source ${src.name}`}
                        onClick={() => onBeginEditSource(src.id)}
                      >
                        Edit
                      </button>
                      <button type="button" className="btn btn-sm"
                        aria-label={`Delete custom source ${src.name}`}
                        onClick={() => onDispatch({ type: "delete_custom_source", id: src.id })}
                      >
                        Remove
                      </button>
                    </div>
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>

        <div className="drag-section" data-section="project-overrides">
          <div className="drag-section-head">
            <h3 className="drag-section-title">
              Per-Project Overrides ({config.projectOverrides.length}/{MAX_PROJECT_OVERRIDES})
            </h3>
            <span className="muted small">Override RAG mode or switch Off for private projects</span>
          </div>

          <form className="drag-project-form" onSubmit={handleProjectSubmit}>
            <input
              id={`${idPrefix}-project-name`} type="text" className="drag-input"
              aria-label="Project name for RAG override"
              placeholder="Project name (e.g. private-vault or api-service)" value={projectDraftName}
              onChange={(e) => onProjectDraftNameChange(e.target.value)}
            />
            <select aria-label="Project RAG override mode" className="drag-select" value={projectDraftMode}
              onChange={(e) => onProjectDraftModeChange(e.target.value as ProjectRagOverrideMode)}
            >
              {PROJECT_OVERRIDE_MODES.map((m) => (
                <option key={m} value={m}>
                  {PROJECT_MODE_LABELS[m]}
                </option>
              ))}
            </select>
            <div className="drag-row-actions">
              <button type="submit" className="btn btn-sm" data-action="save-project-override">
                {editingProjectId ? "Save Override" : "Add Override"}
              </button>
              {editingProjectId && (
                <button type="button" className="btn btn-sm" onClick={onCancelEditProject}>
                  Cancel
                </button>
              )}
            </div>
          </form>
          {projectError && (
            <p className="drag-error" role="alert">
              {projectError}
            </p>
          )}

          {config.projectOverrides.length === 0 ? (
            <div className="drag-empty">
              No per-project overrides configured. All projects currently inherit the global RAG mode.
            </div>
          ) : (
            <div className="drag-list" role="list" aria-label="Per-project RAG overrides">
              {config.projectOverrides.map((entry) => (
                <div key={entry.id} className="drag-row" role="listitem" data-project-override-id={entry.id}>
                  <div className="drag-row-top">
                    <div className="drag-row-main">
                      <span className="strong">{entry.projectName}</span>
                      <select
                        aria-label={`RAG mode for ${entry.projectName}`} className="drag-select"
                        value={entry.mode}
                        onChange={(e) =>
                          onDispatch({
                            type: "update_project_override",
                            id: entry.id,
                            projectName: entry.projectName,
                            mode: e.target.value as ProjectRagOverrideMode,
                          })
                        }
                      >
                        {PROJECT_OVERRIDE_MODES.map((m) => (
                          <option key={m} value={m}>
                            {PROJECT_MODE_LABELS[m]}
                          </option>
                        ))}
                      </select>
                    </div>
                    <div className="drag-row-actions">
                      <button type="button" className="btn btn-sm"
                        aria-label={`Edit project override ${entry.projectName}`}
                        onClick={() => onBeginEditProject(entry.id)}
                      >
                        Edit
                      </button>
                      <button type="button" className="btn btn-sm"
                        aria-label={`Remove project override ${entry.projectName}`}
                        onClick={() => onDispatch({ type: "delete_project_override", id: entry.id })}
                      >
                        Remove
                      </button>
                    </div>
                  </div>
                  {entry.mode === "mix" && (
                    <div className="drag-project-engines" role="group" aria-label={`Engines for ${entry.projectName}`}>
                      {available.filter(engine => !online || engine.id !== "custom_sources").map((engine) => (
                        <label key={engine.id} className="drag-mini-check">
                          <input type="checkbox" checked={entry.engines[engine.id]}
                            aria-label={`${engine.label} for ${entry.projectName}`}
                            onChange={() =>
                              onDispatch({
                                type: "toggle_project_engine",
                                id: entry.id,
                                engineId: engine.id,
                              })
                            }
                          />
                          <span>{engine.label}</span>
                        </label>
                      ))}
                    </div>
                  )}
                </div>
              ))}
            </div>
          )}
        </div>

        <div className="drag-foot">
          <span>
            Budget cap: {config.maxInjectBytes} bytes · Timeout: {config.stageTimeoutMs} ms · User-turn tail injection
            (KV-cache safe)
          </span>
          <button type="button" className="btn btn-sm"
            onClick={() => onDispatch({ type: "reset" })}
          >
            Reset Defaults
          </button>
        </div>
      </div>
    </CollapsibleCard>
  );
}

export interface DynamicRagSettingsCardProps {
  minimized?: boolean;
  onToggleMinimize?: (id: string) => void;
  feed?: () => Promise<Setting<DynamicRagConfig>>;
  storage?: StorageLike | null;
  onConfigChange?: (config: DynamicRagConfig) => void;
}

const EMPTY_SOURCE_DRAFT: CustomSourceDraft = { name: "", kind: "folder", target: "" };

export function DynamicRagSettingsCard({
  minimized: controlledMinimized,
  onToggleMinimize,
  storage, feed, onConfigChange,
}: DynamicRagSettingsCardProps) {
  const [uncontrolledMinimized, setUncontrolledMinimized] = useState(false);
  const minimized = controlledMinimized ?? uncontrolledMinimized;
  const handleToggleMinimize = useCallback(
    (id: string) => {
      if (onToggleMinimize) onToggleMinimize(id);
      else setUncontrolledMinimized((prev) => !prev);
    },
    [onToggleMinimize],
  );

  const [config, setConfig] = useState(() => loadDynamicRagConfig(feed ? null : storage));
  const [policy, setPolicy] = useState<Setting<DynamicRagConfig>>();
  const [busy, setBusy] = useState(Boolean(feed));
  const [failed, setFailed] = useState(false);
  // eslint-disable-next-line no-restricted-syntax -- read the daemon policy on mount and ignore late replies.
  useEffect(() => {
    if (!feed) return;
    let live = true;
    feed().then(
      saved => { if (live) { setPolicy(saved); setConfig(saved.value); } },
      () => { if (live) setConfig(loadDynamicRagConfig(storage)); },
    ).finally(() => { if (live) setBusy(false); });
    return () => { live = false; };
  }, [feed, storage]);
  // Shown again: re-read the daemon policy. Edits stay locked until it lands, so it cannot overwrite a save.
  useOnReshow(() => {
    if (!feed || busy) return;
    setBusy(true);
    feed().then(
      saved => { setPolicy(saved); setConfig(saved.value); setFailed(false); },
      () => undefined,
    ).finally(() => setBusy(false));
  });
  const [sourceDraft, setSourceDraft] = useState<CustomSourceDraft>(EMPTY_SOURCE_DRAFT);
  const [editingSourceId, setEditingSourceId] = useState<string | null>(null);
  const [sourceError, setSourceError] = useState<string | null>(null);

  const [projectDraftName, setProjectDraftName] = useState("");
  const [projectDraftMode, setProjectDraftMode] = useState<ProjectRagOverrideMode>("off");
  const [editingProjectId, setEditingProjectId] = useState<string | null>(null);
  const [projectError, setProjectError] = useState<string | null>(null);

  async function dispatch(action: DynamicRagAction) {
    if (busy) return;
    const next = reduceDynamicRagConfig(config, action);
    if (next === config) return;
    if (!policy) {
      saveDynamicRagConfig(next, storage);
      setConfig(next);
      onConfigChange?.(next);
      return;
    }
    setBusy(true);
    setFailed(false);
    try {
      const saved = await policy.save(next);
      setPolicy(saved);
      setConfig(saved.value);
      onConfigChange?.(saved.value);
    } catch {
      setFailed(true);
    } finally {
      setBusy(false);
    }
  }

  const handleSubmitSource = () => {
    const check = validateCustomSourceDraft(sourceDraft);
    if (!check.ok) {
      setSourceError(check.error ?? "Invalid custom source.");
      return;
    }
    setSourceError(null);
    if (editingSourceId) {
      dispatch({ type: "update_custom_source", id: editingSourceId, draft: sourceDraft });
      setEditingSourceId(null);
    } else {
      dispatch({ type: "add_custom_source", draft: sourceDraft });
    }
    setSourceDraft(EMPTY_SOURCE_DRAFT);
  };

  const handleBeginEditSource = (id: string) => {
    const found = config.customSources.find((src) => src.id === id);
    if (!found) return;
    setEditingSourceId(id);
    setSourceDraft({ name: found.name, kind: found.kind, target: found.target });
    setSourceError(null);
  };

  const handleCancelEditSource = () => {
    setEditingSourceId(null);
    setSourceDraft(EMPTY_SOURCE_DRAFT);
    setSourceError(null);
  };

  const handleSubmitProject = () => {
    const check = validateProjectOverrideDraft(
      { projectName: projectDraftName, mode: projectDraftMode },
      config.projectOverrides,
      editingProjectId ?? undefined,
    );
    if (!check.ok) {
      setProjectError(check.error ?? "Invalid project override.");
      return;
    }
    setProjectError(null);
    if (editingProjectId) {
      dispatch({
        type: "update_project_override",
        id: editingProjectId,
        projectName: projectDraftName,
        mode: projectDraftMode,
      });
      setEditingProjectId(null);
    } else {
      dispatch({
        type: "add_project_override",
        draft: { projectName: projectDraftName, mode: projectDraftMode },
      });
    }
    setProjectDraftName("");
    setProjectDraftMode("off");
  };

  const handleBeginEditProject = (id: string) => {
    const found = config.projectOverrides.find((p) => p.id === id);
    if (!found) return;
    setEditingProjectId(id);
    setProjectDraftName(found.projectName);
    setProjectDraftMode(found.mode);
    setProjectError(null);
  };

  const handleCancelEditProject = () => {
    setEditingProjectId(null);
    setProjectDraftName("");
    setProjectDraftMode("off");
    setProjectError(null);
  };

  return (
    <fieldset disabled={busy} style={{ border: 0, padding: 0, margin: 0, minWidth: 0 }}>
      {feed && <p className="muted small" role="status">{busy ? "Syncing RAG policy…" : policy
        ? "Daemon default profile. Choose one primary engine and optional custom sources."
        : "Offline draft. Changes stay on this device."}</p>}
      {failed && <p role="alert">Could not confirm the edit. Reopen Fleet to reload the daemon policy.</p>}
      <DynamicRagSettingsCardView online={!!policy} config={config} minimized={minimized}
      onToggleMinimize={handleToggleMinimize} onDispatch={dispatch} sourceDraft={sourceDraft}
      editingSourceId={editingSourceId} sourceError={sourceError} onSourceDraftChange={setSourceDraft}
      onSubmitSource={handleSubmitSource} onBeginEditSource={handleBeginEditSource}
      onCancelEditSource={handleCancelEditSource} projectDraftName={projectDraftName}
      projectDraftMode={projectDraftMode} editingProjectId={editingProjectId} projectError={projectError}
      onProjectDraftNameChange={setProjectDraftName} onProjectDraftModeChange={setProjectDraftMode}
      onSubmitProject={handleSubmitProject} onBeginEditProject={handleBeginEditProject}
      onCancelEditProject={handleCancelEditProject} />
    </fieldset>
  );
}
