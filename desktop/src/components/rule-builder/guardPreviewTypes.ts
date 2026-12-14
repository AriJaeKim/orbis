export type GuardDecision = "allow" | "block" | "warn" | "require_approval";
export type SafetyRuleTool = "bash" | "edit" | "write" | "read" | "any";
export type SafetyRuleAction = "block" | "warn" | "require_approval";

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
