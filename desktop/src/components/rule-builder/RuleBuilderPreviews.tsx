import { formatMatchedRuleExplanation } from "./guardPreview";
import type { GuardPreviewState } from "./guardPreview";
import type { RuleDraftResult } from "./ruleBuilderModel";

export function ValidationBadge({ validation }: { validation: RuleDraftResult | null }) {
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

export function NormalizedPreview({ validation }: { validation: RuleDraftResult | null }) {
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

export function GuardDecisionPreview({ preview }: { preview?: GuardPreviewState }) {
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
