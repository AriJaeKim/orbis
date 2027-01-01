import { useCallback, useEffect, useId, useState, type FormEvent } from "react";
import {
  ADD_PROVIDER_TABS,
  COPY_FEEDBACK_MS,
  MAX_CONCURRENT_SLOTS,
  MIN_CONCURRENT_SLOTS,
  PROVIDER_CATEGORIES,
  PROVIDER_CATEGORY_LABELS,
  buildDiscoveryPrompt,
  buildSavedProviderPayload,
  buildSetupScript,
  createInitialAddProviderDraft,
  defaultSlotsForCategory,
  isEnvVarRef,
  parseAndValidateCapabilityJson,
  validateAddProviderDraft,
  type AddProviderDraft,
  type AddProviderFieldErrors,
  type AddProviderTab,
  type ProviderCapabilityReport,
  type ProviderCategory,
  type SavedProviderPayload,
} from "./addProviderModel";
import "./addProvider.css";

export interface AddProviderModalProps {
  open: boolean;
  onClose: () => void;
  /** Sync handlers close the dialog at once; a Promise keeps it open until the daemon answers (null = saved, text = why not). */
  onSave?: (payload: SavedProviderPayload) => void | Promise<string | null>;
  copyText?: (text: string) => Promise<void>;
}

async function defaultCopyText(text: string): Promise<void> {
  if (typeof navigator !== "undefined" && navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
    await navigator.clipboard.writeText(text);
    return;
  }
  throw new Error("Clipboard API unavailable");
}

const BASIC_TAB_FIELDS = new Set<keyof AddProviderFieldErrors>(["name", "category"]);

/** Mounts the form only while open, so every opening starts from a fresh draft. */
export function AddProviderModal({ open, ...formProps }: AddProviderModalProps) {
  return open ? <AddProviderForm {...formProps} /> : null;
}

function AddProviderForm({
  onClose,
  onSave,
  copyText = defaultCopyText,
}: Omit<AddProviderModalProps, "open">) {
  const titleId = useId();
  const [activeTab, setActiveTab] = useState<AddProviderTab>("basic");
  const [draft, setDraft] = useState<AddProviderDraft>(() => createInitialAddProviderDraft("cloud"));
  const [slotsTouched, setSlotsTouched] = useState(false);
  const [fieldErrors, setFieldErrors] = useState<AddProviderFieldErrors>({});
  const [capError, setCapError] = useState<string | null>(null);
  const [capNotice, setCapNotice] = useState<string | null>(null);
  const [parsedReport, setParsedReport] = useState<ProviderCapabilityReport | null>(null);
  const [copiedAction, setCopiedAction] = useState<"prompt" | "script" | null>(null);
  const [copyError, setCopyError] = useState<string | null>(null);
  const [saveError, setSaveError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  // eslint-disable-next-line no-restricted-syntax -- window Escape listener while the dialog is mounted.
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        onClose();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [onClose]);

  // eslint-disable-next-line no-restricted-syntax -- copy-feedback timer, cleared on cleanup.
  useEffect(() => {
    if (!copiedAction) return;
    const timer = setTimeout(() => setCopiedAction(null), COPY_FEEDBACK_MS);
    return () => clearTimeout(timer);
  }, [copiedAction]);

  const handleCategoryChange = useCallback(
    (nextCategory: ProviderCategory) => {
      setDraft((prev) => ({
        ...prev,
        category: nextCategory,
        maxConcurrentSlots: slotsTouched ? prev.maxConcurrentSlots : defaultSlotsForCategory(nextCategory),
      }));
      setParsedReport(null);
      setFieldErrors((prev) => ({ ...prev, category: undefined }));
    },
    [slotsTouched],
  );

  const handleCopyPrompt = useCallback(async () => {
    setCopyError(null);
    try {
      await copyText(buildDiscoveryPrompt(draft));
      setCopiedAction("prompt");
    } catch {
      setCopyError("Could not copy discovery prompt to clipboard.");
    }
  }, [copyText, draft]);

  const handleCopyScript = useCallback(async () => {
    setCopyError(null);
    try {
      await copyText(buildSetupScript(draft));
      setCopiedAction("script");
    } catch {
      setCopyError("Could not copy setup script to clipboard.");
    }
  }, [copyText, draft]);

  const handleApplyCapabilityJson = useCallback(() => {
    setCapError(null);
    setCapNotice(null);
    const result = parseAndValidateCapabilityJson(draft.capabilityJson);
    if (!result.ok) {
      setParsedReport(null);
      setCapError(result.message);
      return;
    }
    setParsedReport(result.report);
    setDraft((prev) => ({
      ...prev,
      ...result.autoFill,
      baseUrl: prev.baseUrl.trim() ? prev.baseUrl : (result.autoFill.baseUrl ?? prev.baseUrl),
    }));
    setSlotsTouched(true);
    setFieldErrors({});
    setCapNotice(
      `Validated v${result.report.schema_version} capability report (${result.report.models.length} model${result.report.models.length === 1 ? "" : "s"}). Advanced fields updated.`,
    );
  }, [draft.capabilityJson]);

  const handleSubmit = useCallback(
    (event: FormEvent<HTMLFormElement>) => {
      event.preventDefault();
      const errors = validateAddProviderDraft(draft);
      setFieldErrors(errors);
      const errorKeys = Object.keys(errors) as (keyof AddProviderFieldErrors)[];
      if (errorKeys.length > 0) {
        const hasBasicError = errorKeys.some((k) => BASIC_TAB_FIELDS.has(k));
        setActiveTab(hasBasicError ? "basic" : "advanced");
        return;
      }
      const payload = buildSavedProviderPayload(draft, parsedReport);
      const pending = onSave?.(payload);
      if (!pending) {
        onClose();
        return;
      }
      setSaving(true);
      setSaveError(null);
      void pending.then((failure) => {
        setSaving(false);
        if (failure) setSaveError(failure);
        else onClose();
      });
    },
    [draft, onClose, onSave, parsedReport],
  );

  const trimmedAuth = draft.apiKeyOrEnv.trim();
  const authBadgeText =
    trimmedAuth.length === 0
      ? "Optional"
      : isEnvVarRef(trimmedAuth)
        ? "Env var reference"
        : "Masked key (never logged)";

  return (
    <div
      className="fw-add-provider-backdrop"
      role="presentation"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        className="fw-add-provider-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        data-testid="add-provider-modal"
      >
        <header className="fw-add-provider-head">
          <div>
            <h2 id={titleId}>Add Provider</h2>
            <p className="muted small">
              Connect any cloud, local, Colab, or custom endpoint using the v1 capability probe schema.
            </p>
          </div>
          <button
            type="button"
            className="btn"
            onClick={onClose}
            aria-label="Close Add Provider modal"
          >
            Close
          </button>
        </header>

        <div className="fw-add-provider-tabs" role="tablist" aria-label="Add Provider sections">
          {ADD_PROVIDER_TABS.map((tab) => {
            const selected = activeTab === tab;
            return (
              <button
                key={tab}
                type="button"
                role="tab"
                id={`add-provider-tab-${tab}`}
                aria-selected={selected}
                aria-controls={`add-provider-panel-${tab}`}
                className={`fw-add-provider-tab${selected ? " active" : ""}`}
                onClick={() => setActiveTab(tab)}
              >
                {tab === "basic" ? "Basic" : "Advanced"}
              </button>
            );
          })}
        </div>

        <form className="fw-add-provider-form" onSubmit={handleSubmit} noValidate>
          {activeTab === "basic" && (
            <div
              id="add-provider-panel-basic"
              role="tabpanel"
              aria-labelledby="add-provider-tab-basic"
              className="fw-add-provider-panel"
            >
              <label className="fw-add-provider-field">
                <span className="fw-add-provider-label">Provider Name</span>
                <input
                  type="text"
                  className="fw-add-provider-input"
                  value={draft.name}
                  placeholder="e.g. Local Ollama, Colab Qwen, OpenRouter"
                  onChange={(e) => {
                    setDraft((prev) => ({ ...prev, name: e.target.value }));
                    setParsedReport(null);
                    setFieldErrors((prev) => ({ ...prev, name: undefined }));
                  }}
                />
                {fieldErrors.name && (
                  <span className="fw-add-provider-error" role="alert">
                    {fieldErrors.name}
                  </span>
                )}
              </label>

              <label className="fw-add-provider-field">
                <span className="fw-add-provider-label">Category</span>
                <select
                  className="fw-add-provider-input"
                  value={draft.category}
                  onChange={(e) => handleCategoryChange(e.target.value as ProviderCategory)}
                >
                  {PROVIDER_CATEGORIES.map((cat) => (
                    <option key={cat} value={cat}>
                      {PROVIDER_CATEGORY_LABELS[cat]}
                    </option>
                  ))}
                </select>
                {fieldErrors.category && (
                  <span className="fw-add-provider-error" role="alert">
                    {fieldErrors.category}
                  </span>
                )}
              </label>

              <div className="fw-add-provider-actions-row">
                <button
                  type="button"
                  className="btn"
                  onClick={() => void handleCopyPrompt()}
                >
                  {copiedAction === "prompt" ? "Copied Discovery Prompt" : "Copy Discovery Prompt"}
                </button>
                <button
                  type="button"
                  className="btn"
                  onClick={() => void handleCopyScript()}
                >
                  {copiedAction === "script" ? "Copied Setup Script" : "Copy Setup Script"}
                </button>
              </div>
              {copyError && (
                <div className="fw-add-provider-error" role="alert">
                  {copyError}
                </div>
              )}

              <label className="fw-add-provider-field">
                <span className="fw-add-provider-label">
                  Paste Capability JSON <span className="muted small">(optional — v1 schema)</span>
                </span>
                <textarea
                  className="fw-add-provider-textarea mono"
                  rows={5}
                  value={draft.capabilityJson}
                  placeholder='{"schema_version":1,"provider":{...},"models":[...],...}'
                  onChange={(e) => {
                    setDraft((prev) => ({ ...prev, capabilityJson: e.target.value }));
                    setParsedReport(null);
                    setCapError(null);
                    setCapNotice(null);
                  }}
                />
              </label>
              <div className="fw-add-provider-actions-row">
                <button
                  type="button"
                  className="btn"
                  onClick={handleApplyCapabilityJson}
                  disabled={draft.capabilityJson.trim().length === 0}
                >
                  Apply Capability JSON
                </button>
              </div>
              {capError && (
                <div className="fw-add-provider-error" role="alert">
                  {capError}
                </div>
              )}
              {capNotice && (
                <div className="fw-add-provider-notice" role="status">
                  {capNotice}
                </div>
              )}
            </div>
          )}

          {activeTab === "advanced" && (
            <div
              id="add-provider-panel-advanced"
              role="tabpanel"
              aria-labelledby="add-provider-tab-advanced"
              className="fw-add-provider-panel"
            >
              <label className="fw-add-provider-field">
                <span className="fw-add-provider-label">Host(s) / Base URL</span>
                <input
                  type="text"
                  className="fw-add-provider-input mono"
                  value={draft.baseUrl}
                  placeholder="http://127.0.0.1:11434 or http://127.0.0.1:8096"
                  onChange={(e) => {
                    setDraft((prev) => ({ ...prev, baseUrl: e.target.value }));
                    setParsedReport(null);
                    setFieldErrors((prev) => ({ ...prev, baseUrl: undefined }));
                  }}
                />
                {fieldErrors.baseUrl && (
                  <span className="fw-add-provider-error" role="alert">
                    {fieldErrors.baseUrl}
                  </span>
                )}
              </label>

              <label className="fw-add-provider-field">
                <span className="fw-add-provider-label-row">
                  <span className="fw-add-provider-label">API Key or Env Var</span>
                  <span className="chip">{authBadgeText}</span>
                </span>
                <input
                  type="password"
                  className="fw-add-provider-input mono"
                  autoComplete="off"
                  spellCheck={false}
                  value={draft.apiKeyOrEnv}
                  placeholder="OPENAI_API_KEY or masked key"
                  onChange={(e) => {
                    setDraft((prev) => ({ ...prev, apiKeyOrEnv: e.target.value }));
                    setFieldErrors((prev) => ({ ...prev, apiKeyOrEnv: undefined }));
                  }}
                />
                {fieldErrors.apiKeyOrEnv && (
                  <span className="fw-add-provider-error" role="alert">
                    {fieldErrors.apiKeyOrEnv}
                  </span>
                )}
              </label>

              <label className="fw-add-provider-field">
                <span className="fw-add-provider-label">Default Model</span>
                <input
                  type="text"
                  className="fw-add-provider-input mono"
                  value={draft.defaultModel}
                  placeholder="e.g. qwen3.5-27b, claude-sonnet-4-6"
                  onChange={(e) => {
                    setDraft((prev) => ({ ...prev, defaultModel: e.target.value }));
                    setParsedReport(null);
                    setFieldErrors((prev) => ({ ...prev, defaultModel: undefined }));
                  }}
                />
                {fieldErrors.defaultModel && (
                  <span className="fw-add-provider-error" role="alert">
                    {fieldErrors.defaultModel}
                  </span>
                )}
              </label>

              <label className="fw-add-provider-field">
                <span className="fw-add-provider-label">
                  Max Concurrent Slots ({MIN_CONCURRENT_SLOTS}..={MAX_CONCURRENT_SLOTS})
                </span>
                <input
                  type="number"
                  className="fw-add-provider-input mono"
                  min={MIN_CONCURRENT_SLOTS}
                  max={MAX_CONCURRENT_SLOTS}
                  step={1}
                  value={draft.maxConcurrentSlots}
                  onChange={(e) => {
                    setSlotsTouched(true);
                    setDraft((prev) => ({ ...prev, maxConcurrentSlots: Number(e.target.value) }));
                    setParsedReport(null);
                    setFieldErrors((prev) => ({ ...prev, maxConcurrentSlots: undefined }));
                  }}
                />
                {fieldErrors.maxConcurrentSlots && (
                  <span className="fw-add-provider-error" role="alert">
                    {fieldErrors.maxConcurrentSlots}
                  </span>
                )}
              </label>

              <label className="fw-add-provider-field">
                <span className="fw-add-provider-label">Health Endpoint</span>
                <input
                  type="text"
                  className="fw-add-provider-input mono"
                  value={draft.healthEndpoint}
                  placeholder="/health"
                  onChange={(e) => {
                    setDraft((prev) => ({ ...prev, healthEndpoint: e.target.value }));
                    setParsedReport(null);
                    setFieldErrors((prev) => ({ ...prev, healthEndpoint: undefined }));
                  }}
                />
                {fieldErrors.healthEndpoint && (
                  <span className="fw-add-provider-error" role="alert">
                    {fieldErrors.healthEndpoint}
                  </span>
                )}
              </label>
            </div>
          )}

          {saveError && (
            <div className="fw-add-provider-error" role="alert" data-testid="add-provider-save-error">
              {saveError}
            </div>
          )}

          <footer className="fw-add-provider-foot">
            <button type="button" className="btn" onClick={onClose}>
              Cancel
            </button>
            <button type="submit" className="btn primary fw-add-provider-save" disabled={saving}>
              {saving ? "Saving..." : "Save Provider"}
            </button>
          </footer>
        </form>
      </div>
    </div>
  );
}
