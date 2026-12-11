import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  buildGuardPreviewRequestKey,
  DEFAULT_COMMAND_REGEX_EXAMPLES,
  DEFAULT_PREVIEW_TIMEOUT_MS,
  evaluateGuardPreview,
  extractCommandRegexRule,
  formatMatchedRuleExplanation,
  HOST_EVALUATOR_UNCONNECTED_REASON,
} from "./guardPreview";
import type {
  CommandRegexSafetyRule,
  GuardPreviewEvaluator,
  GuardPreviewExample,
  GuardPreviewRequest,
  GuardPreviewState,
} from "./guardPreview";
import {
  generateDraft,
  normalizeAndValidateDraft,
  RULE_ENTITY_KINDS,
  RULE_KIND_BLURBS,
  RULE_KIND_LABELS,
  RULE_LIMITS,
  templateToRawJson,
  templatesForKind,
} from "./ruleBuilderModel";
import type {
  AiGenerateCallback,
  NormalizedRuleDraft,
  RuleDraftResult,
  RuleEntityKind,
  RuleTemplate,
} from "./ruleBuilderModel";
import "./ruleBuilder.css";

export interface RuleBuilderPanelViewProps {
  kind: RuleEntityKind;
  intent: string;
  rawText: string;
  busy: boolean;
  /** Result of normalizing `rawText`; null when there is nothing to validate yet. */
  validation: RuleDraftResult | null;
  /** Read-only guard decision preview for drafted `command_regex` safety rules. */
  guardPreview?: GuardPreviewState;
  notice: string | null;
  /** True when a live AI callback is wired; otherwise the button uses the offline matcher. */
  aiConnected: boolean;
  addedIds: readonly string[];
  onKindChange: (kind: RuleEntityKind) => void;
  onIntentChange: (value: string) => void;
  onRawChange: (value: string) => void;
  onGenerate: () => void;
  onPickTemplate: (template: RuleTemplate) => void;
  onApprove: () => void;
}

function ValidationBadge({ validation }: { validation: RuleDraftResult | null }) {
  if (!validation) {
    return (
      <span className="badge rb-badge rb-badge-idle" role="status" data-testid="rb-validation-badge" data-state="idle">
        Waiting for a draft
      </span>
    );
  }
  if (validation.ok) {
    return (
      <span className="badge rb-badge rb-badge-ok" role="status" data-testid="rb-validation-badge" data-state="valid">
        Valid · normalized{validation.warnings.length > 0 ? ` · ${validation.warnings.length} warning${validation.warnings.length === 1 ? "" : "s"}` : ""}
      </span>
    );
  }
  return (
    <span className="badge rb-badge rb-badge-bad" role="status" data-testid="rb-validation-badge" data-state="invalid">
      Invalid · {validation.errors.length} error{validation.errors.length === 1 ? "" : "s"}
    </span>
  );
}

function NormalizedPreview({ validation }: { validation: RuleDraftResult | null }) {
  if (!validation) {
    return <p className="muted small" data-testid="rb-preview-empty">Generate with AI, pick a template, or paste JSON to see the normalized draft.</p>;
  }
  if (!validation.ok) {
    return (
      <ul className="rb-issues rb-errors" data-testid="rb-errors">
        {validation.errors.map((e, i) => (
          <li key={i}>{e}</li>
        ))}
      </ul>
    );
  }
  const entries = Object.entries(validation.normalized);
  return (
    <>
      <dl className="rb-fields" data-testid="rb-fields">
        {entries.map(([key, value]) => (
          <div className="rb-field" key={key}>
            <dt>{key}</dt>
            <dd>{String(value) === "" ? <span className="muted">(empty)</span> : String(value)}</dd>
          </div>
        ))}
      </dl>
      <pre className="rb-json" data-testid="rb-json" tabIndex={0} aria-label="Normalized JSON">
        {JSON.stringify(validation.normalized, null, 2)}
      </pre>
      {validation.warnings.length > 0 ? (
        <ul className="rb-issues rb-warnings" data-testid="rb-warnings">
          {validation.warnings.map((w, i) => (
            <li key={i}>{w}</li>
          ))}
        </ul>
      ) : null}
    </>
  );
}

function GuardDecisionPreview({ preview }: { preview?: GuardPreviewState }) {
  if (!preview || preview.status === "idle") return null;

  let badgeLabel: string;
  let badgeClass = "rb-badge-idle";
  if (preview.status === "loading") {
    badgeLabel = "Evaluating…";
  } else if (preview.status === "unsupported") {
    badgeLabel = "Unsupported matcher";
  } else if (preview.status === "unavailable") {
    badgeLabel = "Preview unavailable";
    badgeClass = "rb-badge-bad";
  } else if (preview.changedCount > 0) {
    badgeLabel = `${preview.changedCount} decision change${preview.changedCount === 1 ? "" : "s"}`;
    badgeClass = "rb-badge-changed";
  } else {
    badgeLabel = "No decision changes";
    badgeClass = "rb-badge-ok";
  }

  return (
    <div className="rb-guard-preview" data-testid="rb-guard-preview" data-state={preview.status}>
      <div className="rb-preview-head">
        <h4 className="rb-guard-heading">Guard decision preview (read-only)</h4>
        <span className={`badge rb-badge ${badgeClass}`} role="status" data-testid="rb-guard-preview-badge" data-state={preview.status}>
          {badgeLabel}
        </span>
      </div>
      {preview.status === "loading" ? (
        <p className="muted small" role="status" data-testid="rb-guard-preview-loading">
          Evaluating synthetic examples against current and draft policy…
        </p>
      ) : null}
      {preview.status === "unsupported" ? (
        <p className="muted small" role="status" data-testid="rb-guard-preview-unsupported">
          {preview.reason}
        </p>
      ) : null}
      {preview.status === "unavailable" ? (
        <p className="rb-guard-unavailable small" role="status" data-testid="rb-guard-preview-unavailable">
          {preview.reason.endsWith(".") ? preview.reason : `${preview.reason}.`} No allow or block decisions are assumed.
        </p>
      ) : null}
      {preview.status === "ready" ? (
        <>
          <p className="muted small">
            Read-only replay against synthetic examples. No policy changes are written and no tools are executed.
          </p>
          <ul className="rb-guard-list" data-testid="rb-guard-preview-list">
            {preview.results.map((r) => (
              <li
                key={r.exampleId}
                className={`rb-guard-row${r.changed ? " rb-guard-row-changed" : ""}`}
                data-testid={`rb-guard-row-${r.exampleId}`}
                data-changed={r.changed ? "true" : "false"}
                data-current={r.currentDecision}
                data-draft={r.draftDecision}
              >
                <div className="rb-guard-row-head">
                  <span className="rb-guard-label">{r.label}</span>
                  <span className={`badge rb-badge ${r.changed ? "rb-badge-changed" : "rb-badge-idle"}`}>
                    {r.changed ? `Changed: ${r.currentDecision} → ${r.draftDecision}` : `Unchanged: ${r.draftDecision}`}
                  </span>
                </div>
                <code className="rb-guard-cmd rb-mono">
                  {r.tool}: {r.command}
                </code>
                <span className="rb-guard-rule muted small" data-testid={`rb-guard-rule-${r.exampleId}`}>
                  {formatMatchedRuleExplanation(r)}
                </span>
              </li>
            ))}
          </ul>
        </>
      ) : null}
    </div>
  );
}

export function RuleBuilderPanelView({
  kind,
  intent,
  rawText,
  busy,
  validation,
  guardPreview,
  notice,
  aiConnected,
  addedIds,
  onKindChange,
  onIntentChange,
  onRawChange,
  onGenerate,
  onPickTemplate,
  onApprove,
}: RuleBuilderPanelViewProps) {
  const templates = templatesForKind(kind);
  const canApprove = validation?.ok === true && !busy;
  return (
    <section className="rb-panel" data-testid="rule-builder-panel" aria-labelledby="rb-heading">
      <header className="rb-head">
        <h2 id="rb-heading">Rule, Hook &amp; Fleet Policy Builder</h2>
        <p className="muted small">
          Describe what you want, let AI draft it, and review the normalized result. Nothing is added until you approve it.
        </p>
      </header>

      <div className="rb-tabs" role="tablist" aria-label="What to create" data-testid="rb-tabs">
        {RULE_ENTITY_KINDS.map((k) => (
          <button
            key={k}
            type="button"
            role="tab"
            id={`rb-tab-${k}`}
            aria-selected={k === kind}
            aria-controls="rb-tabpanel"
            className={`rb-tab${k === kind ? " rb-tab-active" : ""}`}
            data-testid={`rb-tab-${k}`}
            onClick={() => onKindChange(k)}
          >
            {RULE_KIND_LABELS[k]}
          </button>
        ))}
      </div>

      <div id="rb-tabpanel" role="tabpanel" aria-labelledby={`rb-tab-${kind}`} className="rb-body">
        <p className="muted small" data-testid="rb-kind-blurb">{RULE_KIND_BLURBS[kind]}</p>

        <article className="card rb-card" aria-labelledby="rb-ai-heading">
          <h3 id="rb-ai-heading">Use AI to Create</h3>
          <label className="rb-label" htmlFor="rb-intent">What should this {RULE_KIND_LABELS[kind].toLowerCase()} do?</label>
          <textarea
            id="rb-intent"
            className="rb-textarea"
            data-testid="rb-intent"
            rows={3}
            maxLength={RULE_LIMITS.maxIntentChars}
            value={intent}
            placeholder="e.g. Never let any agent force-push to main"
            onChange={(e) => onIntentChange(e.target.value)}
          />
          <div className="rb-actions">
            <button
              type="button"
              className="btn primary rb-generate"
              data-testid="rb-generate"
              disabled={busy || intent.trim() === ""}
              onClick={onGenerate}
            >
              {busy ? "Generating…" : "Use AI to Create"}
            </button>
            <span className="muted small" data-testid="rb-source-hint">
              {aiConnected ? "Drafts come from your connected AI provider." : "No AI provider connected: using the instant offline template matcher."}
            </span>
          </div>
          {notice ? <p className="rb-notice small" role="status" data-testid="rb-notice">{notice}</p> : null}
        </article>

        <article className="card rb-card" aria-labelledby="rb-templates-heading">
          <h3 id="rb-templates-heading">Starter templates</h3>
          <div className="rb-templates" data-testid="rb-templates">
            {templates.map((t) => (
              <button
                key={t.id}
                type="button"
                className="btn rb-template"
                data-testid={`rb-template-${t.id}`}
                title={t.description}
                onClick={() => onPickTemplate(t)}
              >
                {t.label}
              </button>
            ))}
          </div>
        </article>

        <article className="card rb-card" aria-labelledby="rb-draft-heading">
          <h3 id="rb-draft-heading">Draft (editable)</h3>
          <label className="rb-label" htmlFor="rb-raw">JSON draft</label>
          <textarea
            id="rb-raw"
            className="rb-textarea rb-mono"
            data-testid="rb-raw"
            rows={8}
            spellCheck={false}
            maxLength={RULE_LIMITS.maxInputChars}
            value={rawText}
            placeholder="Paste or edit a JSON draft; fenced markdown is fine."
            onChange={(e) => onRawChange(e.target.value)}
          />
        </article>

        <article className="card rb-card" aria-labelledby="rb-preview-heading" data-testid="rb-preview">
          <div className="rb-preview-head">
            <h3 id="rb-preview-heading">Normalized preview</h3>
            <ValidationBadge validation={validation} />
          </div>
          <NormalizedPreview validation={validation} />
          <GuardDecisionPreview preview={guardPreview} />
          <div className="rb-actions">
            <button
              type="button"
              className="btn primary rb-approve"
              data-testid="rb-approve"
              disabled={!canApprove}
              onClick={onApprove}
            >
              Approve &amp; Add
            </button>
            {addedIds.length > 0 ? (
              <span className="muted small" data-testid="rb-added" role="status">
                Added this session: {addedIds.join(", ")}
              </span>
            ) : null}
          </div>
        </article>
      </div>
    </section>
  );
}

export interface RuleBuilderPanelProps {
  initialKind?: RuleEntityKind;
  /** Optional starting draft (e.g. restored from a template). */
  initialRaw?: string;
  /** Wire any AI provider here; without it the instant offline template matcher is used. */
  onGenerateWithAi?: AiGenerateCallback;
  /** Receives only the normalized, validated draft; never the raw text. */
  onApprove?: (draft: NormalizedRuleDraft) => void | Promise<void>;
  /** Current active `command_regex` safety rules used for read-only preview comparison. */
  currentSafetyRules?: readonly CommandRegexSafetyRule[];
  /** Synthetic replay examples evaluated by the read-only guard preview. */
  previewExamples?: readonly GuardPreviewExample[];
  /** Read-only host evaluator adapter; when omitted, preview renders "Preview unavailable". */
  guardPreviewEvaluator?: GuardPreviewEvaluator;
  /** Optional bounded timeout (ms) for host guard preview evaluation. */
  guardPreviewTimeoutMs?: number;
}

const EMPTY_SAFETY_RULES: readonly CommandRegexSafetyRule[] = [];

interface TaggedGuardPreview {
  readonly epoch: number;
  readonly key: string;
  readonly evaluator: GuardPreviewEvaluator;
  readonly state: GuardPreviewState;
}

export function RuleBuilderPanel({
  initialKind = "safety_rule",
  initialRaw = "",
  onGenerateWithAi,
  onApprove,
  currentSafetyRules = EMPTY_SAFETY_RULES,
  previewExamples = DEFAULT_COMMAND_REGEX_EXAMPLES,
  guardPreviewEvaluator,
  guardPreviewTimeoutMs = DEFAULT_PREVIEW_TIMEOUT_MS,
}: RuleBuilderPanelProps) {
  const [kind, setKind] = useState<RuleEntityKind>(initialKind);
  const [intent, setIntent] = useState("");
  const [rawText, setRawText] = useState(initialRaw);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [addedIds, setAddedIds] = useState<string[]>([]);
  const [taggedGuardPreview, setTaggedGuardPreview] = useState<TaggedGuardPreview | null>(null);
  const requestId = useRef(0);
  const previewRequestId = useRef(0);
  const lastPreviewKeyRef = useRef<string | null>(null);
  const previewEpochRef = useRef(0);

  const validation = useMemo<RuleDraftResult | null>(
    () => (rawText.trim() === "" ? null : normalizeAndValidateDraft(kind, rawText)),
    [kind, rawText],
  );

  const previewRequest = useMemo<GuardPreviewRequest | "unsupported" | null>(() => {
    if (!validation || !validation.ok || validation.normalized.kind !== "safety_rule") {
      return null;
    }
    const draftRule = extractCommandRegexRule(validation.normalized);
    if (!draftRule) return "unsupported";
    return {
      matcherType: "command_regex",
      currentPolicy: currentSafetyRules,
      draftRule,
      examples: previewExamples,
    };
  }, [validation, currentSafetyRules, previewExamples]);

  const previewRequestKey = useMemo<string | null>(() => {
    if (previewRequest === null || previewRequest === "unsupported") return null;
    return buildGuardPreviewRequestKey(previewRequest);
  }, [previewRequest]);

  if (lastPreviewKeyRef.current !== previewRequestKey) {
    lastPreviewKeyRef.current = previewRequestKey;
    previewEpochRef.current += 1;
  }
  const currentPreviewEpoch = previewEpochRef.current;

  const latestPreviewRequest = useRef<GuardPreviewRequest | null>(null);
  latestPreviewRequest.current =
    previewRequest !== null && previewRequest !== "unsupported" ? previewRequest : null;

  useEffect(() => {
    const req = latestPreviewRequest.current;
    if (!guardPreviewEvaluator || req === null || previewRequestKey === null) {
      setTaggedGuardPreview(null);
      return;
    }
    const id = (previewRequestId.current += 1);
    const epoch = currentPreviewEpoch;
    const controller = new AbortController();
    void evaluateGuardPreview(req, guardPreviewEvaluator, {
      timeoutMs: guardPreviewTimeoutMs,
      signal: controller.signal,
    }).then((state) => {
      if (!controller.signal.aborted && id === previewRequestId.current) {
        setTaggedGuardPreview({
          epoch,
          key: previewRequestKey,
          evaluator: guardPreviewEvaluator,
          state,
        });
      }
    });
    return () => {
      previewRequestId.current += 1;
      controller.abort();
    };
  }, [previewRequestKey, currentPreviewEpoch, guardPreviewEvaluator, guardPreviewTimeoutMs]);

  const guardPreview: GuardPreviewState = useMemo(() => {
    if (previewRequest === null) return { status: "idle" };
    if (previewRequest === "unsupported") {
      return {
        status: "unsupported",
        reason: 'Guard decision preview currently supports "command_regex" safety rules only.',
      };
    }
    if (!guardPreviewEvaluator) {
      return {
        status: "unavailable",
        reason: HOST_EVALUATOR_UNCONNECTED_REASON,
      };
    }
    if (
      taggedGuardPreview !== null &&
      taggedGuardPreview.epoch === currentPreviewEpoch &&
      taggedGuardPreview.key === previewRequestKey &&
      taggedGuardPreview.evaluator === guardPreviewEvaluator
    ) {
      return taggedGuardPreview.state;
    }
    return { status: "loading" };
  }, [previewRequest, previewRequestKey, currentPreviewEpoch, guardPreviewEvaluator, taggedGuardPreview]);

  const handleKindChange = useCallback((next: RuleEntityKind) => {
    requestId.current += 1; // drop any in-flight generation for the old kind
    setKind(next);
    setRawText("");
    setNotice(null);
    setBusy(false);
  }, []);

  const handleGenerate = useCallback(async () => {
    const id = (requestId.current += 1);
    setBusy(true);
    setNotice(null);
    const result = await generateDraft(kind, intent, onGenerateWithAi);
    if (id !== requestId.current) return;
    if (result.raw !== "") setRawText(result.raw);
    setNotice(result.notice ?? null);
    setBusy(false);
  }, [kind, intent, onGenerateWithAi]);

  const handlePickTemplate = useCallback((template: RuleTemplate) => {
    requestId.current += 1;
    setRawText(templateToRawJson(template));
    setNotice(`Loaded template: ${template.label}.`);
    setBusy(false);
  }, []);

  const approving = useRef(false);
  const handleApprove = useCallback(async () => {
    if (!validation || !validation.ok || approving.current) return;
    const draft = validation.normalized;
    approving.current = true;
    try {
      await onApprove?.(draft);
      setAddedIds((ids) => (ids.includes(String(draft.id)) ? ids : [...ids, String(draft.id)]));
      setNotice(`Added ${String(draft.id)}.`);
    } catch {
      // Static notice only: a rejection may carry provider output or credentials.
      setNotice(`Could not add ${String(draft.id)}.`);
    } finally {
      approving.current = false;
    }
  }, [validation, onApprove]);

  return (
    <RuleBuilderPanelView
      kind={kind}
      intent={intent}
      rawText={rawText}
      busy={busy}
      validation={validation}
      guardPreview={guardPreview}
      notice={notice}
      aiConnected={onGenerateWithAi !== undefined}
      addedIds={addedIds}
      onKindChange={handleKindChange}
      onIntentChange={setIntent}
      onRawChange={(value) => {
        setRawText(value);
        setNotice(null);
      }}
      onGenerate={() => void handleGenerate()}
      onPickTemplate={handlePickTemplate}
      onApprove={() => void handleApprove()}
    />
  );
}
