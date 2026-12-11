import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { RuleBuilderPanel, RuleBuilderPanelView } from "./RuleBuilderPanel";
import type { RuleBuilderPanelViewProps } from "./RuleBuilderPanel";
import {
  buildDraftPolicy,
  buildGuardPreviewRequestKey,
  createStubGuardPreviewEvaluator,
  evaluateCommandRegexPolicyStub,
  evaluateGuardPreview,
  extractCommandRegexRule,
  formatMatchedRuleExplanation,
  HOST_EVALUATOR_UNCONNECTED_REASON,
  isSafePreviewRegex,
  MAX_COMMAND_CHARS,
  PREVIEW_UNAVAILABLE_REASON,
  validateGuardPreviewResponse,
} from "./guardPreview";
import type {
  CommandRegexSafetyRule,
  GuardDecision,
  GuardPreviewEvaluator,
  GuardPreviewExample,
  GuardPreviewRequest,
  GuardPreviewState,
} from "./guardPreview";
import { normalizeAndValidateDraft, RULE_TEMPLATES, templateToRawJson } from "./ruleBuilderModel";

const EXISTING_RM_RF_RULE: CommandRegexSafetyRule = {
  id: "existing-rm-rf-guard",
  title: "Existing rm -rf guard",
  tool: "bash",
  matchType: "command_regex",
  pattern: "rm\\s+-rf\\s+/",
  action: "block",
  failClosed: true,
};

const DRAFT_FORCE_PUSH_RULE: CommandRegexSafetyRule = {
  id: "block-force-push-main",
  title: "Block Force-Push to Main",
  tool: "bash",
  matchType: "command_regex",
  pattern: "git\\s+push\\b.*(--force|-f\\b).*\\b(main|master)\\b",
  action: "block",
  failClosed: true,
};

const FOUR_SCENARIO_EXAMPLES: readonly GuardPreviewExample[] = [
  {
    id: "changed-allow-to-block",
    label: "Force-push to main",
    tool: "bash",
    command: "git push --force origin main",
  },
  {
    id: "unchanged-allow",
    label: "Normal push to main",
    tool: "bash",
    command: "git push origin main",
  },
  {
    id: "unchanged-block",
    label: "Recursive delete in /tmp",
    tool: "bash",
    command: "rm -rf /tmp/build-cache",
  },
];

const stubEvaluator = createStubGuardPreviewEvaluator();

function renderView(overrides: Partial<RuleBuilderPanelViewProps> = {}): string {
  return renderToStaticMarkup(
    <RuleBuilderPanelView
      kind="safety_rule"
      intent=""
      rawText=""
      busy={false}
      validation={null}
      notice={null}
      aiConnected={false}
      addedIds={[]}
      onKindChange={() => {}}
      onIntentChange={() => {}}
      onRawChange={() => {}}
      onGenerate={() => {}}
      onPickTemplate={() => {}}
      onApprove={() => {}}
      {...overrides}
    />,
  );
}

describe("guard decision preview: 4 required replay scenarios", () => {
  it("evaluates changed (allow -> block), unchanged allow, and unchanged block with explicit current/draft rule IDs", async () => {
    const request: GuardPreviewRequest = {
      matcherType: "command_regex",
      currentPolicy: [EXISTING_RM_RF_RULE],
      draftRule: DRAFT_FORCE_PUSH_RULE,
      examples: FOUR_SCENARIO_EXAMPLES,
    };

    const state = await evaluateGuardPreview(request, stubEvaluator);
    expect(state.status).toBe("ready");
    if (state.status !== "ready") throw new Error("expected ready state");

    expect(state.changedCount).toBe(1);
    expect(state.results).toHaveLength(3);

    // 1. Changed decision (allow -> block)
    expect(state.results[0]).toMatchObject({
      exampleId: "changed-allow-to-block",
      currentDecision: "allow",
      draftDecision: "block",
      changed: true,
      currentRuleId: null,
      draftRuleId: "block-force-push-main",
    });

    // 2. Unchanged allow
    expect(state.results[1]).toMatchObject({
      exampleId: "unchanged-allow",
      currentDecision: "allow",
      draftDecision: "allow",
      changed: false,
      currentRuleId: null,
      draftRuleId: null,
    });

    // 3. Unchanged block
    expect(state.results[2]).toMatchObject({
      exampleId: "unchanged-block",
      currentDecision: "block",
      draftDecision: "block",
      changed: false,
      currentRuleId: "existing-rm-rf-guard",
      draftRuleId: "existing-rm-rf-guard",
    });
  });

  it("evaluates changed decision (block -> allow) with separate current vs draft rule explanation", async () => {
    const narrowedDraft: CommandRegexSafetyRule = {
      ...EXISTING_RM_RF_RULE,
      pattern: "rm\\s+-rf\\s+/etc\\b",
    };
    const request: GuardPreviewRequest = {
      matcherType: "command_regex",
      currentPolicy: [EXISTING_RM_RF_RULE],
      draftRule: narrowedDraft,
      examples: [
        {
          id: "relaxed-tmp-delete",
          label: "Recursive delete in /tmp",
          tool: "bash",
          command: "rm -rf /tmp/build-cache",
        },
        {
          id: "still-blocked-etc",
          label: "Recursive delete in /etc",
          tool: "bash",
          command: "rm -rf /etc/hosts",
        },
      ],
    };

    const state = await evaluateGuardPreview(request, stubEvaluator);
    expect(state.status).toBe("ready");
    if (state.status !== "ready") throw new Error("expected ready state");

    expect(state.changedCount).toBe(1);
    expect(state.results[0]).toMatchObject({
      exampleId: "relaxed-tmp-delete",
      currentDecision: "block",
      draftDecision: "allow",
      changed: true,
      currentRuleId: "existing-rm-rf-guard",
      draftRuleId: null,
    });
    expect(formatMatchedRuleExplanation(state.results[0])).toBe(
      "Current: existing-rm-rf-guard → Draft: none (default allow)",
    );

    expect(state.results[1]).toMatchObject({
      exampleId: "still-blocked-etc",
      currentDecision: "block",
      draftDecision: "block",
      changed: false,
      currentRuleId: "existing-rm-rf-guard",
      draftRuleId: "existing-rm-rf-guard",
    });
    expect(formatMatchedRuleExplanation(state.results[1])).toBe("Matched rule: existing-rm-rf-guard");
  });

  it("fails closed to 'Preview unavailable' when no host evaluator is connected (never falls back to JS regex)", async () => {
    const request: GuardPreviewRequest = {
      matcherType: "command_regex",
      currentPolicy: [EXISTING_RM_RF_RULE],
      draftRule: DRAFT_FORCE_PUSH_RULE,
      examples: FOUR_SCENARIO_EXAMPLES,
    };

    const state = await evaluateGuardPreview(request, undefined);
    expect(state).toEqual({
      status: "unavailable",
      reason: HOST_EVALUATOR_UNCONNECTED_REASON,
    });
  });

  it("4. returns explicit 'Preview unavailable' (never false allow/block) on errors, timeouts, or malformed payloads", async () => {
    const request: GuardPreviewRequest = {
      matcherType: "command_regex",
      currentPolicy: [EXISTING_RM_RF_RULE],
      draftRule: DRAFT_FORCE_PUSH_RULE,
      examples: FOUR_SCENARIO_EXAMPLES,
    };

    const secret = "sk-evaluator-secret-99999";
    const failingEvaluators: readonly GuardPreviewEvaluator[] = [
      {
        evaluate: () => {
          throw new Error(`host unreachable with token ${secret}`);
        },
      },
      {
        evaluate: async () => {
          throw new Error(`IPC timeout ${secret}`);
        },
      },
      {
        // Malformed: empty results instead of matching requested examples
        evaluate: async () => ({ results: [] }),
      },
      {
        // Malformed: unknown decision string
        evaluate: async () => ({
          results: FOUR_SCENARIO_EXAMPLES.map((ex) => ({
            exampleId: ex.id,
            label: ex.label,
            tool: ex.tool,
            command: ex.command,
            currentDecision: "unknown_decision" as GuardDecision,
            draftDecision: "allow",
            changed: true,
            currentRuleId: null,
            draftRuleId: null,
          })),
        }),
      },
      {
        // Malformed: inconsistent changed flag
        evaluate: async () => ({
          results: FOUR_SCENARIO_EXAMPLES.map((ex) => ({
            exampleId: ex.id,
            label: ex.label,
            tool: ex.tool,
            command: ex.command,
            currentDecision: "allow",
            draftDecision: "block",
            changed: false,
            currentRuleId: null,
            draftRuleId: "block-force-push-main",
          })),
        }),
      },
      {
        // Malformed: allow decision with non-null currentRuleId
        evaluate: async () => ({
          results: FOUR_SCENARIO_EXAMPLES.map((ex) => ({
            exampleId: ex.id,
            label: ex.label,
            tool: ex.tool,
            command: ex.command,
            currentDecision: "allow",
            draftDecision: "allow",
            changed: false,
            currentRuleId: "existing-rm-rf-guard",
            draftRuleId: null,
          })),
        }),
      },
      {
        // Malformed: block decision with null draftRuleId
        evaluate: async () => ({
          results: FOUR_SCENARIO_EXAMPLES.map((ex) => ({
            exampleId: ex.id,
            label: ex.label,
            tool: ex.tool,
            command: ex.command,
            currentDecision: "allow",
            draftDecision: "block",
            changed: true,
            currentRuleId: null,
            draftRuleId: null,
          })),
        }),
      },
      {
        // Malformed: arbitrary/unknown rule ID not present in draftPolicy
        evaluate: async () => ({
          results: FOUR_SCENARIO_EXAMPLES.map((ex) => ({
            exampleId: ex.id,
            label: ex.label,
            tool: ex.tool,
            command: ex.command,
            currentDecision: "allow",
            draftDecision: "block",
            changed: true,
            currentRuleId: null,
            draftRuleId: "invented-rule-id",
          })),
        }),
      },
      {
        // Malformed: currentRuleId references draft-only rule not in currentPolicy
        evaluate: async () => ({
          results: FOUR_SCENARIO_EXAMPLES.map((ex) => ({
            exampleId: ex.id,
            label: ex.label,
            tool: ex.tool,
            command: ex.command,
            currentDecision: "block",
            draftDecision: "block",
            changed: false,
            currentRuleId: "block-force-push-main",
            draftRuleId: "block-force-push-main",
          })),
        }),
      },
    ];

    for (const evaluator of failingEvaluators) {
      const state = await evaluateGuardPreview(request, evaluator);
      expect(state).toEqual({
        status: "unavailable",
        reason: PREVIEW_UNAVAILABLE_REASON,
      });
      expect(JSON.stringify(state)).not.toContain(secret);
      expect("results" in state).toBe(false);
    }
  });

  it("aborts and transitions cleanly to 'Preview unavailable' when a host evaluator hangs past timeoutMs", async () => {
    const request: GuardPreviewRequest = {
      matcherType: "command_regex",
      currentPolicy: [EXISTING_RM_RF_RULE],
      draftRule: DRAFT_FORCE_PUSH_RULE,
      examples: FOUR_SCENARIO_EXAMPLES,
    };

    let observedSignal: AbortSignal | undefined;
    const hungEvaluator: GuardPreviewEvaluator = {
      evaluate: (_req, opts) => {
        observedSignal = opts?.signal;
        return new Promise(() => {
          // Never settles
        });
      },
    };

    const state = await evaluateGuardPreview(request, hungEvaluator, { timeoutMs: 25 });
    expect(state).toEqual({
      status: "unavailable",
      reason: PREVIEW_UNAVAILABLE_REASON,
    });
    expect(observedSignal?.aborted).toBe(true);
  });
});

describe("guard decision preview: regex safety & stub contract bounds", () => {
  it("rejects nested quantifiers, adjacent overlapping repetitions, backreferences, lookarounds, and overlong patterns", () => {
    const unsafePatterns = [
      "(?:[a-z]+)+",
      "(a+)+",
      "(a|aa)+",
      "\\w+\\w+",
      ".*.*",
      ".+.+",
      ".*.+",
      "[a-z]+[a-z]+",
      "a+b?a+",
      "(?:a+)(?:b+)",
      "a{2,5}a{2,5}",
      "(foo)\\1",
      "(?=git)git push",
      "x".repeat(201),
      "",
    ];
    for (const pattern of unsafePatterns) {
      expect(isSafePreviewRegex(pattern), `expected unsafe: ${pattern}`).toBe(false);
    }

    const safePatterns = [
      "git\\s+push\\b.*(--force|-f\\b).*\\b(main|master)\\b",
      "rm\\s+-rf\\s+/",
      "^git\\s+push\\b",
      "\\bdeploy\\s+--env=prod\\b",
      "curl\\s+https?://example\\.com",
    ];
    for (const pattern of safePatterns) {
      expect(isSafePreviewRegex(pattern), `expected safe: ${pattern}`).toBe(true);
    }
  });

  it("enforces bounded input windowing and NUL rejection in the stub evaluator", async () => {
    const oversizedCommand = "echo " + "a".repeat(MAX_COMMAND_CHARS + 500);
    const oversizedRequest: GuardPreviewRequest = {
      matcherType: "command_regex",
      currentPolicy: [EXISTING_RM_RF_RULE],
      draftRule: DRAFT_FORCE_PUSH_RULE,
      examples: [{ id: "big", label: "Oversized", tool: "bash", command: oversizedCommand }],
    };
    const oversizedState = await evaluateGuardPreview(oversizedRequest, stubEvaluator);
    expect(oversizedState).toEqual({
      status: "unavailable",
      reason: PREVIEW_UNAVAILABLE_REASON,
    });

    const nulRequest: GuardPreviewRequest = {
      matcherType: "command_regex",
      currentPolicy: [EXISTING_RM_RF_RULE],
      draftRule: DRAFT_FORCE_PUSH_RULE,
      examples: [{ id: "nul", label: "NUL byte", tool: "bash", command: "git\0status" }],
    };
    const nulState = await evaluateGuardPreview(nulRequest, stubEvaluator);
    expect(nulState).toEqual({
      status: "unavailable",
      reason: PREVIEW_UNAVAILABLE_REASON,
    });

    // A block match inside the leading bounded window still blocks, matching guard_commands.py.
    const blockedOversized = evaluateCommandRegexPolicyStub([EXISTING_RM_RF_RULE], {
      id: "big-block",
      label: "Oversized with leading rm -rf",
      tool: "bash",
      command: "rm -rf /tmp/x && " + "a".repeat(MAX_COMMAND_CHARS + 500),
    });
    expect(blockedOversized).toEqual({ decision: "block", ruleId: "existing-rm-rf-guard" });
  });

  it("validateGuardPreviewResponse rejects unknown rule IDs and inconsistent allow/non-allow rule pairs directly", () => {
    const currentPolicy = [EXISTING_RM_RF_RULE];
    const draftPolicy = buildDraftPolicy(currentPolicy, DRAFT_FORCE_PUSH_RULE);
    const examples = [FOUR_SCENARIO_EXAMPLES[0]];

    expect(
      validateGuardPreviewResponse(
        {
          results: [
            {
              exampleId: examples[0].id,
              currentDecision: "allow",
              draftDecision: "block",
              changed: true,
              currentRuleId: null,
              draftRuleId: "block-force-push-main",
            },
          ],
        },
        currentPolicy,
        draftPolicy,
        examples,
      ),
    ).toHaveLength(1);

    // Non-null currentRuleId on allow
    expect(
      validateGuardPreviewResponse(
        {
          results: [
            {
              exampleId: examples[0].id,
              currentDecision: "allow",
              draftDecision: "block",
              changed: true,
              currentRuleId: "existing-rm-rf-guard",
              draftRuleId: "block-force-push-main",
            },
          ],
        },
        currentPolicy,
        draftPolicy,
        examples,
      ),
    ).toBeNull();

    // Unknown draftRuleId on block
    expect(
      validateGuardPreviewResponse(
        {
          results: [
            {
              exampleId: examples[0].id,
              currentDecision: "allow",
              draftDecision: "block",
              changed: true,
              currentRuleId: null,
              draftRuleId: "arbitrary-unknown-rule",
            },
          ],
        },
        currentPolicy,
        draftPolicy,
        examples,
      ),
    ).toBeNull();
  });
});

describe("guard decision preview: runtime fixture agreement", () => {
  it("matches runtime fixture outcomes 1-for-1 across tool scoping, precedence, and actions", async () => {
    const currentPolicy: readonly CommandRegexSafetyRule[] = [
      {
        id: "warn-git-push",
        title: "Warn on git push",
        tool: "bash",
        matchType: "command_regex",
        pattern: "^git\\s+push\\b",
        action: "warn",
        failClosed: true,
      },
      {
        id: "approve-prod-deploy",
        title: "Require approval for prod deploy",
        tool: "any",
        matchType: "command_regex",
        pattern: "\\bdeploy\\s+--env=prod\\b",
        action: "require_approval",
        failClosed: true,
      },
      EXISTING_RM_RF_RULE,
    ];

    const draftRule = DRAFT_FORCE_PUSH_RULE;
    const draftPolicy = buildDraftPolicy(currentPolicy, draftRule);

    const runtimeFixtures: ReadonlyArray<{
      example: GuardPreviewExample;
      expectedCurrent: { decision: GuardDecision; ruleId: string | null };
      expectedDraft: { decision: GuardDecision; ruleId: string | null };
      expectedChanged: boolean;
    }> = [
      {
        // warn -> block (most restrictive wins: block > warn)
        example: { id: "fx-1", label: "Force push main", tool: "bash", command: "git push --force origin main" },
        expectedCurrent: { decision: "warn", ruleId: "warn-git-push" },
        expectedDraft: { decision: "block", ruleId: "block-force-push-main" },
        expectedChanged: true,
      },
      {
        // unchanged warn
        example: { id: "fx-2", label: "Normal push", tool: "bash", command: "git push origin feature" },
        expectedCurrent: { decision: "warn", ruleId: "warn-git-push" },
        expectedDraft: { decision: "warn", ruleId: "warn-git-push" },
        expectedChanged: false,
      },
      {
        // unchanged require_approval on non-bash tool (tool: "any" matches "write")
        example: { id: "fx-3", label: "Prod deploy via write", tool: "write", command: "deploy --env=prod" },
        expectedCurrent: { decision: "require_approval", ruleId: "approve-prod-deploy" },
        expectedDraft: { decision: "require_approval", ruleId: "approve-prod-deploy" },
        expectedChanged: false,
      },
      {
        // tool scoping: bash-only draft rule must NOT match a "read" tool example
        example: { id: "fx-4", label: "Read command text", tool: "read", command: "git push --force origin main" },
        expectedCurrent: { decision: "allow", ruleId: null },
        expectedDraft: { decision: "allow", ruleId: null },
        expectedChanged: false,
      },
      {
        // unchanged block
        example: { id: "fx-5", label: "Root rm -rf", tool: "bash", command: "rm -rf /var/tmp" },
        expectedCurrent: { decision: "block", ruleId: "existing-rm-rf-guard" },
        expectedDraft: { decision: "block", ruleId: "existing-rm-rf-guard" },
        expectedChanged: false,
      },
    ];

    const state = await evaluateGuardPreview(
      {
        matcherType: "command_regex",
        currentPolicy,
        draftRule,
        examples: runtimeFixtures.map((f) => f.example),
      },
      stubEvaluator,
    );
    expect(state.status).toBe("ready");
    if (state.status !== "ready") throw new Error("expected ready state");

    runtimeFixtures.forEach((fixture, idx) => {
      const directCurrent = evaluateCommandRegexPolicyStub(currentPolicy, fixture.example);
      const directDraft = evaluateCommandRegexPolicyStub(draftPolicy, fixture.example);
      expect(directCurrent).toEqual(fixture.expectedCurrent);
      expect(directDraft).toEqual(fixture.expectedDraft);

      const previewRow = state.results[idx];
      expect(previewRow.currentDecision).toBe(fixture.expectedCurrent.decision);
      expect(previewRow.draftDecision).toBe(fixture.expectedDraft.decision);
      expect(previewRow.changed).toBe(fixture.expectedChanged);
      expect(previewRow.currentRuleId).toBe(fixture.expectedCurrent.ruleId);
      expect(previewRow.draftRuleId).toBe(fixture.expectedDraft.ruleId);
    });
  });

  it("validates duplicate rule IDs against all associated actions regardless of policy order", async () => {
    const stubEvaluator = createStubGuardPreviewEvaluator();
    const blockRule: CommandRegexSafetyRule = {
      id: "shared-rule-id",
      title: "Block force push",
      tool: "bash",
      matchType: "command_regex",
      pattern: "git\\s+push\\s+--force",
      action: "block",
      failClosed: true,
    };
    const warnRule: CommandRegexSafetyRule = {
      id: "shared-rule-id",
      title: "Warn force push",
      tool: "bash",
      matchType: "command_regex",
      pattern: "git\\s+push\\s+--force",
      action: "warn",
      failClosed: true,
    };
    const unrelatedDraft: CommandRegexSafetyRule = {
      id: "unrelated-draft",
      title: "Unrelated",
      tool: "bash",
      matchType: "command_regex",
      pattern: "chmod\\s+777",
      action: "warn",
      failClosed: true,
    };
    const examples = [
      { id: "ex-1", label: "Force push", tool: "bash" as const, command: "git push --force origin main" },
    ];

    for (const currentPolicy of [
      [blockRule, warnRule],
      [warnRule, blockRule],
    ]) {
      const state = await evaluateGuardPreview(
        {
          matcherType: "command_regex",
          currentPolicy,
          draftRule: unrelatedDraft,
          examples,
        },
        stubEvaluator,
      );
      expect(state.status).toBe("ready");
      if (state.status === "ready") {
        expect(state.results[0].currentDecision).toBe("block");
        expect(state.results[0].currentRuleId).toBe("shared-rule-id");
      }
    }
  });

  it("extracts a command_regex rule from normalized templates and rejects non-command_regex drafts", () => {
    const forcePushTemplate = RULE_TEMPLATES.find((t) => t.id === "block-force-push-main")!;
    const validCommandRegex = normalizeAndValidateDraft("safety_rule", forcePushTemplate.draft);
    if (!validCommandRegex.ok) throw new Error("expected valid force-push template");
    expect(extractCommandRegexRule(validCommandRegex.normalized)).toMatchObject({
      id: "block-force-push-main",
      matchType: "command_regex",
      action: "block",
    });

    const pathGlobTemplate = RULE_TEMPLATES.find((t) => t.id === "protect-sensitive-paths")!;
    const validPathGlob = normalizeAndValidateDraft("safety_rule", pathGlobTemplate.draft);
    if (!validPathGlob.ok) throw new Error("expected valid path_glob template");
    expect(extractCommandRegexRule(validPathGlob.normalized)).toBeNull();
  });

  it("produces distinct request keys whenever currentPolicy, draftRule, or examples change", () => {
    const base: GuardPreviewRequest = {
      matcherType: "command_regex",
      currentPolicy: [EXISTING_RM_RF_RULE],
      draftRule: DRAFT_FORCE_PUSH_RULE,
      examples: FOUR_SCENARIO_EXAMPLES,
    };
    const key1 = buildGuardPreviewRequestKey(base);
    const key2 = buildGuardPreviewRequestKey({
      ...base,
      draftRule: { ...DRAFT_FORCE_PUSH_RULE, action: "warn" },
    });
    const key3 = buildGuardPreviewRequestKey({
      ...base,
      currentPolicy: [],
    });
    const key4 = buildGuardPreviewRequestKey({
      ...base,
      examples: FOUR_SCENARIO_EXAMPLES.slice(0, 1),
    });
    expect(new Set([key1, key2, key3, key4]).size).toBe(4);
  });
});

describe("guard decision preview: read-only & zero side-effects", () => {
  it("never mutates currentPolicy, draftRule, or examples, and never triggers onApprove", async () => {
    const frozenRule = Object.freeze({ ...EXISTING_RM_RF_RULE });
    const frozenPolicy = Object.freeze([frozenRule]);
    const frozenDraft = Object.freeze({ ...DRAFT_FORCE_PUSH_RULE });
    const frozenExamples = Object.freeze(FOUR_SCENARIO_EXAMPLES.map((ex) => Object.freeze({ ...ex })));
    const onApprove = vi.fn();

    const state = await evaluateGuardPreview(
      {
        matcherType: "command_regex",
        currentPolicy: frozenPolicy,
        draftRule: frozenDraft,
        examples: frozenExamples,
      },
      stubEvaluator,
    );
    expect(state.status).toBe("ready");
    expect(frozenPolicy).toHaveLength(1);

    const forcePushTemplate = RULE_TEMPLATES.find((t) => t.id === "block-force-push-main")!;
    const html = renderToStaticMarkup(
      <RuleBuilderPanel
        initialKind="safety_rule"
        initialRaw={templateToRawJson(forcePushTemplate)}
        currentSafetyRules={frozenPolicy}
        previewExamples={frozenExamples}
        onApprove={onApprove}
      />,
    );
    expect(html).toContain('data-testid="rb-guard-preview"');
    expect(onApprove).not.toHaveBeenCalled();
  });

  it("contains zero shell execution, filesystem writes, or raw HTML injection in guardPreview.ts", async () => {
    const mod = "node:fs";
    const fs = (await import(/* @vite-ignore */ mod)) as { readFileSync: (p: URL, enc: "utf8") => string };
    const src = fs.readFileSync(new URL("./guardPreview.ts", import.meta.url), "utf8");
    expect(src).not.toContain("child_process");
    expect(src).not.toContain("dangerouslySetInnerHTML");
    expect(src).not.toContain("writeFile");
    expect(src).not.toContain("execSync");
    expect(src).not.toContain("spawn(");
    expect(src).not.toMatch(/from "\.\.\/\.\.\/(App|styles|main)/);
  });
});

describe("guard decision preview: UI rendering", () => {
  it("renders 'Preview unavailable' with unconnected host reason when RuleBuilderPanel has no host evaluator", () => {
    const forcePushTemplate = RULE_TEMPLATES.find((t) => t.id === "block-force-push-main")!;
    const html = renderToStaticMarkup(
      <RuleBuilderPanel
        initialKind="safety_rule"
        initialRaw={templateToRawJson(forcePushTemplate)}
        currentSafetyRules={[EXISTING_RM_RF_RULE]}
        previewExamples={FOUR_SCENARIO_EXAMPLES}
      />,
    );

    expect(html).toContain('data-testid="rb-guard-preview" data-state="unavailable"');
    expect(html).toContain('data-testid="rb-guard-preview-unavailable"');
    expect(html).toContain("Preview unavailable");
    expect(html).toContain(HOST_EVALUATOR_UNCONNECTED_REASON);
    expect(html).not.toContain('data-testid="rb-guard-preview-list"');
  });

  it("renders 'Evaluating…' during initial render when a host evaluator is connected (no synchronous regex in render)", () => {
    const forcePushTemplate = RULE_TEMPLATES.find((t) => t.id === "block-force-push-main")!;
    const html = renderToStaticMarkup(
      <RuleBuilderPanel
        initialKind="safety_rule"
        initialRaw={templateToRawJson(forcePushTemplate)}
        currentSafetyRules={[EXISTING_RM_RF_RULE]}
        previewExamples={FOUR_SCENARIO_EXAMPLES}
        guardPreviewEvaluator={stubEvaluator}
      />,
    );

    expect(html).toContain('data-testid="rb-guard-preview" data-state="loading"');
    expect(html).toContain('data-testid="rb-guard-preview-loading"');
    expect(html).toContain("Evaluating…");
  });

  it("renders changed, unchanged allow, unchanged block, and separate current vs draft rule explanations in RuleBuilderPanelView", () => {
    const ready: GuardPreviewState = {
      status: "ready",
      matcherType: "command_regex",
      changedCount: 2,
      results: [
        {
          exampleId: "changed-allow-to-block",
          label: "Force-push to main",
          tool: "bash",
          command: "git push --force origin main",
          currentDecision: "allow",
          draftDecision: "block",
          changed: true,
          currentRuleId: null,
          draftRuleId: "block-force-push-main",
        },
        {
          exampleId: "changed-block-to-allow",
          label: "Recursive delete in /tmp",
          tool: "bash",
          command: "rm -rf /tmp/build-cache",
          currentDecision: "block",
          draftDecision: "allow",
          changed: true,
          currentRuleId: "existing-rm-rf-guard",
          draftRuleId: null,
        },
        {
          exampleId: "unchanged-allow",
          label: "Normal push to main",
          tool: "bash",
          command: "git push origin main",
          currentDecision: "allow",
          draftDecision: "allow",
          changed: false,
          currentRuleId: null,
          draftRuleId: null,
        },
        {
          exampleId: "unchanged-block",
          label: "Recursive delete in /etc",
          tool: "bash",
          command: "rm -rf /etc/hosts",
          currentDecision: "block",
          draftDecision: "block",
          changed: false,
          currentRuleId: "existing-rm-rf-guard",
          draftRuleId: "existing-rm-rf-guard",
        },
      ],
    };

    const html = renderView({ guardPreview: ready });
    expect(html).toContain('data-testid="rb-guard-preview" data-state="ready"');
    expect(html).toContain("2 decision changes");
    expect(html).toContain("Changed: allow → block");
    expect(html).toContain("Current: none (default allow) → Draft: block-force-push-main");
    expect(html).toContain("Changed: block → allow");
    expect(html).toContain("Current: existing-rm-rf-guard → Draft: none (default allow)");
    expect(html).toContain("Unchanged: allow");
    expect(html).toContain("Matched rule: none (default allow)");
    expect(html).toContain("Unchanged: block");
    expect(html).toContain("Matched rule: existing-rm-rf-guard");
    expect(html).toContain("No policy changes are written and no tools are executed.");
  });

  it("renders explicit 'Preview unavailable' state with no allow/block rows when evaluator fails", () => {
    const unavailable: GuardPreviewState = {
      status: "unavailable",
      reason: PREVIEW_UNAVAILABLE_REASON,
    };
    const html = renderView({ guardPreview: unavailable });
    expect(html).toContain('data-testid="rb-guard-preview" data-state="unavailable"');
    expect(html).toContain('data-testid="rb-guard-preview-unavailable"');
    expect(html).toContain("Preview unavailable");
    expect(html).not.toContain('data-testid="rb-guard-preview-list"');
    expect(html).not.toContain("Changed:");
    expect(html).not.toContain("Unchanged:");
  });

  it("shows unsupported notice for path_glob safety rules and omits preview for non-safety_rule kinds", () => {
    const pathGlobTemplate = RULE_TEMPLATES.find((t) => t.id === "protect-sensitive-paths")!;
    const globHtml = renderToStaticMarkup(
      <RuleBuilderPanel
        initialKind="safety_rule"
        initialRaw={templateToRawJson(pathGlobTemplate)}
      />,
    );
    expect(globHtml).toContain('data-testid="rb-guard-preview" data-state="unsupported"');
    expect(globHtml).toContain("command_regex");

    const fleetTemplate = RULE_TEMPLATES.find((t) => t.kind === "fleet_policy")!;
    const fleetHtml = renderToStaticMarkup(
      <RuleBuilderPanel
        initialKind="fleet_policy"
        initialRaw={templateToRawJson(fleetTemplate)}
      />,
    );
    expect(fleetHtml).not.toContain('data-testid="rb-guard-preview"');
  });

  it("escapes markup in preview commands and rule names", () => {
    const ready: GuardPreviewState = {
      status: "ready",
      matcherType: "command_regex",
      changedCount: 1,
      results: [
        {
          exampleId: "xss-check",
          label: "<b>label</b>",
          tool: "bash",
          command: '<script>alert("x")</script>',
          currentDecision: "allow",
          draftDecision: "block",
          changed: true,
          currentRuleId: null,
          draftRuleId: "<img src=x>",
        },
      ],
    };
    const html = renderView({ guardPreview: ready });
    expect(html).not.toContain("<script>");
    expect(html).not.toContain("<img");
    expect(html).toContain("&lt;script&gt;");
  });
});
