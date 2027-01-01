// Friends-Cohort "Send feedback / report a bug" modal.
//
// Shows the EXACT redacted Markdown or JSON bundle before anything leaves the panel, and offers only two
// local actions: copy to clipboard, or save as a file on this device. There is no network code here and
// nothing is uploaded; the user decides where (if anywhere) the text goes. If redaction verification fails
// the preview is replaced by an error and copy/save stay disabled (fail closed).
import { useEffect, useMemo, useRef, useState, type ChangeEvent, type Ref, type RefObject } from "react";
import {
  focusModalOnOpen, handleModalKeyDown, restoreModalFocus,
  type FocusableElementLike,
} from "../../modalFocus";
import {
  COHORT_BUNDLE_LIMITS, tryBuildCohortBundle, verifyExportText,
  type CohortBundle, type CohortBundleResult, type CohortReportKind,
} from "./cohortBundle";
import "./cohort-feedback.css";

export type CohortBundleFormat = "markdown" | "json";

export const COHORT_FORMATS: readonly { id: CohortBundleFormat; label: string }[] = [
  { id: "markdown", label: "Markdown" },
  { id: "json", label: "JSON" },
];
export const COHORT_KINDS: readonly { id: CohortReportKind; label: string }[] = [
  { id: "feedback", label: "Feedback" },
  { id: "bug", label: "Bug report" },
];

export interface ClipboardLike {
  writeText(text: string): Promise<void>;
}
/** Saves `content` as a local file. Must not touch the network. */
export type CohortDownloadFn = (fileName: string, mimeType: string, content: string) => void;

export type CohortStatusTone = "ok" | "error";
export interface CohortStatus {
  tone: CohortStatusTone;
  message: string;
}

export function bundleText(bundle: CohortBundle, format: CohortBundleFormat): string {
  return format === "json" ? bundle.json : bundle.markdown;
}
export function bundleFileName(bundle: CohortBundle, format: CohortBundleFormat): string {
  return format === "json" ? bundle.jsonFileName : bundle.markdownFileName;
}
export function bundleMimeType(format: CohortBundleFormat): string {
  return format === "json" ? "application/json" : "text/markdown";
}

/** Last gate before text leaves the preview: refuse anything the verifier would still flag. */
function isSafeToExport(text: string): boolean {
  return text.length > 0 && verifyExportText(text).length === 0;
}

export async function copyBundleToClipboard(
  text: string,
  clipboard: ClipboardLike | null | undefined,
): Promise<CohortStatus> {
  if (!isSafeToExport(text)) {
    return { tone: "error", message: "Nothing was copied: the report did not pass the privacy check." };
  }
  try {
    if (!clipboard) throw new Error("clipboard_unavailable");
    await clipboard.writeText(text);
    return { tone: "ok", message: "Copied the previewed report to your clipboard." };
  } catch {
    return { tone: "error", message: "Could not copy. Select the preview text and copy it manually, or save it as a file." };
  }
}

export function saveBundleToFile(
  fileName: string,
  mimeType: string,
  text: string,
  download: CohortDownloadFn,
): CohortStatus {
  if (!isSafeToExport(text)) {
    return { tone: "error", message: "Nothing was saved: the report did not pass the privacy check." };
  }
  try {
    download(fileName, mimeType, text);
    return { tone: "ok", message: `Saved ${fileName} using your browser's download.` };
  } catch {
    return { tone: "error", message: "Could not save the file. Copy the preview text instead." };
  }
}

/** Default local save: an in-memory Blob + object URL + anchor click. No network. */
export const downloadTextFile: CohortDownloadFn = (fileName, mimeType, content) => {
  if (typeof document === "undefined" || typeof URL === "undefined" || typeof Blob === "undefined") {
    throw new Error("download_unavailable");
  }
  const url = URL.createObjectURL(new Blob([content], { type: `${mimeType};charset=utf-8` }));
  try {
    const a = document.createElement("a");
    a.href = url;
    a.download = fileName;
    a.rel = "noopener";
    document.body.appendChild(a);
    a.click();
    a.remove();
  } finally {
    URL.revokeObjectURL(url);
  }
};

export const COHORT_SNAPSHOT_LIMITS = {
  maxNodes: 4_000,
  maxTotalChars: 250_000,
  maxExtraTerms: 256,
  maxExtraTermsChars: 16_384,
} as const;

export interface DiagnosticsSnapshot {
  appState?: Record<string, unknown>;
  extraSensitiveTerms?: readonly string[];
  capturedAt: string;
  captureFailed?: boolean;
}

interface SnapshotBudget {
  nodes: number;
  chars: number;
}

function consumeNode(budget: SnapshotBudget): void {
  budget.nodes += 1;
  if (budget.nodes > COHORT_SNAPSHOT_LIMITS.maxNodes) {
    throw new Error("snapshot_node_budget_exceeded");
  }
}

function consumeChars(budget: SnapshotBudget, count: number): void {
  budget.chars += count;
  if (budget.chars > COHORT_SNAPSHOT_LIMITS.maxTotalChars) {
    throw new Error("snapshot_char_budget_exceeded");
  }
}

// Lower bound on log10(16) = 1.2041199826559248..., rounded down so in-budget bigints never
// false-positive while oversized values fail closed in O(bits) before base-10 conversion.
const MIN_DECIMAL_DIGITS_PER_HEX = 1.20411998;

function consumeBigIntChars(budget: SnapshotBudget, value: bigint): void {
  const abs = value < 0n ? -value : value;
  const signChars = value < 0n ? 1 : 0;
  const hexLen = abs.toString(16).length;
  const minChars = signChars + Math.floor((hexLen - 1) * MIN_DECIMAL_DIGITS_PER_HEX) + 1;
  if (budget.chars + minChars > COHORT_SNAPSHOT_LIMITS.maxTotalChars) {
    throw new Error("snapshot_char_budget_exceeded");
  }
  consumeChars(budget, String(value).length);
}

function isPlainObject(v: unknown): v is Record<string, unknown> {
  if (v === null || typeof v !== "object" || Array.isArray(v)) return false;
  const proto = Object.getPrototypeOf(v);
  return proto === Object.prototype || proto === null;
}

function cloneBoundedValue(
  value: unknown,
  depth: number,
  ancestors: Set<object>,
  budget: SnapshotBudget,
): unknown {
  consumeNode(budget);
  if (value === null || typeof value === "boolean" || typeof value === "number") {
    return value;
  }
  if (typeof value === "bigint") {
    consumeBigIntChars(budget, value);
    return value;
  }
  if (typeof value === "string") {
    // Do not truncate raw strings before cohortBundle learns identities from them; enforce the overall
    // character budget instead so oversized inputs fail closed without dropping trailing identity terms.
    consumeChars(budget, value.length);
    return value;
  }
  if (typeof value === "undefined" || typeof value === "function" || typeof value === "symbol") {
    return undefined;
  }
  if (value instanceof Date) return new Date(value.getTime());
  if (value instanceof Error) {
    const name = String(value.name);
    const message = String(value.message);
    consumeChars(budget, name.length + message.length);
    const copy = new Error(message);
    copy.name = name;
    return copy;
  }
  if (typeof value !== "object") return undefined;
  // Track only active recursion ancestors (not a global WeakMap cache) so a shared non-cyclic
  // object first seen past maxDepth is never reused as a depth-clipped clone at a shallower path.
  if (ancestors.has(value)) return "[circular]";
  if (depth >= COHORT_BUNDLE_LIMITS.maxDepth) return {};
  ancestors.add(value);
  try {
    if (Array.isArray(value)) {
      const out: unknown[] = [];
      const limit = Math.min(value.length, COHORT_BUNDLE_LIMITS.maxArrayItems + 1);
      for (let i = 0; i < limit; i++) {
        out.push(cloneBoundedValue(value[i], depth + 1, ancestors, budget));
      }
      return out;
    }
    const out = Object.create(null) as Record<string, unknown>;
    const record = value as Record<string, unknown>;
    const keyLimit = COHORT_BUNDLE_LIMITS.maxObjectKeys + 1;
    let keyCount = 0;
    for (const k in record) {
      if (!Object.prototype.hasOwnProperty.call(record, k)) continue;
      if (keyCount >= keyLimit) break;
      keyCount += 1;
      consumeChars(budget, k.length);
      const cloned = cloneBoundedValue(record[k], depth + 1, ancestors, budget);
      if (cloned !== undefined) {
        Object.defineProperty(out, k, {
          value: cloned,
          enumerable: true,
          writable: true,
          configurable: true,
        });
      }
    }
    return out;
  } finally {
    ancestors.delete(value);
  }
}

function snapshotAppState(
  appState: Record<string, unknown> | undefined,
  budget: SnapshotBudget,
): Record<string, unknown> | undefined {
  if (appState === undefined) return undefined;
  if (!isPlainObject(appState)) throw new Error("invalid_app_state");
  return cloneBoundedValue(appState, 0, new Set(), budget) as Record<string, unknown>;
}

function snapshotExtraTerms(
  extraSensitiveTerms: readonly string[] | undefined,
  budget: SnapshotBudget,
): readonly string[] | undefined {
  if (extraSensitiveTerms === undefined) return undefined;
  if (!Array.isArray(extraSensitiveTerms)) throw new Error("invalid_extra_terms");
  if (extraSensitiveTerms.length > COHORT_SNAPSHOT_LIMITS.maxExtraTerms) {
    throw new Error("snapshot_extra_terms_budget_exceeded");
  }
  const out: string[] = [];
  let extraChars = 0;
  for (let i = 0; i < extraSensitiveTerms.length; i++) {
    const term = extraSensitiveTerms[i];
    if (typeof term !== "string") throw new Error("invalid_extra_terms");
    consumeNode(budget);
    extraChars += term.length;
    if (extraChars > COHORT_SNAPSHOT_LIMITS.maxExtraTermsChars) {
      throw new Error("snapshot_extra_terms_char_budget_exceeded");
    }
    consumeChars(budget, term.length);
    out.push(term);
  }
  return out;
}

function normalizeCapturedAt(now?: () => string): string {
  try {
    const raw = now ? now() : new Date().toISOString();
    const d = new Date(raw);
    return Number.isNaN(d.getTime()) ? new Date().toISOString() : d.toISOString();
  } catch {
    return new Date().toISOString();
  }
}

function captureDiagnosticsSnapshot(
  appState: Record<string, unknown> | undefined,
  extraSensitiveTerms: readonly string[] | undefined,
  now?: () => string,
): DiagnosticsSnapshot {
  const capturedAt = normalizeCapturedAt(now);
  try {
    const budget: SnapshotBudget = { nodes: 0, chars: 0 };
    return {
      appState: snapshotAppState(appState, budget),
      extraSensitiveTerms: snapshotExtraTerms(extraSensitiveTerms, budget),
      capturedAt,
    };
  } catch {
    return { capturedAt, captureFailed: true };
  }
}

// ---------------------------------------------------------------------------------------------
// View (pure: no hooks, so it renders statically and its handlers can be exercised directly)
// ---------------------------------------------------------------------------------------------

export interface CohortFeedbackModalViewProps {
  result: CohortBundleResult;
  kind: CohortReportKind;
  title: string;
  notes: string;
  format: CohortBundleFormat;
  capturedAt: string;
  status: CohortStatus | null;
  onKindChange: (kind: CohortReportKind) => void;
  onTitleChange: (title: string) => void;
  onNotesChange: (notes: string) => void;
  onFormatChange: (format: CohortBundleFormat) => void;
  onRefreshDiagnostics: () => void;
  onCopy: () => void;
  onSave: () => void;
  onClose: () => void;
  modalRef?: Ref<HTMLDivElement>;
}

export function CohortFeedbackModalView(props: CohortFeedbackModalViewProps) {
  const { result, kind, title, notes, format, capturedAt, status } = props;
  const previewText = result.ok ? bundleText(result.bundle, format) : "";
  const exportViolations = result.ok ? verifyExportText(previewText) : [];
  const isClean = result.ok && previewText.length > 0 && exportViolations.length === 0;
  const blockedCategories = result.ok ? exportViolations : result.error.categories;
  const redactionTotal = isClean ? result.bundle.redactions.total : 0;

  return (
    <div className="onboarding-backdrop" role="dialog" aria-modal="true" aria-labelledby="cf-title" aria-describedby="cf-sub">
      <div className="onboarding-modal cf-modal" ref={props.modalRef} tabIndex={-1}>
        <div className="onboarding-head">
          <div className="onboarding-head-top">
            <span className="chip ok">Local only</span>
            <button type="button" className="btn" aria-label="Close feedback" onClick={props.onClose}>
              Close
            </button>
          </div>
          <h2 id="cf-title" className="onboarding-title">Send feedback or report a bug</h2>
          <p id="cf-sub" className="onboarding-sub">
            This report is built on your device and redacted before you see it. Nothing is uploaded; you choose whether to copy or save it and where to share it.
          </p>
        </div>

        <div className="onboarding-body cf-body">
          <div className="cf-row" role="radiogroup" aria-label="Report type">
            {COHORT_KINDS.map((k) => (
              <button
                key={k.id}
                type="button"
                role="radio"
                aria-checked={kind === k.id}
                className={`btn cf-choice${kind === k.id ? " is-selected" : ""}`}
                onClick={() => props.onKindChange(k.id)}
              >
                {k.label}
              </button>
            ))}
          </div>

          <label className="cf-field">
            <span className="cf-label">Title (optional)</span>
            <input
              type="text"
              className="cf-input"
              value={title}
              maxLength={200}
              aria-label="Report title"
              onChange={(e: ChangeEvent<HTMLInputElement>) => props.onTitleChange(e.target.value)}
            />
          </label>

          <label className="cf-field">
            <span className="cf-label">What happened, or what would you change?</span>
            <textarea
              className="cf-input cf-notes"
              value={notes}
              rows={5}
              aria-label="Report notes"
              onChange={(e: ChangeEvent<HTMLTextAreaElement>) => props.onNotesChange(e.target.value)}
            />
          </label>

          <div className="cf-row cf-row-between cf-snapshot-bar">
            <span className="cf-note" data-testid="cohort-captured-at">
              Diagnostics captured: <time dateTime={capturedAt}>{capturedAt}</time>
            </span>
            <button type="button" className="btn" onClick={props.onRefreshDiagnostics}>
              Refresh diagnostics
            </button>
          </div>

          <div className="cf-row cf-row-between">
            <span className="cf-label" id="cf-preview-label">Exact report preview</span>
            <div className="cf-row" role="radiogroup" aria-label="Report format">
              {COHORT_FORMATS.map((f) => (
                <button
                  key={f.id}
                  type="button"
                  role="radio"
                  aria-checked={format === f.id}
                  className={`btn cf-choice${format === f.id ? " is-selected" : ""}`}
                  onClick={() => props.onFormatChange(f.id)}
                >
                  {f.label}
                </button>
              ))}
            </div>
          </div>

          {isClean ? (
            <>
              <pre className="cf-preview" tabIndex={0} aria-labelledby="cf-preview-label" data-testid="cohort-preview">
                {previewText}
              </pre>
              <p className="cf-note">
                {redactionTotal > 0
                  ? `${redactionTotal} item${redactionTotal === 1 ? "" : "s"} redacted (secrets, file paths, emails, internal hostnames). What you see is exactly what is copied or saved.`
                  : "No sensitive items were found. What you see is exactly what is copied or saved."}
              </p>
            </>
          ) : (
            <div className="cf-error" role="alert">
              <strong>Report blocked.</strong> The privacy check could not confirm this report is clean
              {blockedCategories.length > 0 ? ` (${blockedCategories.join(", ")})` : ""}. Edit your notes and try again; nothing can be copied or saved until it passes.
            </div>
          )}

          <div className="cf-status" role="status" aria-live="polite">
            {status ? <span className={status.tone === "ok" ? "cf-status-ok" : "cf-status-err"}>{status.message}</span> : null}
          </div>
        </div>

        <div className="onboarding-foot">
          <span className="cf-note">Stays on this device until you share it.</span>
          <div className="onboarding-foot-right">
            <button type="button" className="btn" disabled={!isClean} onClick={props.onSave}>
              Save as file
            </button>
            <button type="button" className="btn primary" disabled={!isClean} onClick={props.onCopy}>
              Copy to clipboard
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}

// ---------------------------------------------------------------------------------------------
// Container
// ---------------------------------------------------------------------------------------------

export interface CohortFeedbackModalProps {
  open: boolean;
  onClose: () => void;
  /** Sanitized app state to include (scrubbed again by the bundle builder). */
  appState?: Record<string, unknown>;
  extraSensitiveTerms?: readonly string[];
  initialKind?: CohortReportKind;
  /** Injectable for tests. */
  now?: () => string;
  clipboard?: ClipboardLike | null;
  download?: CohortDownloadFn;
  returnFocusRef?: RefObject<FocusableElementLike | null>;
}

const strictMountSnapshotCache = new WeakMap<CohortFeedbackModalProps, DiagnosticsSnapshot>();

export function useCohortFeedbackModal(props: CohortFeedbackModalProps): CohortFeedbackModalViewProps | null {
  const { open, onClose, appState, extraSensitiveTerms, initialKind = "feedback", now, clipboard, download, returnFocusRef } = props;
  const [kind, setKind] = useState<CohortReportKind>(initialKind);
  const [title, setTitle] = useState("");
  const [notes, setNotes] = useState("");
  const [format, setFormat] = useState<CohortBundleFormat>("markdown");
  const [status, setStatus] = useState<CohortStatus | null>(null);
  const openSnapshotRef = useRef<DiagnosticsSnapshot | null>(null);
  const getOrCaptureOpenSnapshot = (useMountCache: boolean): DiagnosticsSnapshot => {
    if (!openSnapshotRef.current) {
      const cached = useMountCache ? strictMountSnapshotCache.get(props) : undefined;
      if (cached) {
        openSnapshotRef.current = cached;
      } else {
        const captured = captureDiagnosticsSnapshot(appState, extraSensitiveTerms, now);
        openSnapshotRef.current = captured;
        if (useMountCache) strictMountSnapshotCache.set(props, captured);
      }
    }
    return openSnapshotRef.current;
  };

  const [wasOpen, setWasOpen] = useState(open);
  const [snapshot, setSnapshot] = useState<DiagnosticsSnapshot | null>(() =>
    open ? getOrCaptureOpenSnapshot(true) : null,
  );

  // Capture ONE bounded diagnostics snapshot per modal opening so live appState updates cannot
  // mutate the reviewed report while the modal stays open (and React Strict Mode does not double-capture).
  if (open !== wasOpen) {
    setWasOpen(open);
    if (open) {
      setSnapshot(getOrCaptureOpenSnapshot(false));
      setKind(initialKind);
      setTitle("");
      setNotes("");
      setFormat("markdown");
      setStatus(null);
    } else {
      openSnapshotRef.current = null;
      setSnapshot(null);
    }
  }

  // eslint-disable-next-line no-restricted-syntax -- clear the Strict Mode snapshot cache after commit.
  useEffect(() => {
    strictMountSnapshotCache.delete(props);
  }, [props]);

  const modalRef = useRef<HTMLDivElement>(null);
  const previousFocusRef = useRef<FocusableElementLike | null>(null);
  const wasOpenFocusRef = useRef(false);
  const closeRef = useRef(onClose);
  closeRef.current = onClose;

  const result = useMemo<CohortBundleResult>(() => {
    if (!open || !snapshot) {
      return { ok: false, error: { code: "invalid_input", message: "closed", categories: [] } };
    }
    if (snapshot.captureFailed) {
      return {
        ok: false,
        error: { code: "invalid_input", message: "Diagnostics snapshot could not be captured safely.", categories: [] },
      };
    }
    return tryBuildCohortBundle({
      kind,
      title,
      notes,
      appState: snapshot.appState,
      extraSensitiveTerms: snapshot.extraSensitiveTerms,
      generatedAt: snapshot.capturedAt,
    });
  }, [open, kind, title, notes, snapshot]);

  // eslint-disable-next-line no-restricted-syntax -- move focus into the dialog and restore it on close.
  useEffect(() => {
    if (open && !wasOpenFocusRef.current) {
      if (typeof document !== "undefined") {
        previousFocusRef.current = document.activeElement as FocusableElementLike | null;
      }
      focusModalOnOpen(modalRef.current);
    } else if (!open && wasOpenFocusRef.current) {
      restoreModalFocus(returnFocusRef?.current ?? null, previousFocusRef.current);
      previousFocusRef.current = null;
    }
    wasOpenFocusRef.current = open;
  }, [open, returnFocusRef]);

  // eslint-disable-next-line no-restricted-syntax -- document Escape and Tab listener while the dialog is open.
  useEffect(() => {
    if (!open || typeof document === "undefined") return undefined;
    const onKeyDown = (e: KeyboardEvent) => {
      handleModalKeyDown(e, modalRef.current, document.activeElement, () => closeRef.current());
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [open]);

  if (!open || !snapshot) return null;

  const text = result.ok ? bundleText(result.bundle, format) : "";
  const fileName = result.ok ? bundleFileName(result.bundle, format) : "";
  const systemClipboard = clipboard !== undefined ? clipboard : typeof navigator !== "undefined" ? navigator.clipboard : null;

  return {
    result,
    kind,
    title,
    notes,
    format,
    capturedAt: snapshot.capturedAt,
    status,
    modalRef,
    onKindChange: (k) => { setKind(k); setStatus(null); },
    onTitleChange: (v) => { setTitle(v); setStatus(null); },
    onNotesChange: (v) => { setNotes(v); setStatus(null); },
    onFormatChange: (f) => { setFormat(f); setStatus(null); },
    onRefreshDiagnostics: () => {
      const next = captureDiagnosticsSnapshot(appState, extraSensitiveTerms, now);
      openSnapshotRef.current = next;
      setSnapshot(next);
      setStatus(next.captureFailed ? null : { tone: "ok", message: "Refreshed diagnostics snapshot." });
    },
    onCopy: () => { void copyBundleToClipboard(text, systemClipboard).then(setStatus); },
    onSave: () => setStatus(saveBundleToFile(fileName, bundleMimeType(format), text, download ?? downloadTextFile)),
    onClose,
  };
}

export function CohortFeedbackModal(props: CohortFeedbackModalProps) {
  const viewProps = useCohortFeedbackModal(props);
  return viewProps ? <CohortFeedbackModalView {...viewProps} /> : null;
}
