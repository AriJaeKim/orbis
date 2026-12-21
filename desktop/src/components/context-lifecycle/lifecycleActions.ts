import type { ThreadLifecycleEvaluation } from "../../generated/v1-lifecycle";
import type { BookmarkRestoreBundle, ThreadBookmarkResponse, ThreadBookmarkSaveResponse } from "../../generated/v1-threads";
import type { OverridePatch, ThreadHealthResponse, ThreadProfileResponse } from "../../generated/v1-work";
import { decodeTrigger, encodeTrigger, runtimeBookmarkSha, splitList, validBookmarkResponse } from "./lifecycleClient";
import { BOOL_FIELDS, NUM_FIELDS, type EvalDraft, type ProfileDraft } from "./ContextLifecycleSections";

export const fmtPct = (v: number | null | undefined) => (v == null ? "—" : `${v}%`);
export const fmtCount = (v: number | null | undefined) => (v == null ? "—" : String(v));
const toTri = (v: boolean | null | undefined) => (v === true ? "true" : v === false ? "false" : "");
const fromTri = (v: string) => (v === "true" ? true : v === "false" ? false : null);

export function applyProfileToDraft(
  prev: ProfileDraft,
  profile: ThreadProfileResponse,
  dirtyFields: ReadonlySet<string>,
  preserveDirty: boolean,
): ProfileDraft {
  const ov = profile.overrides ?? {};
  const next: ProfileDraft = { ...prev };
  const keep = (name: string) => preserveDirty && dirtyFields.has(name);
  for (const [name] of BOOL_FIELDS) if (!keep(name)) next[name] = toTri(ov[name]);
  for (const [name] of NUM_FIELDS) if (!keep(name)) next[name] = ov[name] == null ? "" : String(ov[name]);
  if (!keep("auto_clear_trigger")) {
    const trig = decodeTrigger(ov.auto_clear_trigger);
    next.auto_clear_trigger = trig.mode;
    next.auto_clear_idle_minutes = trig.minutes;
  }
  if (!keep("custom_bookmark_md_path")) next.custom_bookmark_md_path = ov.custom_bookmark_md_path || "";
  return next;
}

export function buildDirtyOverrides(draft: ProfileDraft, dirtyFields: ReadonlySet<string>): OverridePatch {
  const overrides: OverridePatch = {};
  for (const [name] of BOOL_FIELDS) {
    if (dirtyFields.has(name)) overrides[name] = fromTri(draft[name]);
  }
  for (const [name] of NUM_FIELDS) {
    if (dirtyFields.has(name)) {
      const raw = draft[name].trim();
      overrides[name] = raw === "" ? null : Number(raw);
    }
  }
  if (dirtyFields.has("auto_clear_trigger")) {
    overrides.auto_clear_trigger = encodeTrigger(draft.auto_clear_trigger, draft.auto_clear_idle_minutes.trim());
  }
  if (dirtyFields.has("custom_bookmark_md_path")) {
    overrides.custom_bookmark_md_path = draft.custom_bookmark_md_path.trim() || null;
  }
  return overrides;
}

export function formatHealthSummary(health: ThreadHealthResponse, profile: ThreadProfileResponse | null): {
  summary: string;
  warnings: string;
  mlExcluded: boolean;
} {
  const rt = health.runtime ?? profile?.runtime;
  const warnings = Array.isArray(health.warnings) ? health.warnings : [];
  return {
    mlExcluded: profile?.bindings?.ml_claude_excluded === true,
    summary: [
      `Observed context: ${fmtPct(rt?.observed_context_pct)}`,
      `Compactions: ${fmtCount(rt?.prior_compactions)}`,
      `Clears: ${fmtCount(rt?.generation)}`,
      `Last clear blocked: ${rt?.last_clear_blocked_reason || "none"}`,
    ].join(" · "),
    warnings: `Warnings: ${warnings.length ? warnings.join(", ") : "none"}`,
  };
}

export function formatBookmarkView(
  data: ThreadBookmarkResponse | ThreadBookmarkSaveResponse,
  targetKey: string,
  defaultNeedsRestore: boolean,
): { sha: string; stale: boolean; info: string; preview: string } {
  const bm = data.bookmark ?? null;
  const sha = data.content_sha256 || bm?.content_sha256 || "";
  if (!bm) {
    return { sha: "", stale: true, info: `No bookmark saved for ${targetKey}.`, preview: "" };
  }
  const restoreState = "restore_state" in data ? data.restore_state : null;
  const needsRestore = restoreState ? Boolean(restoreState.needs_restore) : defaultNeedsRestore;
  const mdPath = ("markdown_path" in data ? data.markdown_path : null) || data.paths?.markdown_path || "";
  return {
    sha,
    stale: false,
    info: [
      `Generation ${fmtCount(bm.generation)}`,
      `SHA ${sha.slice(0, 12)}`,
      needsRestore ? "Needs restore" : "Restored/current",
      mdPath,
    ].filter(Boolean).join(" · "),
    preview: data.markdown_preview || bm.summary || "",
  };
}

export function formatEvaluationResult(res: ThreadLifecycleEvaluation): string {
  const cost = res.cost_comparison;
  const reasons = Array.isArray(res.reason_codes) && res.reason_codes.length ? res.reason_codes.join(", ") : "none";
  const costLine = [
    `compact=${fmtCount(cost?.compact_effective_tokens)}`,
    `clear_restore=${fmtCount(cost?.clear_restore_effective_tokens)}`,
    `savings=${fmtCount(cost?.estimated_savings_tokens)} (${fmtPct(cost?.estimated_savings_pct)})`,
  ].join(", ");
  return [
    `decision: ${res.decision}`,
    `trigger_hit: ${String(res.trigger_hit)}`,
    `next_armed: ${String(res.next_armed)}`,
    `rearm_tokens: ${fmtCount(res.rearm_tokens)}`,
    `hard_clear_tokens: ${fmtCount(res.hard_clear_tokens)}`,
    `reason_codes: ${reasons}`,
    `cost_comparison: ${costLine}`,
  ].join("\n");
}

export function buildEvaluationPayload(draft: EvalDraft) {
  return {
    provider: draft.provider.trim() || "codex",
    model: draft.model.trim() || "gpt-6.3-astra",
    context_window: Number(draft.contextWindow),
    current_tokens: Number(draft.currentTokens),
    cache_state: draft.cacheState || "unknown",
    cache_ttl_seconds: null,
    bookmark_unavailable: draft.bookmarkUnavailable,
    task_handoff_complete: draft.taskHandoffComplete,
  };
}

export function buildBookmarkPayload(summary: string, goals: string, nextStep: string) {
  return {
    source: "manual" as const,
    summary,
    active_goals: splitList(goals),
    next_step: nextStep.trim() || null,
  };
}

export function hasRuntimeBookmarkGone(sawRuntimeSha: boolean, obj: unknown): boolean {
  return Boolean(sawRuntimeSha && obj && typeof obj === "object" && "runtime" in obj && !runtimeBookmarkSha(obj));
}

export function validSavedBookmark(
  saved: ThreadBookmarkSaveResponse | null | undefined,
  targetKey: string,
): saved is ThreadBookmarkSaveResponse {
  return Boolean(saved && validBookmarkResponse(saved, targetKey) && saved.bookmark && saved.content_sha256?.trim());
}

export function validRestoreBundle(
  bundle: BookmarkRestoreBundle | null | undefined,
  targetKey: string,
  expectedSha: string,
): bundle is BookmarkRestoreBundle {
  const nextSha = bundle?.content_sha256;
  return Boolean(
    bundle
    && validBookmarkResponse(bundle, targetKey)
    && bundle.bookmark
    && typeof nextSha === "string"
    && nextSha.trim()
    && (!expectedSha || nextSha === expectedSha)
    && typeof bundle.restore_prompt === "string"
    && bundle.restore_prompt.trim(),
  );
}
