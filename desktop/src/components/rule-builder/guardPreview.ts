// Read-only guard decision preview ("teach-back") for drafted `command_regex` safety rules.
//
// Evaluates both the current policy and the draft policy against the same synthetic examples
// strictly through a connected host `GuardPreviewEvaluator` (never falling back to an approximate
// JS regex engine during UI render). Makes ZERO policy writes and ZERO tool executions, and fails
// closed to an explicit "Preview unavailable" state on missing evaluator, timeout, error, or
// malformed response.

import type { NormalizedRuleDraft } from "./ruleBuilderModel";
import { isSafePreviewRegex } from "./guardPreviewRegex";
import type {
  GuardDecision,
  SafetyRuleTool,
  SafetyRuleAction,
  CommandRegexSafetyRule,
  GuardPreviewExample,
  GuardPolicyEvaluation,
  GuardPreviewExampleResult,
  GuardPreviewRequest,
  GuardPreviewResponse,
  GuardPreviewCallOptions,
  GuardPreviewEvaluator,
  EvaluateGuardPreviewOptions,
  GuardPreviewState,
} from "./guardPreviewTypes";

export type * from "./guardPreviewTypes";
export { isSafePreviewRegex };

export const GUARD_DECISIONS: readonly GuardDecision[] = [
  "allow",
  "warn",
  "require_approval",
  "block",
];

export const PREVIEW_UNAVAILABLE_REASON = "Preview unavailable";
export const HOST_EVALUATOR_UNCONNECTED_REASON = "Host guard evaluator is not connected.";

/** Maximum characters scanned per window in the test/fixture stub evaluator. */
export const MAX_COMMAND_CHARS = 4_096;
/** Maximum total scanned characters across rules and windows in the stub evaluator. */
export const MAX_SCAN_CHARS = 65_536;
/** Default bounded timeout for async host guard preview evaluation. */
export const DEFAULT_PREVIEW_TIMEOUT_MS = 2_000;

const DECISION_SEVERITY: Readonly<Record<GuardDecision, number>> = {
  allow: 0,
  warn: 1,
  require_approval: 2,
  block: 3,
};

const VALID_TOOLS: readonly SafetyRuleTool[] = ["bash", "edit", "write", "read", "any"];
const VALID_ACTIONS: readonly SafetyRuleAction[] = ["block", "warn", "require_approval"];

export const DEFAULT_COMMAND_REGEX_EXAMPLES: readonly GuardPreviewExample[] = [
  {
    id: "force-push-main",
    label: "Force-push to main",
    tool: "bash",
    command: "git push --force origin main",
  },
  {
    id: "normal-push-main",
    label: "Normal push to main",
    tool: "bash",
    command: "git push origin main",
  },
  {
    id: "rm-rf-tmp",
    label: "Recursive delete in /tmp",
    tool: "bash",
    command: "rm -rf /tmp/build-cache",
  },
  {
    id: "git-status",
    label: "Read-only git status",
    tool: "bash",
    command: "git status",
  },
];

/** Extracts a `command_regex` safety rule from a normalized draft, or null if not applicable. */
export function extractCommandRegexRule(draft: NormalizedRuleDraft): CommandRegexSafetyRule | null {
  if (draft.kind !== "safety_rule") return null;
  if (draft.matchType !== "command_regex") return null;
  if (typeof draft.id !== "string" || typeof draft.title !== "string" || typeof draft.pattern !== "string") {
    return null;
  }
  if (typeof draft.tool !== "string" || !VALID_TOOLS.includes(draft.tool as SafetyRuleTool)) {
    return null;
  }
  if (typeof draft.action !== "string" || !VALID_ACTIONS.includes(draft.action as SafetyRuleAction)) {
    return null;
  }
  if (draft.failClosed !== true) return null;
  return {
    id: draft.id,
    title: draft.title,
    tool: draft.tool as SafetyRuleTool,
    matchType: "command_regex",
    pattern: draft.pattern,
    action: draft.action as SafetyRuleAction,
    failClosed: true,
  };
}

/**
 * Pure helper: returns the draft policy formed by applying `draftRule` to `currentPolicy`
 * (replacing any existing rule with the same `id`, or appending if new). Never mutates inputs.
 */
export function buildDraftPolicy(
  currentPolicy: readonly CommandRegexSafetyRule[],
  draftRule: CommandRegexSafetyRule,
): readonly CommandRegexSafetyRule[] {
  let replaced = false;
  const next = currentPolicy.map((rule) => {
    if (rule.id === draftRule.id) {
      replaced = true;
      return draftRule;
    }
    return rule;
  });
  return replaced ? next : [...next, draftRule];
}

/**
 * Deterministic request key derived from `(currentPolicy, draftPolicy, examples)` so UI callers
 * can tag every async preview request and never flash stale results for outdated inputs.
 */
export function buildGuardPreviewRequestKey(request: GuardPreviewRequest): string {
  return JSON.stringify({
    matcherType: request.matcherType,
    currentPolicy: request.currentPolicy,
    draftPolicy: buildDraftPolicy(request.currentPolicy, request.draftRule),
    examples: request.examples,
  });
}

/**
 * Formats the matched-rule explanation for a preview row.
 * Shows `currentRuleId` and `draftRuleId` separately whenever they differ so replacing or removing
 * a rule never produces a misleading single "Matched rule" label.
 */
export function formatMatchedRuleExplanation(
  result: Pick<GuardPreviewExampleResult, "currentRuleId" | "draftRuleId">,
): string {
  if (result.currentRuleId === result.draftRuleId) {
    return result.currentRuleId
      ? `Matched rule: ${result.currentRuleId}`
      : "Matched rule: none (default allow)";
  }
  const currentLabel = result.currentRuleId ?? "none (default allow)";
  const draftLabel = result.draftRuleId ?? "none (default allow)";
  return `Current: ${currentLabel} → Draft: ${draftLabel}`;
}

// ---------------------------------------------------------------------------------------------
// Strict response validation (fail-closed)
// ---------------------------------------------------------------------------------------------

function isGuardDecision(value: unknown): value is GuardDecision {
  return typeof value === "string" && GUARD_DECISIONS.includes(value as GuardDecision);
}

function isNullableString(value: unknown): value is string | null {
  return value === null || typeof value === "string";
}

function buildPolicyRuleActionSets(
  policy: readonly CommandRegexSafetyRule[],
): Map<string, Set<CommandRegexSafetyRule["action"]>> {
  const actionsById = new Map<string, Set<CommandRegexSafetyRule["action"]>>();
  for (const rule of policy) {
    let actions = actionsById.get(rule.id);
    if (!actions) {
      actions = new Set();
      actionsById.set(rule.id, actions);
    }
    actions.add(rule.action);
  }
  return actionsById;
}

function isValidDecisionRulePair(
  decision: GuardDecision,
  ruleId: string | null,
  policyRuleActions: ReadonlyMap<string, ReadonlySet<CommandRegexSafetyRule["action"]>>,
): boolean {
  if (decision === "allow") {
    return ruleId === null;
  }
  return typeof ruleId === "string" && ruleId.length > 0 && policyRuleActions.get(ruleId)?.has(decision) === true;
}

/**
 * Strictly validates an evaluator response against `(currentPolicy, draftPolicy, examples)`.
 * Enforces decision/rule-ID and action consistency:
 * - `currentRuleId` must be `null` when `currentDecision === "allow"`, and a rule ID in
 *   `currentPolicy` with an action matching `currentDecision` when `currentDecision !== "allow"`.
 * - `draftRuleId` must be `null` when `draftDecision === "allow"`, and a rule ID in
 *   `draftPolicy` with an action matching `draftDecision` when `draftDecision !== "allow"`.
 * Returns `null` if anything is missing, unknown, malformed, or inconsistent so callers fail
 * closed to "Preview unavailable".
 */
export function validateGuardPreviewResponse(
  raw: unknown,
  currentPolicy: readonly CommandRegexSafetyRule[],
  draftPolicy: readonly CommandRegexSafetyRule[],
  examples: readonly GuardPreviewExample[],
): readonly GuardPreviewExampleResult[] | null {
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) {
    return null;
  }
  const rawResults = (raw as { results?: unknown }).results;
  if (!Array.isArray(rawResults) || rawResults.length !== examples.length) {
    return null;
  }

  const currentPolicyActions = buildPolicyRuleActionSets(currentPolicy);
  const draftPolicyActions = buildPolicyRuleActionSets(draftPolicy);
  const sanitized: GuardPreviewExampleResult[] = [];

  for (let i = 0; i < examples.length; i += 1) {
    const expected = examples[i];
    const item = rawResults[i] as Record<string, unknown> | null;
    if (typeof item !== "object" || item === null || Array.isArray(item)) return null;
    if (item.exampleId !== expected.id) return null;
    if (!isGuardDecision(item.currentDecision) || !isGuardDecision(item.draftDecision)) return null;
    if (typeof item.changed !== "boolean") return null;
    if (item.changed !== (item.currentDecision !== item.draftDecision)) return null;
    if (!isNullableString(item.currentRuleId) || !isNullableString(item.draftRuleId)) return null;
    if (!isValidDecisionRulePair(item.currentDecision, item.currentRuleId, currentPolicyActions)) return null;
    if (!isValidDecisionRulePair(item.draftDecision, item.draftRuleId, draftPolicyActions)) return null;

    sanitized.push({
      exampleId: expected.id,
      label: expected.label,
      tool: expected.tool,
      command: expected.command,
      currentDecision: item.currentDecision,
      draftDecision: item.draftDecision,
      changed: item.changed,
      currentRuleId: item.currentRuleId,
      draftRuleId: item.draftRuleId,
    });
  }

  return sanitized;
}

// ---------------------------------------------------------------------------------------------
// Async host-driven evaluation with bounded timeout and AbortSignal
// ---------------------------------------------------------------------------------------------

/**
 * Runs a read-only guard preview strictly through a connected host `GuardPreviewEvaluator` with
 * a bounded timeout and `AbortSignal`. Never falls back to a local JS regex engine when no host
 * evaluator is supplied. Catches errors, timeouts, aborts, and malformed payloads, returning an
 * explicit "Preview unavailable" state without ever echoing raw error strings.
 */
export async function evaluateGuardPreview(
  request: GuardPreviewRequest,
  evaluator: GuardPreviewEvaluator | undefined,
  options?: EvaluateGuardPreviewOptions,
): Promise<GuardPreviewState> {
  if (!evaluator) {
    return { status: "unavailable", reason: HOST_EVALUATOR_UNCONNECTED_REASON };
  }

  const externalSignal = options?.signal;
  if (externalSignal?.aborted) {
    return { status: "unavailable", reason: PREVIEW_UNAVAILABLE_REASON };
  }

  const rawTimeout = options?.timeoutMs;
  const timeoutMs =
    typeof rawTimeout === "number" && Number.isFinite(rawTimeout) && rawTimeout > 0
      ? rawTimeout
      : DEFAULT_PREVIEW_TIMEOUT_MS;

  const controller = new AbortController();
  const onExternalAbort = () => controller.abort();
  externalSignal?.addEventListener("abort", onExternalAbort, { once: true });

  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    const evalPromise = Promise.resolve().then(() =>
      evaluator.evaluate(request, { signal: controller.signal }),
    );
    // Prevent unhandled rejection if timeout or abort settles the race first.
    evalPromise.catch(() => {});

    const timeoutPromise = new Promise<never>((_resolve, reject) => {
      timer = setTimeout(() => {
        controller.abort();
        reject(new Error("Guard preview timed out"));
      }, timeoutMs);
    });
    timeoutPromise.catch(() => {});

    const abortPromise = new Promise<never>((_resolve, reject) => {
      if (controller.signal.aborted) {
        reject(new Error("Guard preview aborted"));
        return;
      }
      controller.signal.addEventListener("abort", () => reject(new Error("Guard preview aborted")), {
        once: true,
      });
    });
    abortPromise.catch(() => {});

    const response = await Promise.race([evalPromise, timeoutPromise, abortPromise]);
    if (controller.signal.aborted) {
      return { status: "unavailable", reason: PREVIEW_UNAVAILABLE_REASON };
    }

    const draftPolicy = buildDraftPolicy(request.currentPolicy, request.draftRule);
    const results = validateGuardPreviewResponse(
      response,
      request.currentPolicy,
      draftPolicy,
      request.examples,
    );
    if (!results) {
      return { status: "unavailable", reason: PREVIEW_UNAVAILABLE_REASON };
    }
    return {
      status: "ready",
      matcherType: "command_regex",
      results,
      changedCount: results.filter((r) => r.changed).length,
    };
  } catch {
    return { status: "unavailable", reason: PREVIEW_UNAVAILABLE_REASON };
  } finally {
    if (timer !== undefined) clearTimeout(timer);
    externalSignal?.removeEventListener("abort", onExternalAbort);
  }
}

// ---------------------------------------------------------------------------------------------
// Test-only / fixture-verified contract stub evaluator (explicit opt-in only)
// ---------------------------------------------------------------------------------------------

export interface StubGuardPreviewEvaluatorOptions {
  /** Maximum characters per matched window (defaults to `MAX_COMMAND_CHARS`). */
  readonly maxCommandChars?: number;
  /** Maximum total scanned characters per policy evaluation (defaults to `MAX_SCAN_CHARS`). */
  readonly maxScanChars?: number;
}

/**
 * Pure contract evaluation helper for tests and fixture verification.
 * Enforces bounded command windowing (`maxCommandChars`), NUL rejection, scan budget, and
 * `isSafePreviewRegex`, matching the runtime precedence contract (`block` > `require_approval` >
 * `warn` > `allow`; ties resolve to the earliest matching rule in policy order).
 * Throws on unsafe regexes, NUL bytes, or unsearched command middles so callers fail closed.
 */
export function evaluateCommandRegexPolicyStub(
  policy: readonly CommandRegexSafetyRule[],
  example: GuardPreviewExample,
  options?: StubGuardPreviewEvaluatorOptions,
): GuardPolicyEvaluation {
  const maxCommandChars = options?.maxCommandChars ?? MAX_COMMAND_CHARS;
  let remainingBudget = options?.maxScanChars ?? MAX_SCAN_CHARS;

  const command = example.command;
  if (typeof command !== "string" || command.includes("\0")) {
    throw new Error("Invalid command text");
  }

  const applicableRules = policy.filter(
    (rule) => rule.matchType === "command_regex" && (rule.tool === "any" || rule.tool === example.tool),
  );
  if (applicableRules.length === 0) {
    return { decision: "allow", ruleId: null };
  }

  const exceedsWindow = command.length > maxCommandChars;
  const windows = exceedsWindow
    ? [command.slice(0, maxCommandChars), command.slice(-maxCommandChars)]
    : [command];

  let decision: GuardDecision = "allow";
  let ruleId: string | null = null;

  // Evaluate block rules first so a block inside the bounded window wins even on oversized inputs.
  const orderedRules = [
    ...applicableRules.filter((r) => r.action === "block"),
    ...applicableRules.filter((r) => r.action !== "block"),
  ];

  for (const rule of orderedRules) {
    if (!isSafePreviewRegex(rule.pattern)) {
      throw new Error("Unsafe safety rule regex");
    }
    const regex = new RegExp(rule.pattern);
    let matched = false;
    for (const windowText of windows) {
      remainingBudget -= windowText.length;
      if (remainingBudget < 0) {
        throw new Error("Command scan budget exceeded");
      }
      if (regex.test(windowText)) {
        matched = true;
        break;
      }
    }
    if (matched && DECISION_SEVERITY[rule.action] > DECISION_SEVERITY[decision]) {
      decision = rule.action;
      ruleId = rule.id;
      if (decision === "block") {
        return { decision, ruleId };
      }
    }
  }

  if (exceedsWindow) {
    // Middle of the command was not searched and could hold a block: fail closed.
    throw new Error("Command text beyond matched preview windows");
  }

  return { decision, ruleId };
}

/**
 * Explicit opt-in test/fixture stub implementing `GuardPreviewEvaluator`.
 * Never wired automatically at runtime: production UI must connect the host guard evaluator.
 */
export function createStubGuardPreviewEvaluator(
  options?: StubGuardPreviewEvaluatorOptions,
): GuardPreviewEvaluator {
  return {
    async evaluate(
      request: GuardPreviewRequest,
      callOptions?: GuardPreviewCallOptions,
    ): Promise<GuardPreviewResponse> {
      if (callOptions?.signal?.aborted) {
        throw new Error("Guard preview aborted");
      }
      const draftPolicy = buildDraftPolicy(request.currentPolicy, request.draftRule);
      const results: GuardPreviewExampleResult[] = request.examples.map((example) => {
        if (callOptions?.signal?.aborted) {
          throw new Error("Guard preview aborted");
        }
        const currentEval = evaluateCommandRegexPolicyStub(request.currentPolicy, example, options);
        const draftEval = evaluateCommandRegexPolicyStub(draftPolicy, example, options);
        const changed = currentEval.decision !== draftEval.decision;
        return {
          exampleId: example.id,
          label: example.label,
          tool: example.tool,
          command: example.command,
          currentDecision: currentEval.decision,
          draftDecision: draftEval.decision,
          changed,
          currentRuleId: currentEval.ruleId,
          draftRuleId: draftEval.ruleId,
        };
      });
      return { results };
    },
  };
}
