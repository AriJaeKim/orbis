// Read-only guard decision preview ("teach-back") for drafted `command_regex` safety rules.
//
// Evaluates both the current policy and the draft policy against the same synthetic examples
// strictly through a connected host `GuardPreviewEvaluator` (never falling back to an approximate
// JS regex engine during UI render). Makes ZERO policy writes and ZERO tool executions, and fails
// closed to an explicit "Preview unavailable" state on missing evaluator, timeout, error, or
// malformed response.

import { analyseRegex, RULE_LIMITS } from "./ruleBuilderModel";
import type { NormalizedRuleDraft } from "./ruleBuilderModel";

export type GuardDecision = "allow" | "block" | "warn" | "require_approval";
export type SafetyRuleTool = "bash" | "edit" | "write" | "read" | "any";
export type SafetyRuleAction = "block" | "warn" | "require_approval";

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

/** Normalized `safety_rule` subset evaluated by the `command_regex` preview. */
export interface CommandRegexSafetyRule {
  id: string;
  title: string;
  tool: SafetyRuleTool;
  matchType: "command_regex";
  pattern: string;
  action: SafetyRuleAction;
  failClosed: true;
}

/** A single synthetic replay example evaluated against current and draft policies. */
export interface GuardPreviewExample {
  id: string;
  label: string;
  tool: Exclude<SafetyRuleTool, "any">;
  command: string;
}

/** Outcome of evaluating one policy against one synthetic example. */
export interface GuardPolicyEvaluation {
  decision: GuardDecision;
  ruleId: string | null;
}

/** Per-example decision diff returned by a read-only guard preview evaluator. */
export interface GuardPreviewExampleResult {
  exampleId: string;
  label: string;
  tool: Exclude<SafetyRuleTool, "any">;
  command: string;
  currentDecision: GuardDecision;
  draftDecision: GuardDecision;
  changed: boolean;
  /** Rule id that matched under `currentPolicy` (`null` iff `currentDecision === "allow"`). */
  currentRuleId: string | null;
  /** Rule id that matched under the draft policy (`null` iff `draftDecision === "allow"`). */
  draftRuleId: string | null;
}

export interface GuardPreviewRequest {
  matcherType: "command_regex";
  currentPolicy: readonly CommandRegexSafetyRule[];
  draftRule: CommandRegexSafetyRule;
  examples: readonly GuardPreviewExample[];
}

export interface GuardPreviewResponse {
  results: readonly GuardPreviewExampleResult[];
}

export interface GuardPreviewCallOptions {
  readonly signal?: AbortSignal;
}

/**
 * Read-only host evaluator adapter interface.
 * Evaluates both `currentPolicy` and the draft policy (`currentPolicy` with `draftRule` applied)
 * against the same synthetic `examples` using the runtime evaluator contract.
 * Implementations must NEVER persist policy changes or execute tools.
 */
export interface GuardPreviewEvaluator {
  readonly evaluate: (
    request: GuardPreviewRequest,
    options?: GuardPreviewCallOptions,
  ) => GuardPreviewResponse | Promise<GuardPreviewResponse>;
}

export interface EvaluateGuardPreviewOptions {
  /** Bounded timeout in milliseconds (defaults to `DEFAULT_PREVIEW_TIMEOUT_MS`). */
  readonly timeoutMs?: number;
  /** Optional external abort signal for cancellation on unmount or newer requests. */
  readonly signal?: AbortSignal;
}

export type GuardPreviewState =
  | { status: "idle" }
  | { status: "unsupported"; reason: string }
  | { status: "loading" }
  | {
      status: "ready";
      matcherType: "command_regex";
      results: readonly GuardPreviewExampleResult[];
      changedCount: number;
    }
  | {
      status: "unavailable";
      /** Static, safe message; never leaks raw host/provider error strings or secrets. */
      reason: string;
    };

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
// Strict regex safety check for preview stub / contract verification
// ---------------------------------------------------------------------------------------------

interface BranchState {
  startsWithRepeat: boolean;
  seenNonNullable: boolean;
  prevRepeats: boolean;
  nullable: boolean;
}

interface GroupFrame {
  branches: BranchState[];
  current: BranchState;
}

function createBranchState(): BranchState {
  return {
    startsWithRepeat: false,
    seenNonNullable: false,
    prevRepeats: false,
    nullable: true,
  };
}

function readQuantifier(
  src: string,
  index: number,
): { length: number; repeats: boolean; nullable: boolean } {
  const c = src[index];
  if (c === undefined) return { length: 0, repeats: false, nullable: false };
  let length = 0;
  let repeats = false;
  let nullable = false;

  if (c === "*") {
    length = 1;
    repeats = true;
    nullable = true;
  } else if (c === "+") {
    length = 1;
    repeats = true;
    nullable = false;
  } else if (c === "?") {
    length = 1;
    repeats = false;
    nullable = true;
  } else if (c === "{") {
    const match = /^\{(\d+)(?:,(\d*))?\}/.exec(src.slice(index));
    if (match) {
      length = match[0].length;
      const min = Number(match[1]);
      const hasComma = match[2] !== undefined;
      const max = hasComma ? (match[2] === "" ? Number.POSITIVE_INFINITY : Number(match[2])) : min;
      repeats = max > 1;
      nullable = min === 0;
    }
  }

  if (length > 0 && src[index + length] === "?") {
    length += 1; // lazy modifier
  }
  return { length, repeats, nullable };
}

function applyAtomToBranch(
  branch: BranchState,
  atom: { nullable: boolean; startsWithRepeat: boolean; endsWithRepeat: boolean },
  quant: { repeats: boolean; nullable: boolean },
): boolean {
  const itemNullable = atom.nullable || quant.nullable;
  const itemStartsRepeat = quant.repeats || atom.startsWithRepeat;
  const itemEndsRepeat = quant.repeats || atom.endsWithRepeat;

  if (branch.prevRepeats && itemStartsRepeat) {
    return false;
  }
  if (!branch.seenNonNullable && itemStartsRepeat) {
    branch.startsWithRepeat = true;
  }
  if (!itemNullable) {
    branch.seenNonNullable = true;
    branch.nullable = false;
    branch.prevRepeats = itemEndsRepeat;
  } else {
    branch.prevRepeats = branch.prevRepeats || itemEndsRepeat;
  }
  return true;
}

/**
 * Returns true iff `pattern` is syntactically valid and free of catastrophic-backtracking hazards:
 * rejects nested quantifiers (`(?:[a-z]+)+`), repeated groups with alternation, backreferences,
 * lookarounds, adjacent/nullable-separated overlapping repetitions (`\w+\w+`, `.*.*`, `.+.+`),
 * excessive wildcards, and overlong patterns.
 */
export function isSafePreviewRegex(pattern: string): boolean {
  if (typeof pattern !== "string" || pattern.length === 0 || pattern.length > RULE_LIMITS.maxPatternChars) {
    return false;
  }
  if (analyseRegex(pattern, { rejectBroad: false }) !== null) {
    return false;
  }

  const root: GroupFrame = { branches: [], current: createBranchState() };
  const stack: GroupFrame[] = [root];

  for (let i = 0; i < pattern.length; ) {
    const c = pattern[i];
    const top = stack[stack.length - 1];

    if (c === "|") {
      top.branches.push(top.current);
      top.current = createBranchState();
      i += 1;
      continue;
    }

    if (c === "(") {
      let nextIdx = i + 1;
      if (pattern[nextIdx] === "?") {
        const mod = pattern.slice(nextIdx, nextIdx + 3);
        if (mod.startsWith("?=") || mod.startsWith("?!") || mod.startsWith("?<=") || mod.startsWith("?<!")) {
          return false; // reject lookarounds in preview regexes
        }
        if (mod.startsWith("?:")) {
          nextIdx += 2;
        } else if (mod.startsWith("?<")) {
          const end = pattern.indexOf(">", nextIdx);
          if (end === -1) return false;
          nextIdx = end + 1;
        } else {
          return false;
        }
      }
      stack.push({ branches: [], current: createBranchState() });
      i = nextIdx;
      continue;
    }

    if (c === ")") {
      if (stack.length <= 1) return false;
      const closed = stack.pop()!;
      closed.branches.push(closed.current);
      const quant = readQuantifier(pattern, i + 1);
      const groupNullable = closed.branches.some((b) => b.nullable);
      const groupStartsRepeat = closed.branches.some((b) => b.startsWithRepeat);
      const groupEndsRepeat = closed.branches.some((b) => b.prevRepeats);
      if (quant.repeats && (groupStartsRepeat || groupEndsRepeat || closed.branches.length > 1)) {
        return false;
      }
      const parent = stack[stack.length - 1];
      if (
        !applyAtomToBranch(
          parent.current,
          {
            nullable: groupNullable,
            startsWithRepeat: groupStartsRepeat,
            endsWithRepeat: groupEndsRepeat,
          },
          quant,
        )
      ) {
        return false;
      }
      i += 1 + quant.length;
      continue;
    }

    // Parse a single atom: escape, character class, assertion, or literal.
    let atomEnd = i + 1;
    let atomNullable = false;

    if (c === "\\") {
      const next = pattern[i + 1];
      if (next === undefined) return false;
      atomNullable = next === "b" || next === "B";
      atomEnd = i + 2;
    } else if (c === "[") {
      let j = i + 1;
      while (j < pattern.length) {
        if (pattern[j] === "\\") {
          j += 2;
          continue;
        }
        if (pattern[j] === "]") {
          break;
        }
        j += 1;
      }
      if (j >= pattern.length) return false;
      atomEnd = j + 1;
    } else if (c === "^" || c === "$") {
      atomNullable = true;
      atomEnd = i + 1;
    }

    const quant = readQuantifier(pattern, atomEnd);
    if (
      !applyAtomToBranch(
        top.current,
        { nullable: atomNullable, startsWithRepeat: false, endsWithRepeat: false },
        quant,
      )
    ) {
      return false;
    }
    i = atomEnd + quant.length;
  }

  return stack.length === 1;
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
