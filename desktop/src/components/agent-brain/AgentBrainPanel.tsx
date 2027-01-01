import { useEffect, useId, useReducer, useRef, useState, type FormEvent, type KeyboardEvent } from "react";
import "./agent-brain.css";
import { useAgentFileSettings, type AgentFileBaselines, type AgentFileConflict, type LoadAgentFiles } from "./agentFileSettings";
import { useSkillSettings, type loadSkills } from "./skillSettings";
import { mcpApplyCaveat } from "./mcpServerKey";
import {
  agentBrainReducer,
  buildPersonalityPreview,
  buildRulesPreview,
  loadAgentBrainState,
  containsMcpCredentials,
  confirmedMcpStatuses,
  safeMcpServers,
  validateMcpDraft,
  PERSONA_META,
  saveAgentBrainState,
  TAB_META,
  VERBOSITY_META,
  WORKSPACE_MODES,
  type AgentBrainAction,
  type AgentBrainState,
  type AgentBrainTab,
  type AgentFileEntry,
  type McpTransport,
  type McpServerEntry,
  type McpStatusById,
  type RuleCategory,
  type RuleEntry,
  type RuleScope,
  type StorageLike,
  type WorkspaceMode,
} from "./agentBrainState";

export type AgentBrainApplyRequest =
  | { section: "agents"; files: AgentFileEntry[]; baselines: AgentFileBaselines }
  | { section: "skills"; skills: AgentBrainState["skills"] }
  | { section: "mcp"; servers: McpServerEntry[] };

export type AgentBrainApplyResult =
  | { ok: false; message?: string }
  | { ok: true; mcpStatuses?: McpStatusById };

type ApplySection = AgentBrainApplyRequest["section"];

export interface AgentBrainPanelProps {
  initialTab?: AgentBrainTab;
  loadAgentFiles?: LoadAgentFiles;
  loadSkills?: typeof loadSkills;
  initialState?: AgentBrainState;
  storage?: StorageLike | null;
  // An MCP connection status must come from the host handshake for this applied snapshot.
  onApplyDraft?: (request: AgentBrainApplyRequest) => Promise<AgentBrainApplyResult> | AgentBrainApplyResult;
}

export interface AgentBrainPanelViewProps {
  state: AgentBrainState;
  activeTab: AgentBrainTab;
  onSelectTab: (tab: AgentBrainTab) => void;
  dispatch: (action: AgentBrainAction) => void;
  onApplyDraft?: () => void;
  applyMessage?: string;
  agentNotice?: string;
  agentConflicts?: AgentFileConflict[];
  onSettleConflict?: (conflict: AgentFileConflict, keep: "draft" | "host") => void;
  skillNotice?: string;
  applying?: boolean;
  applied?: boolean;
  mcpStatuses?: McpStatusById;
}

function SwitchButton({
  checked,
  label,
  onToggle,
}: {
  checked: boolean;
  label: string;
  onToggle: () => void;
}) {
  return (
    <button
      type="button"
      role="switch"
      className="ab-switch"
      aria-checked={checked}
      aria-label={label}
      onClick={onToggle}
    >
      <span className="ab-switch-dot" aria-hidden="true" />
      <span>{checked ? "Enabled" : "Disabled"}</span>
    </button>
  );
}

function RulesSubView({
  rules,
  dispatch,
}: {
  rules: RuleEntry[];
  dispatch: (action: AgentBrainAction) => void;
}) {
  const baseId = useId();
  const [scopeFilter, setScopeFilter] = useState<"all" | RuleScope>("all");
  const [editingId, setEditingId] = useState<string | null>(null);
  const [editTitle, setEditTitle] = useState("");
  const [editSource, setEditSource] = useState("");
  const [editScope, setEditScope] = useState<RuleScope>("project");
  const [editCategory, setEditCategory] = useState<RuleCategory>("standing");
  const [editContent, setEditContent] = useState("");

  const [newTitle, setNewTitle] = useState("");
  const [newSource, setNewSource] = useState("custom.md");
  const [newScope, setNewScope] = useState<RuleScope>("project");
  const [newCategory, setNewCategory] = useState<RuleCategory>("custom");
  const [newContent, setNewContent] = useState("");
  const [formError, setFormError] = useState<string | null>(null);

  const visibleRules = scopeFilter === "all" ? rules : rules.filter((r) => r.scope === scopeFilter);
  const activeCount = rules.filter((r) => r.enabled).length;

  function beginEdit(rule: RuleEntry) {
    setEditingId(rule.id);
    setEditTitle(rule.title);
    setEditSource(rule.sourceFile);
    setEditScope(rule.scope);
    setEditCategory(rule.category);
    setEditContent(rule.content);
  }

  function saveEdit(id: string) {
    if (!editTitle.trim() || !editContent.trim()) return;
    dispatch({
      type: "update_rule",
      id,
      patch: {
        title: editTitle,
        sourceFile: editSource,
        scope: editScope,
        category: editCategory,
        content: editContent,
      },
    });
    setEditingId(null);
  }

  function handleAddRule(e: FormEvent) {
    e.preventDefault();
    if (!newTitle.trim() || !newContent.trim()) {
      setFormError("Rule title and instructions are required.");
      return;
    }
    dispatch({
      type: "add_rule",
      rule: {
        title: newTitle,
        sourceFile: newSource,
        scope: newScope,
        category: newCategory,
        content: newContent,
        enabled: true,
      },
    });
    setNewTitle("");
    setNewSource("custom.md");
    setNewContent("");
    setFormError(null);
  }

  return (
    <div className="ab-stack" data-subview="rules">
      <div className="ab-section-head">
        <h2 className="ab-section-title">Standing Rules ({activeCount}/{rules.length} active)</h2>
        <div className="ab-seg" role="radiogroup" aria-label="Filter rules by scope">
          {(["all", "global", "project"] as const).map((scope) => (
            <button
              key={scope}
              type="button"
              role="radio"
              className={`ab-seg-btn${scopeFilter === scope ? " active" : ""}`}
              aria-checked={scopeFilter === scope}
              onClick={() => setScopeFilter(scope)}
            >
              {scope === "all" ? "All" : scope === "global" ? "Global" : "Project"}
            </button>
          ))}
        </div>
      </div>

      <div className="ab-stack">
        {visibleRules.map((rule) => (
          <article key={rule.id} className={`ab-card${rule.enabled ? "" : " disabled"}`} data-rule-id={rule.id}>
            {editingId === rule.id ? (
              <div className="ab-form">
                <div className="ab-form-row">
                  <div className="ab-field">
                    <label htmlFor={`${baseId}-edit-title`}>Rule title</label>
                    <input
                      id={`${baseId}-edit-title`}
                      className="ab-input"
                      value={editTitle}
                      onChange={(e) => setEditTitle(e.target.value)}
                    />
                  </div>
                  <div className="ab-field">
                    <label htmlFor={`${baseId}-edit-source`}>Source file</label>
                    <input
                      id={`${baseId}-edit-source`}
                      className="ab-input"
                      value={editSource}
                      onChange={(e) => setEditSource(e.target.value)}
                    />
                  </div>
                </div>
                <div className="ab-form-row">
                  <div className="ab-field">
                    <label htmlFor={`${baseId}-edit-scope`}>Scope</label>
                    <select
                      id={`${baseId}-edit-scope`}
                      className="ab-select"
                      value={editScope}
                      onChange={(e) => setEditScope(e.target.value as RuleScope)}
                    >
                      <option value="global">Global</option>
                      <option value="project">Project</option>
                    </select>
                  </div>
                  <div className="ab-field">
                    <label htmlFor={`${baseId}-edit-cat`}>Category</label>
                    <select
                      id={`${baseId}-edit-cat`}
                      className="ab-select"
                      value={editCategory}
                      onChange={(e) => setEditCategory(e.target.value as RuleCategory)}
                    >
                      <option value="standing">Standing</option>
                      <option value="never_do">Never-Do</option>
                      <option value="custom">Custom</option>
                    </select>
                  </div>
                </div>
                <div className="ab-field">
                  <label htmlFor={`${baseId}-edit-content`}>Rule content</label>
                  <textarea
                    id={`${baseId}-edit-content`}
                    className="ab-textarea"
                    value={editContent}
                    onChange={(e) => setEditContent(e.target.value)}
                  />
                </div>
                <div className="ab-actions">
                  <button type="button" className="ab-btn ab-btn-primary" onClick={() => saveEdit(rule.id)}>
                    Save rule
                  </button>
                  <button type="button" className="ab-btn" onClick={() => setEditingId(null)}>
                    Cancel
                  </button>
                </div>
              </div>
            ) : (
              <>
                <div className="ab-card-head">
                  <div className="ab-card-title-group">
                    <h3 className="ab-card-title">{rule.title}</h3>
                    <div className="ab-chips">
                      <span className="ab-chip ab-mono">{rule.sourceFile}</span>
                      <span className={`ab-chip ${rule.scope === "global" ? "ab-chip-info" : "ab-chip-ok"}`}>
                        {rule.scope === "global" ? "Global" : "Project"}
                      </span>
                      {rule.category === "never_do" && <span className="ab-chip ab-chip-bad">Never-Do</span>}
                      {rule.category === "custom" && <span className="ab-chip ab-chip-warn">Custom</span>}
                    </div>
                  </div>
                  <SwitchButton
                    checked={rule.enabled}
                    label={`Toggle rule ${rule.title}`}
                    onToggle={() => dispatch({ type: "toggle_rule", id: rule.id })}
                  />
                </div>
                <p className="ab-card-body">{rule.content}</p>
                <div className="ab-actions">
                  <button type="button" className="ab-btn" onClick={() => beginEdit(rule)}>
                    Edit
                  </button>
                  <button
                    type="button"
                    className="ab-btn ab-btn-danger"
                    onClick={() => dispatch({ type: "remove_rule", id: rule.id })}
                  >
                    Remove
                  </button>
                </div>
              </>
            )}
          </article>
        ))}
      </div>

      <form className="ab-card ab-form" onSubmit={handleAddRule} aria-label="Add standing rule">
        <h3 className="ab-card-title">Add Standing Rule</h3>
        <div className="ab-form-row">
          <div className="ab-field">
            <label htmlFor={`${baseId}-new-title`}>Rule title</label>
            <input
              id={`${baseId}-new-title`}
              className="ab-input"
              placeholder="e.g. Never merge without tests"
              value={newTitle}
              onChange={(e) => setNewTitle(e.target.value)}
            />
          </div>
          <div className="ab-field">
            <label htmlFor={`${baseId}-new-source`}>Source file</label>
            <input
              id={`${baseId}-new-source`}
              className="ab-input"
              placeholder="AGENTS.md / GEMINI.md / custom.md"
              value={newSource}
              onChange={(e) => setNewSource(e.target.value)}
            />
          </div>
        </div>
        <div className="ab-form-row">
          <div className="ab-field">
            <label htmlFor={`${baseId}-new-scope`}>Scope</label>
            <select
              id={`${baseId}-new-scope`}
              className="ab-select"
              value={newScope}
              onChange={(e) => setNewScope(e.target.value as RuleScope)}
            >
              <option value="global">Global</option>
              <option value="project">Project</option>
            </select>
          </div>
          <div className="ab-field">
            <label htmlFor={`${baseId}-new-cat`}>Category</label>
            <select
              id={`${baseId}-new-cat`}
              className="ab-select"
              value={newCategory}
              onChange={(e) => setNewCategory(e.target.value as RuleCategory)}
            >
              <option value="standing">Standing</option>
              <option value="never_do">Never-Do</option>
              <option value="custom">Custom</option>
            </select>
          </div>
        </div>
        <div className="ab-field">
          <label htmlFor={`${baseId}-new-content`}>Rule instructions</label>
          <textarea
            id={`${baseId}-new-content`}
            className="ab-textarea"
            placeholder="Describe the guardrail or standing instruction…"
            value={newContent}
            onChange={(e) => setNewContent(e.target.value)}
          />
        </div>
        {formError && (
          <p className="ab-error" role="alert">
            {formError}
          </p>
        )}
        <div className="ab-actions">
          <button type="submit" className="ab-btn ab-btn-primary">
            Add rule
          </button>
        </div>
      </form>

      <section className="ab-card" aria-label="Live rules preview">
        <h3 className="ab-card-title">Live Active Rules Preview</h3>
        <pre className="ab-preview">{buildRulesPreview(rules)}</pre>
      </section>
    </div>
  );
}

function PersonalitySubView({
  personality,
  dispatch,
}: {
  personality: AgentBrainState["personality"];
  dispatch: (action: AgentBrainAction) => void;
}) {
  const baseId = useId();
  return (
    <div className="ab-stack" data-subview="personality">
      <div className="ab-card">
        <h2 className="ab-section-title">Tone &amp; Persona</h2>
        <div className="ab-persona-list" role="radiogroup" aria-label="Tone and persona preset">
          {PERSONA_META.map((preset) => (
            <button
              key={preset.id}
              type="button"
              role="radio"
              className="ab-persona-card"
              aria-checked={personality.persona === preset.id}
              onClick={() => dispatch({ type: "update_personality", patch: { persona: preset.id } })}
            >
              <span className="ab-card-title">{preset.label}</span>
              <span className="ab-card-body">{preset.hint}</span>
            </button>
          ))}
        </div>
      </div>

      <div className="ab-card">
        <h2 className="ab-section-title">Reply Verbosity</h2>
        <div className="ab-seg" role="radiogroup" aria-label="Reply verbosity">
          {VERBOSITY_META.map((v) => (
            <button
              key={v.id}
              type="button"
              role="radio"
              className={`ab-seg-btn${personality.verbosity === v.id ? " active" : ""}`}
              aria-checked={personality.verbosity === v.id}
              onClick={() => dispatch({ type: "update_personality", patch: { verbosity: v.id } })}
            >
              {v.label}
            </button>
          ))}
        </div>
      </div>

      <div className="ab-card ab-stack">
        <h2 className="ab-section-title">Reply &amp; Dispatch Behavior</h2>
        <div className="ab-toggle-row">
          <div className="ab-card-title-group">
            <span className="ab-card-title">Quiet-by-default</span>
            <span className="ab-card-body">Suppress routine progress chatter; surface blockers, milestones, and final results.</span>
          </div>
          <SwitchButton
            checked={personality.quietByDefault}
            label="Quiet-by-default"
            onToggle={() =>
              dispatch({
                type: "update_personality",
                patch: { quietByDefault: !personality.quietByDefault },
              })
            }
          />
        </div>

        <div className="ab-toggle-row">
          <div className="ab-card-title-group">
            <span className="ab-card-title">Parallel work on rapid messages</span>
            <span className="ab-card-body">Keep independent background workstreams running instead of serializing on follow-ups.</span>
          </div>
          <SwitchButton
            checked={personality.parallelWorkOnRapidMessages}
            label="Parallel work on rapid messages"
            onToggle={() =>
              dispatch({
                type: "update_personality",
                patch: { parallelWorkOnRapidMessages: !personality.parallelWorkOnRapidMessages },
              })
            }
          />
        </div>
      </div>

      <div className="ab-card ab-form">
        <div className="ab-field">
          <label htmlFor={`${baseId}-custom-instructions`}>Custom Personality Instructions</label>
          <textarea
            id={`${baseId}-custom-instructions`}
            className="ab-textarea"
            value={personality.customInstructions}
            onChange={(e) =>
              dispatch({
                type: "update_personality",
                patch: { customInstructions: e.target.value },
              })
            }
            placeholder="Specify custom communication preferences, formatting rules, or handoff tone…"
          />
        </div>
      </div>

      <section className="ab-card" aria-label="Live personality preview">
        <h3 className="ab-card-title">Effective Style Profile</h3>
        <pre className="ab-preview">{buildPersonalityPreview(personality)}</pre>
      </section>
    </div>
  );
}

function AgentFileConflicts({ conflicts, onSettle }: {
  conflicts: AgentFileConflict[];
  onSettle?: AgentBrainPanelViewProps["onSettleConflict"];
}) {
  return (
    <>
      {conflicts.map((conflict) => (
        <section key={conflict.host.id} className="ab-card" aria-label={`Conflict: ${conflict.host.name}`}>
          <p>Your draft of {conflict.host.name} differs from the host file. Choose one before applying.</p>
          <details>
            <summary>Host file</summary>
            <pre className="ab-preview">{conflict.content}</pre>
          </details>
          <div className="ab-actions">
            <button type="button" className="ab-btn" onClick={() => onSettle?.(conflict, "draft")}>Keep my draft</button>
            <button type="button" className="ab-btn ab-btn-danger" onClick={() => onSettle?.(conflict, "host")}>Discard draft and load host file</button>
          </div>
        </section>
      ))}
    </>
  );
}

function AgentFilesSubView({
  agentFiles,
  dispatch,
}: {
  agentFiles: AgentFileEntry[];
  dispatch: (action: AgentBrainAction) => void;
}) {
  const baseId = useId();
  const [editingId, setEditingId] = useState<string | null>(null);
  const [editDraft, setEditDraft] = useState<Omit<AgentFileEntry, "id"> | null>(null);

  const [name, setName] = useState("");
  const [filePath, setFilePath] = useState("");
  const [role, setRole] = useState("");
  const [modelPin, setModelPin] = useState("inherit");
  const [workspaceMode, setWorkspaceMode] = useState<WorkspaceMode>("worktree");
  const [instructions, setInstructions] = useState("");
  const [formError, setFormError] = useState<string | null>(null);

  function startEdit(agent: AgentFileEntry) {
    setEditingId(agent.id);
    setEditDraft({
      name: agent.name,
      filePath: agent.filePath,
      role: agent.role,
      modelPin: agent.modelPin,
      workspaceMode: agent.workspaceMode,
      instructions: agent.instructions,
      enabled: agent.enabled,
    });
  }

  function saveEdit(id: string) {
    if (!editDraft || !editDraft.name.trim() || !editDraft.role.trim()) return;
    dispatch({ type: "update_agent_file", id, patch: editDraft });
    setEditingId(null);
    setEditDraft(null);
  }

  function handleAddAgent(e: FormEvent) {
    e.preventDefault();
    if (!name.trim() || !role.trim()) {
      setFormError("Agent name and role are required.");
      return;
    }
    dispatch({
      type: "add_agent_file",
      agent: {
        name,
        filePath,
        role,
        modelPin,
        workspaceMode,
        instructions,
        enabled: true,
      },
    });
    setName("");
    setFilePath("");
    setRole("");
    setModelPin("inherit");
    setWorkspaceMode("worktree");
    setInstructions("");
    setFormError(null);
  }

  return (
    <div className="ab-stack" data-subview="agents">
      <div className="ab-section-head">
        <h2 className="ab-section-title">Agent Files &amp; Subagents ({agentFiles.filter((a) => a.enabled).length}/{agentFiles.length} enabled)</h2>
      </div>

      <div className="ab-stack">
        {agentFiles.map((agent) => (
          <article key={agent.id} className={`ab-card${agent.enabled ? "" : " disabled"}`} data-agent-id={agent.id}>
            {editingId === agent.id && editDraft ? (
              <div className="ab-form">
                <div className="ab-form-row">
                  <div className="ab-field">
                    <label htmlFor={`${baseId}-ea-name`}>Name</label>
                    <input
                      id={`${baseId}-ea-name`}
                      className="ab-input"
                      value={editDraft.name}
                      onChange={(e) => setEditDraft({ ...editDraft, name: e.target.value })}
                    />
                  </div>
                  <div className="ab-field">
                    <label htmlFor={`${baseId}-ea-path`}>Agent file path</label>
                    <input
                      id={`${baseId}-ea-path`}
                      className="ab-input"
                      value={editDraft.filePath}
                      onChange={(e) => setEditDraft({ ...editDraft, filePath: e.target.value })}
                    />
                  </div>
                </div>
                <div className="ab-field">
                  <label htmlFor={`${baseId}-ea-role`}>Role</label>
                  <input
                    id={`${baseId}-ea-role`}
                    className="ab-input"
                    value={editDraft.role}
                    onChange={(e) => setEditDraft({ ...editDraft, role: e.target.value })}
                  />
                </div>
                <div className="ab-form-row">
                  <div className="ab-field">
                    <label htmlFor={`${baseId}-ea-model`}>Model Pin</label>
                    <input
                      id={`${baseId}-ea-model`}
                      className="ab-input"
                      value={editDraft.modelPin}
                      onChange={(e) => setEditDraft({ ...editDraft, modelPin: e.target.value })}
                    />
                  </div>
                  <div className="ab-field">
                    <label htmlFor={`${baseId}-ea-ws`}>Workspace Mode</label>
                    <select
                      id={`${baseId}-ea-ws`}
                      className="ab-select"
                      value={editDraft.workspaceMode}
                      onChange={(e) => setEditDraft({ ...editDraft, workspaceMode: e.target.value as WorkspaceMode })}
                    >
                      {WORKSPACE_MODES.map((m) => (
                        <option key={m.id} value={m.id}>
                          {m.label}
                        </option>
                      ))}
                    </select>
                  </div>
                </div>
                <div className="ab-field">
                  <label htmlFor={`${baseId}-ea-inst`}>Instructions</label>
                  <textarea
                    id={`${baseId}-ea-inst`}
                    className="ab-textarea"
                    value={editDraft.instructions}
                    onChange={(e) => setEditDraft({ ...editDraft, instructions: e.target.value })}
                  />
                </div>
                <div className="ab-actions">
                  <button type="button" className="ab-btn ab-btn-primary" onClick={() => saveEdit(agent.id)}>
                    Save agent draft
                  </button>
                  <button type="button" className="ab-btn" onClick={() => setEditingId(null)}>
                    Cancel
                  </button>
                </div>
              </div>
            ) : (
              <>
                <div className="ab-card-head">
                  <div className="ab-card-title-group">
                    <h3 className="ab-card-title">{agent.name}</h3>
                    <span className="ab-mono ab-card-body">{agent.filePath}</span>
                  </div>
                  <SwitchButton
                    checked={agent.enabled}
                    label={`Toggle agent ${agent.name}`}
                    onToggle={() => dispatch({ type: "toggle_agent_file", id: agent.id })}
                  />
                </div>
                <p className="ab-card-body">{agent.role}</p>
                <div className="ab-chips">
                  <span className="ab-chip ab-chip-info">Model: {agent.modelPin}</span>
                  <span className="ab-chip ab-chip-ok">Workspace: {agent.workspaceMode}</span>
                </div>
                {agent.instructions && <p className="ab-card-body">{agent.instructions}</p>}
                <div className="ab-actions">
                  <button type="button" className="ab-btn" onClick={() => startEdit(agent)}>
                    Edit
                  </button>
                  <button
                    type="button"
                    className="ab-btn ab-btn-danger"
                    onClick={() => dispatch({ type: "remove_agent_file", id: agent.id })}
                  >
                    Remove
                  </button>
                </div>
              </>
            )}
          </article>
        ))}
      </div>

      <form className="ab-card ab-form" onSubmit={handleAddAgent} aria-label="Add custom agent file">
        <h3 className="ab-card-title">Add Custom Agent File</h3>
        <div className="ab-form-row">
          <div className="ab-field">
            <label htmlFor={`${baseId}-na-name`}>Name</label>
            <input
              id={`${baseId}-na-name`}
              className="ab-input"
              placeholder="e.g. Security Auditor"
              value={name}
              onChange={(e) => setName(e.target.value)}
            />
          </div>
          <div className="ab-field">
            <label htmlFor={`${baseId}-na-path`}>File path (.agents/)</label>
            <input
              id={`${baseId}-na-path`}
              className="ab-input"
              placeholder=".agents/security-auditor.md"
              value={filePath}
              onChange={(e) => setFilePath(e.target.value)}
            />
          </div>
        </div>
        <div className="ab-field">
          <label htmlFor={`${baseId}-na-role`}>Role</label>
          <input
            id={`${baseId}-na-role`}
            className="ab-input"
            placeholder="Audit auth boundaries, secrets, and untrusted inputs"
            value={role}
            onChange={(e) => setRole(e.target.value)}
          />
        </div>
        <div className="ab-form-row">
          <div className="ab-field">
            <label htmlFor={`${baseId}-na-model`}>Model Pin</label>
            <input
              id={`${baseId}-na-model`}
              className="ab-input"
              placeholder="inherit / claude-opus-5-6 / gemini-4-neon"
              value={modelPin}
              onChange={(e) => setModelPin(e.target.value)}
            />
          </div>
          <div className="ab-field">
            <label htmlFor={`${baseId}-na-ws`}>Workspace Mode</label>
            <select
              id={`${baseId}-na-ws`}
              className="ab-select"
              value={workspaceMode}
              onChange={(e) => setWorkspaceMode(e.target.value as WorkspaceMode)}
            >
              {WORKSPACE_MODES.map((m) => (
                <option key={m.id} value={m.id}>
                  {m.label}
                </option>
              ))}
            </select>
          </div>
        </div>
        <div className="ab-field">
          <label htmlFor={`${baseId}-na-inst`}>Instructions</label>
          <textarea
            id={`${baseId}-na-inst`}
            className="ab-textarea"
            placeholder="System instructions for this subagent…"
            value={instructions}
            onChange={(e) => setInstructions(e.target.value)}
          />
        </div>
        {formError && (
          <p className="ab-error" role="alert">
            {formError}
          </p>
        )}
        <div className="ab-actions">
          <button type="submit" className="ab-btn ab-btn-primary">
            Add agent file
          </button>
        </div>
      </form>
    </div>
  );
}

function SkillsMemorySubView({
  skills,
  memoryNotes,
  coachLessons,
  dispatch,
}: {
  skills?: AgentBrainState["skills"];
  memoryNotes: AgentBrainState["memoryNotes"];
  coachLessons: AgentBrainState["coachLessons"];
  dispatch: (action: AgentBrainAction) => void;
}) {
  const baseId = useId();
  const [editingNoteId, setEditingNoteId] = useState<string | null>(null);
  const [noteTitle, setNoteTitle] = useState("");
  const [noteContent, setNoteContent] = useState("");
  const [newNoteTitle, setNewNoteTitle] = useState("");
  const [newNoteContent, setNewNoteContent] = useState("");

  const pendingLessons = coachLessons.filter((l) => l.status === "pending").length;

  function handleAddNote(e: FormEvent) {
    e.preventDefault();
    if (!newNoteTitle.trim() || !newNoteContent.trim()) return;
    dispatch({ type: "add_memory_note", title: newNoteTitle, content: newNoteContent });
    setNewNoteTitle("");
    setNewNoteContent("");
  }

  return (
    <div className="ab-stack" data-subview="skills">
      {skills && <section className="ab-stack" aria-label="Skill settings">
        <h2 className="ab-section-title">Skills ({skills.filter((s) => s.enabled).length}/{skills.length} enabled)</h2>
        {skills.map((skill) => (
          <article key={skill.id} className={`ab-card${skill.enabled ? "" : " disabled"}`} data-skill-id={skill.id}>
            <div className="ab-card-head">
              <div className="ab-card-title-group">
                <h3 className="ab-card-title">{skill.name}</h3>
                <span className="ab-mono ab-card-body">{skill.path}</span>
              </div>
              <SwitchButton
                checked={skill.enabled}
                label={`Toggle skill ${skill.name}`}
                onToggle={() => dispatch({ type: "toggle_skill", id: skill.id })}
              />
            </div>
            <p className="ab-card-body">{skill.triggerDescription}</p>
          </article>
        ))}
      </section>}

      <section className="ab-stack" aria-label="Coach Loop Lessons">
        <h2 className="ab-section-title">Coach Loop Lessons ({pendingLessons} pending)</h2>
        {coachLessons.map((lesson) => (
          <article key={lesson.id} className="ab-card" data-lesson-id={lesson.id}>
            <div className="ab-card-head">
              <div className="ab-card-title-group">
                <h3 className="ab-card-title">{lesson.title}</h3>
                <span className="ab-card-body">{lesson.source}</span>
              </div>
              <span
                className={`ab-chip ${
                  lesson.status === "approved"
                    ? "ab-chip-ok"
                    : lesson.status === "rejected"
                      ? "ab-chip-bad"
                      : "ab-chip-warn"
                }`}
              >
                {lesson.status === "pending" ? "Pending decision" :
                  `Draft · ${lesson.status === "approved" ? "Approved" : "Rejected"}`}
              </span>
            </div>
            <p className="ab-card-body">{lesson.rationale}</p>
            <p className="ab-preview">{lesson.proposedRule}</p>
            <div className="ab-actions">
              <button
                type="button"
                className="ab-btn ab-btn-primary"
                disabled={lesson.status === "approved"}
                onClick={() => dispatch({ type: "set_coach_lesson_status", id: lesson.id, status: "approved" })}
              >
                Approve
              </button>
              <button
                type="button"
                className="ab-btn ab-btn-danger"
                disabled={lesson.status === "rejected"}
                onClick={() => dispatch({ type: "set_coach_lesson_status", id: lesson.id, status: "rejected" })}
              >
                Reject
              </button>
            </div>
          </article>
        ))}
      </section>

      <section className="ab-stack" aria-label="Persistent Memory Notes">
        <h2 className="ab-section-title">Persistent Memory Notes</h2>
        {memoryNotes.map((note) => (
          <article key={note.id} className="ab-card" data-memory-id={note.id}>
            {editingNoteId === note.id ? (
              <div className="ab-form">
                <div className="ab-field">
                  <label htmlFor={`${baseId}-en-title`}>Note title</label>
                  <input
                    id={`${baseId}-en-title`}
                    className="ab-input"
                    value={noteTitle}
                    onChange={(e) => setNoteTitle(e.target.value)}
                  />
                </div>
                <div className="ab-field">
                  <label htmlFor={`${baseId}-en-body`}>Note content</label>
                  <textarea
                    id={`${baseId}-en-body`}
                    className="ab-textarea"
                    value={noteContent}
                    onChange={(e) => setNoteContent(e.target.value)}
                  />
                </div>
                <div className="ab-actions">
                  <button
                    type="button"
                    className="ab-btn ab-btn-primary"
                    onClick={() => {
                      dispatch({ type: "update_memory_note", id: note.id, title: noteTitle, content: noteContent });
                      setEditingNoteId(null);
                    }}
                  >
                    Save note
                  </button>
                  <button type="button" className="ab-btn" onClick={() => setEditingNoteId(null)}>
                    Cancel
                  </button>
                </div>
              </div>
            ) : (
              <>
                <div className="ab-card-head">
                  <h3 className="ab-card-title">{note.title}</h3>
                  <span className="ab-chip">Updated {note.updatedAt}</span>
                </div>
                <p className="ab-card-body">{note.content}</p>
                <div className="ab-actions">
                  <button
                    type="button"
                    className="ab-btn"
                    onClick={() => {
                      setEditingNoteId(note.id);
                      setNoteTitle(note.title);
                      setNoteContent(note.content);
                    }}
                  >
                    Edit note
                  </button>
                </div>
              </>
            )}
          </article>
        ))}

        <form className="ab-card ab-form" onSubmit={handleAddNote} aria-label="Add memory note">
          <h3 className="ab-card-title">Add Memory Note</h3>
          <div className="ab-field">
            <label htmlFor={`${baseId}-nn-title`}>Title</label>
            <input
              id={`${baseId}-nn-title`}
              className="ab-input"
              placeholder="e.g. Deploy Checklist"
              value={newNoteTitle}
              onChange={(e) => setNewNoteTitle(e.target.value)}
            />
          </div>
          <div className="ab-field">
            <label htmlFor={`${baseId}-nn-body`}>Content</label>
            <textarea
              id={`${baseId}-nn-body`}
              className="ab-textarea"
              placeholder="Persistent operational context for agents…"
              value={newNoteContent}
              onChange={(e) => setNewNoteContent(e.target.value)}
            />
          </div>
          <div className="ab-actions">
            <button type="submit" className="ab-btn ab-btn-primary">
              Add memory note
            </button>
          </div>
        </form>
      </section>
    </div>
  );
}

function McpToolsSubView({
  mcpServers,
  dispatch,
  statuses,
}: {
  mcpServers: AgentBrainState["mcpServers"];
  statuses?: McpStatusById;
  dispatch: (action: AgentBrainAction) => void;
}) {
  const baseId = useId();
  const [name, setName] = useState("");
  const [transport, setTransport] = useState<McpTransport>("stdio");
  const [endpoint, setEndpoint] = useState("");
  const [argsText, setArgsText] = useState("");
  const [credentialRef, setCredentialRef] = useState("");
  const [toolsText, setToolsText] = useState("");
  const [formError, setFormError] = useState<string | null>(null);

  const safeServers = safeMcpServers(mcpServers);

  function updateField(value: string, setter: (value: string) => void) {
    if (containsMcpCredentials(value)) {
      setter("");
      setFormError("Remove inline credentials and use a host credential reference.");
      return;
    }
    setter(value);
    setFormError(null);
  }

  function handleAddServer(e: FormEvent) {
    e.preventDefault();
    const server = {
      name,
      category: "custom" as const,
      transport,
      endpoint,
      args: transport === "stdio" ? argsText.split(/\r?\n/).map((arg) => arg.trim()).filter(Boolean) : undefined,
      credentialRef,
      tools: toolsText.split(",").map((tool) => tool.trim()).filter(Boolean),
      enabled: true,
    };
    const error = validateMcpDraft(server);
    if (error) {
      setFormError(error);
      return;
    }
    dispatch({ type: "add_mcp_server", server });
    setName("");
    setEndpoint("");
    setArgsText("");
    setCredentialRef("");
    setToolsText("");
    setFormError(null);
  }

  const connectedCount = safeServers.filter((server) => server.enabled && statuses?.[server.id] === "connected").length;

  return (
    <div className="ab-stack" data-subview="mcp">
      <div className="ab-section-head">
        <h2 className="ab-section-title">
          MCP Servers &amp; Tools ({connectedCount}/{safeServers.length} connected)
        </h2>
      </div>

      <div className="ab-stack">
        {safeServers.map((server) => {
          const status = statuses && Object.prototype.hasOwnProperty.call(statuses, server.id) ? statuses[server.id] : undefined;
          return (
            <article key={server.id} className={`ab-card${server.enabled ? "" : " disabled"}`} data-mcp-id={server.id}>
              <div className="ab-card-head">
                <div className="ab-card-title-group">
                  <h3 className="ab-card-title">{server.name}</h3>
                  <span className="ab-mono ab-card-body">
                    {[server.endpoint, ...(server.args ?? [])].join(" ")}
                  </span>
                </div>
                <SwitchButton
                  checked={server.enabled}
                  label={`Toggle MCP server ${server.name}`}
                  onToggle={() => dispatch({ type: "toggle_mcp_server", id: server.id })}
                />
              </div>
              <div className="ab-chips">
                <span className="ab-chip ab-chip-info">{server.transport.toUpperCase()}</span>
                <span className={`ab-chip${status === "connected" ? " ab-chip-ok" : ""}`}>
                  {status ?? "Draft / Pending Apply"}
                </span>
                {server.credentialRef && <span className="ab-chip">Credential reference: {server.credentialRef}</span>}
                {server.tools.map((tool) => (
                  <span key={tool} className="ab-chip ab-mono">
                    {tool}
                  </span>
                ))}
              </div>
            </article>
          );
        })}
      </div>

      <form className="ab-card ab-form" onSubmit={handleAddServer} aria-label="Add custom MCP server">
        <h3 className="ab-card-title">Add Custom MCP Endpoint</h3>
        <div className="ab-form-row">
          <div className="ab-field">
            <label htmlFor={`${baseId}-mcp-name`}>Server name</label>
            <input
              id={`${baseId}-mcp-name`}
              className="ab-input"
              placeholder="e.g. Staging Diagnostics MCP"
              value={name}
              onChange={(e) => updateField(e.target.value, setName)}
            />
          </div>
          <div className="ab-field">
            <label htmlFor={`${baseId}-mcp-transport`}>Transport</label>
            <select
              id={`${baseId}-mcp-transport`}
              className="ab-select"
              value={transport}
              onChange={(e) => {
                setTransport(e.target.value === "http" ? "http" : "stdio");
                setEndpoint("");
                setArgsText("");
                setFormError(null);
              }}
            >
              <option value="stdio">stdio</option>
              <option value="http">http (local draft only)</option>
            </select>
          </div>
        </div>
        <div className="ab-field">
          <label htmlFor={`${baseId}-mcp-endpoint`}>{transport === "http" ? "Endpoint URL" : "Executable"}</label>
          <input
            id={`${baseId}-mcp-endpoint`}
            className="ab-input"
            placeholder={transport === "http" ? "http://127.0.0.1:8788/mcp" : "npx"}
            value={endpoint}
            onChange={(e) => updateField(e.target.value, setEndpoint)}
          />
        </div>
        {transport === "stdio" && (
          <div className="ab-field">
            <label htmlFor={`${baseId}-mcp-args`}>Arguments (one per line)</label>
            <textarea
              id={`${baseId}-mcp-args`}
              className="ab-textarea"
              value={argsText}
              onChange={(e) => updateField(e.target.value, setArgsText)}
            />
          </div>
        )}
        <div className="ab-field">
          <label htmlFor={`${baseId}-mcp-ref`}>Host credential reference (optional)</label>
          <input
            id={`${baseId}-mcp-ref`}
            className="ab-input"
            value={credentialRef}
            onChange={(e) => updateField(e.target.value, setCredentialRef)}
          />
        </div>
        <div className="ab-field">
          <label htmlFor={`${baseId}-mcp-tools`}>Tools (comma-separated)</label>
          <input
            id={`${baseId}-mcp-tools`}
            className="ab-input"
            placeholder="diag_status, run_probe"
            value={toolsText}
            onChange={(e) => updateField(e.target.value, setToolsText)}
          />
        </div>
        {formError && (
          <p className="ab-error" role="alert">
            {formError}
          </p>
        )}
        <div className="ab-actions">
          <button type="submit" className="ab-btn ab-btn-primary">
            Add MCP draft
          </button>
        </div>
      </form>
    </div>
  );
}

export function AgentBrainPanelView({
  state,
  activeTab,
  onSelectTab,
  dispatch,
  onApplyDraft,
  applyMessage,
  agentNotice,
  agentConflicts,
  onSettleConflict,
  skillNotice,
  applying,
  applied,
  mcpStatuses,
}: AgentBrainPanelViewProps) {
  const tabRefs = useRef<(HTMLButtonElement | null)[]>([]);

  function onTabKeyDown(e: KeyboardEvent<HTMLDivElement>) {
    const idx = TAB_META.findIndex((t) => t.id === activeTab);
    if (idx === -1) return;
    let nextIdx: number | null = null;
    if (e.key === "ArrowRight") {
      nextIdx = (idx + 1) % TAB_META.length;
    } else if (e.key === "ArrowLeft") {
      nextIdx = (idx - 1 + TAB_META.length) % TAB_META.length;
    } else if (e.key === "Home") {
      nextIdx = 0;
    } else if (e.key === "End") {
      nextIdx = TAB_META.length - 1;
    }
    if (nextIdx === null) return;
    e.preventDefault();
    onSelectTab(TAB_META[nextIdx].id);
    tabRefs.current[nextIdx]?.focus();
  }

  return (
    <section className="ab-root" aria-labelledby="ab-heading">
      <header className="ab-header">
        <div className="ab-header-row">
          <h1 id="ab-heading" className="ab-title">
            Agent Brain
          </h1>
          <button
            type="button"
            className="ab-btn"
            onClick={() => dispatch({ type: "reset_defaults" })}
          >
            Reset defaults
          </button>
        </div>
        <p className="ab-subtitle">
          Configure standing rules, persona &amp; reply style, agent files, skills, memory, Coach Loop lessons, and MCP tools.
        </p>
      </header>

      <div className="ab-tabs" role="tablist" aria-label="Agent Brain sections" onKeyDown={onTabKeyDown}>
        {TAB_META.map((tab, index) => (
          <button
            key={tab.id}
            ref={(el) => { tabRefs.current[index] = el; }}
            type="button"
            role="tab"
            id={`ab-tab-${tab.id}`}
            className={`ab-tab${activeTab === tab.id ? " active" : ""}`}
            aria-selected={activeTab === tab.id}
            aria-controls={`ab-panel-${tab.id}`}
            tabIndex={activeTab === tab.id ? 0 : -1}
            onClick={() => onSelectTab(tab.id)}
          >
            {tab.label}
          </button>
        ))}
      </div>

      <div
        className="ab-panel"
        role="tabpanel"
        id={`ab-panel-${activeTab}`}
        aria-labelledby={`ab-tab-${activeTab}`}
        tabIndex={0}
      >
        {(activeTab === "agents" || activeTab === "skills" || activeTab === "mcp") && (
          <div className="ab-actions">
            <span className="ab-chip">{applied ? activeTab === "skills" ? "Skills saved" : "Host applied" : "Draft / Pending Apply"}</span>
            <button type="button" className="ab-btn ab-btn-primary" disabled={!onApplyDraft || applying || applied} onClick={onApplyDraft}>
              {activeTab === "agents" ? "Apply agent files" : activeTab === "skills" ? "Apply skills" : "Apply MCP settings"}
            </button>
            <span role="status">{applyMessage ?? (!onApplyDraft ? "Host backend unavailable." : "")}</span>
          </div>
        )}
        {activeTab === "rules" && <RulesSubView rules={state.rules} dispatch={dispatch} />}
        {activeTab === "personality" && <PersonalitySubView personality={state.personality} dispatch={dispatch} />}
        {activeTab === "agents" && agentConflicts && <AgentFileConflicts conflicts={agentConflicts} onSettle={onSettleConflict} />}
        {activeTab === "agents" && !agentNotice && <AgentFilesSubView agentFiles={state.agentFiles} dispatch={dispatch} />}
        {activeTab === "skills" && (
          <SkillsMemorySubView
            skills={skillNotice ? undefined : state.skills}
            memoryNotes={state.memoryNotes}
            coachLessons={state.coachLessons}
            dispatch={dispatch}
          />
        )}
        {activeTab === "mcp" && <McpToolsSubView mcpServers={state.mcpServers} dispatch={dispatch} statuses={mcpStatuses} />}
      </div>
    </section>
  );
}

export function AgentBrainPanel({
  initialTab = "rules",
  loadAgentFiles,
  loadSkills,
  initialState,
  storage,
  onApplyDraft,
}: AgentBrainPanelProps = {}) {
  const [activeTab, setActiveTab] = useState<AgentBrainTab>(initialTab);
  const [state, dispatch] = useReducer(agentBrainReducer, initialState, (provided) => provided ?? loadAgentBrainState(storage));

  const inFlight = useRef(false);
  const [applying, setApplying] = useState(false);
  const [applyMessage, setApplyMessage] = useState<{ section: ApplySection; text: string }>();
  const [appliedFiles, setAppliedFiles] = useState<AgentFileEntry[]>();
  const { baselines, agentNotice, conflicts, settleConflict } = useAgentFileSettings(loadAgentFiles, state.agentFiles, dispatch);
  const { appliedSkills, setAppliedSkills, skillNotice } = useSkillSettings(loadSkills, dispatch);
  const [appliedMcp, setAppliedMcp] = useState<{ snapshot: McpServerEntry[]; statuses: McpStatusById }>();

  const mcpStatuses = appliedMcp?.snapshot === state.mcpServers ? appliedMcp.statuses : undefined;
  const notice = activeTab === "agents" ? agentNotice : activeTab === "skills" ? skillNotice : undefined;
  const unsettled = activeTab === "agents" && conflicts.length > 0;
  const applied = activeTab === "agents" ? appliedFiles === state.agentFiles
    : activeTab === "skills" ? appliedSkills === state.skills
    : activeTab === "mcp" && mcpStatuses !== undefined &&
      safeMcpServers(state.mcpServers).every(({ id }) => Object.prototype.hasOwnProperty.call(mcpStatuses, id));

  async function applyDraft(section: ApplySection) {
    if (!onApplyDraft || inFlight.current) return;
    const request: AgentBrainApplyRequest = section === "agents"
      ? { section, files: state.agentFiles.map((file) => ({ ...file })), baselines }
      : section === "skills"
        ? { section, skills: state.skills.map((skill) => ({ ...skill })) }
        : { section, servers: safeMcpServers(state.mcpServers) };

    inFlight.current = true;
    setApplying(true);
    setApplyMessage(undefined);
    try {
      const result = await onApplyDraft(request);
      if (result?.ok !== true) {
        setApplyMessage({ section, text: result?.message ?? "The host did not apply this draft." });
        return;
      }
      if (request.section === "agents") setAppliedFiles(state.agentFiles);
      if (request.section === "skills") setAppliedSkills(state.skills);
      if (request.section === "mcp") {
        const statuses = confirmedMcpStatuses(request.servers, result.mcpStatuses);
        setAppliedMcp({ snapshot: state.mcpServers, statuses });
        const caveat = mcpApplyCaveat(request.servers, statuses);
        if (caveat) setApplyMessage({ section, text: caveat });
      }
    } catch {
      setApplyMessage({ section, text: "The host could not apply this draft." });
    } finally {
      inFlight.current = false;
      setApplying(false);
    }
  }

  // eslint-disable-next-line no-restricted-syntax -- synchronize local drafts with browser storage.
  useEffect(() => {
    saveAgentBrainState(state, storage);
  }, [state, storage]);

  function dispatchDraft(action: AgentBrainAction) {
    // A later agent can reuse this id, and must not inherit the right to replace the old file.
    if (action.type === "remove_agent_file") {
      baselines.delete(action.id);
      settleConflict(action.id);
    }
    dispatch(action);
  }

  function settle({ host }: AgentFileConflict, keep: "draft" | "host") {
    if (keep === "host") {
      const enabled = state.agentFiles.find(({ id }) => id === host.id)?.enabled ?? host.enabled;
      dispatch({ type: "load_agent_files", files: [{ ...host, enabled }] });
    }
    settleConflict(host.id);
  }

  return (
    <AgentBrainPanelView
      state={state}
      agentNotice={agentNotice}
      agentConflicts={conflicts}
      onSettleConflict={settle}
      skillNotice={skillNotice}
      activeTab={activeTab}
      onSelectTab={setActiveTab}
      dispatch={dispatchDraft}
      onApplyDraft={onApplyDraft && !notice && !unsettled && (activeTab === "agents" || activeTab === "skills" || activeTab === "mcp")
        ? () => void applyDraft(activeTab) : undefined}
      applyMessage={notice ?? (unsettled ? "Resolve the conflicts below before applying."
        : applyMessage?.section === activeTab ? applyMessage.text : undefined)}
      applying={applying}
      applied={applied}
      mcpStatuses={mcpStatuses}
    />
  );
}

export default AgentBrainPanel;
