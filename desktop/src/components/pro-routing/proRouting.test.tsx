import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import {
  addCustomRule,
  applyDraft,
  createDefaultConfig,
  createDefaultLimits,
  createDefaultRules,
  createProRoutingState,
  DEFAULT_FLEET_LIMITS,
  deleteRule,
  discardDraft,
  evaluateRoute,
  FLEET_LIMIT_FIELDS,
  formatFallbackChain,
  formatLimit,
  isDirty,
  MAX_LIMIT_VALUE,
  parseFallbackChain,
  globMatches,
  getModelOptions,
  KNOWN_ROUTING_MODELS,
  moveFallbackModel,
  matchesTaskPattern,
  reorderRule,
  sortRulesByPriority,
  resetDefaults,
  toggleFallbackModel,
  UNLIMITED_LABEL,
  updateRule,
  validateConfig,
  validateLimitInput,
  type FleetLimitKey,
  type FleetLimits,
} from "./proRoutingModel";
import {
  limitsToRawInputs,
  ProRoutingPanel,
  ProRoutingPanelView,
  type ProRoutingPanelViewProps,
} from "./ProRoutingPanel";
import { ModelMultiSelect, ModelSelect } from "./ModelPickers";

const noop = () => undefined;

/// Returns the full opening tag carrying the given data-testid (attribute order independent).
function tagFor(html: string, testId: string): string {
  const match = html.match(new RegExp(`<[a-z]+[^>]*data-testid="${testId}"[^>]*>`));
  if (!match) {
    throw new Error(`No element with data-testid="${testId}"`);
  }
  return match[0];
}

function makeViewProps(
  overrides: Partial<ProRoutingPanelViewProps> = {},
): ProRoutingPanelViewProps {
  const state = createProRoutingState();
  return {
    draft: state.draft,
    committed: state.committed,
    limitInputs: limitsToRawInputs(state.draft.limits),
    limitInputErrors: {
      maxOpenPrs: null,
      maxConcurrentAgents: null,
      maxBacklogItems: null,
      maxQueueDepth: null,
      maxHourlyDelegates: null,
    },
    dryRunTask: "review",
    newRuleName: "",
    newRuleTaskMatch: "",
    newRulePrimaryProvider: "",
    newRuleFallbackChain: "",
    newRuleOffloadTarget: "auto",
    newRuleError: null,
    onApply: noop,
    onDiscard: noop,
    onResetDefaults: noop,
    onToggleRule: noop,
    onUpdateRuleField: noop,
    onReorderRule: noop,
    onDeleteRule: noop,
    onDryRunTaskChange: noop,
    onNewRuleChange: noop,
    onAddCustomRule: noop,
    onLimitInputChange: noop,
    onLimitUnlimitedToggle: noop,
    ...overrides,
  };
}

describe("FleetLimits: default Unlimited, formatting, and validation", () => {
  it("defaults every fleet limit field to null (Unlimited)", () => {
    const defaults = createDefaultLimits();
    expect(defaults).toEqual({
      maxOpenPrs: null,
      maxConcurrentAgents: null,
      maxBacklogItems: null,
      maxQueueDepth: null,
      maxHourlyDelegates: null,
    });
    expect(DEFAULT_FLEET_LIMITS).toEqual(defaults);
    for (const field of FLEET_LIMIT_FIELDS) {
      expect(defaults[field.key]).toBeNull();
      expect(formatLimit(defaults[field.key])).toBe(UNLIMITED_LABEL);
    }
  });

  it("formats null as Unlimited and positive integers as strings", () => {
    expect(formatLimit(null)).toBe("Unlimited");
    expect(formatLimit(1)).toBe("1");
    expect(formatLimit(25)).toBe("25");
    expect(formatLimit(100_000)).toBe("100000");
  });

  it("accepts null, empty string, 'unlimited', and valid integers 1..100000", () => {
    expect(validateLimitInput(null)).toEqual({ valid: true, value: null, error: null });
    expect(validateLimitInput(undefined)).toEqual({ valid: true, value: null, error: null });
    expect(validateLimitInput("")).toEqual({ valid: true, value: null, error: null });
    expect(validateLimitInput("   ")).toEqual({ valid: true, value: null, error: null });
    expect(validateLimitInput("unlimited")).toEqual({ valid: true, value: null, error: null });
    expect(validateLimitInput("Unlimited")).toEqual({ valid: true, value: null, error: null });
    expect(validateLimitInput("1")).toEqual({ valid: true, value: 1, error: null });
    expect(validateLimitInput("42")).toEqual({ valid: true, value: 42, error: null });
    expect(validateLimitInput(" 100000 ")).toEqual({
      valid: true,
      value: MAX_LIMIT_VALUE,
      error: null,
    });
    expect(validateLimitInput(1)).toEqual({ valid: true, value: 1, error: null });
    expect(validateLimitInput(MAX_LIMIT_VALUE)).toEqual({
      valid: true,
      value: MAX_LIMIT_VALUE,
      error: null,
    });
  });

  it("rejects 0, negative, NaN, float, non-numeric, Infinity, and >100000 inputs", () => {
    const invalidInputs: Array<string | number> = [
      0,
      "0",
      -1,
      "-1",
      "-42",
      Number.NaN,
      "NaN",
      1.5,
      "1.5",
      "0.5",
      "abc",
      "12px",
      Number.POSITIVE_INFINITY,
      Number.NEGATIVE_INFINITY,
      100_001,
      "100001",
    ];

    for (const bad of invalidInputs) {
      const res = validateLimitInput(bad);
      expect(res.valid, `Expected ${String(bad)} to be invalid`).toBe(false);
      expect(res.error).toBeTruthy();
    }
  });

  it("supports editing limits to positive numbers and back to Unlimited", () => {
    const state = createProRoutingState();
    const bounded = validateLimitInput("12");
    expect(bounded.valid).toBe(true);
    state.draft.limits.maxOpenPrs = bounded.value;
    expect(state.draft.limits.maxOpenPrs).toBe(12);
    expect(formatLimit(state.draft.limits.maxOpenPrs)).toBe("12");
    expect(isDirty(state.draft, state.committed)).toBe(true);

    const backToUnlimited = validateLimitInput("unlimited");
    expect(backToUnlimited.valid).toBe(true);
    state.draft.limits.maxOpenPrs = backToUnlimited.value;
    expect(state.draft.limits.maxOpenPrs).toBeNull();
    expect(formatLimit(state.draft.limits.maxOpenPrs)).toBe("Unlimited");
    expect(isDirty(state.draft, state.committed)).toBe(false);
  });
});

describe("Routing Rules: CRUD, priority ordering, and dry-run evaluateRoute", () => {
  it("provides editable & toggleable built-in rules that cannot be deleted", () => {
    const rules = createDefaultRules();
    expect(rules.length).toBeGreaterThanOrEqual(5);
    const review = rules.find((r) => r.id === "builtin-review");
    expect(review?.builtIn).toBe(true);

    // Built-in rule can be toggled and edited
    const edited = updateRule(rules, "builtin-review", {
      enabled: false,
      primaryProvider: "custom-model-v2",
      fallbackChain: ["codex"],
      offloadTarget: "local",
    });
    const editedReview = edited.find((r) => r.id === "builtin-review");
    expect(editedReview?.enabled).toBe(false);
    expect(editedReview?.primaryProvider).toBe("custom-model-v2");
    expect(editedReview?.fallbackChain).toEqual(["codex"]);
    expect(editedReview?.offloadTarget).toBe("local");
    expect(editedReview?.builtIn).toBe(true);

    // Built-in rule cannot be deleted
    const afterDeleteAttempt = deleteRule(edited, "builtin-review");
    expect(afterDeleteAttempt.some((r) => r.id === "builtin-review")).toBe(true);
  });

  it("adds, updates, reorders, and deletes custom rules", () => {
    let rules = createDefaultRules();
    const initialCount = rules.length;

    rules = addCustomRule(rules, {
      name: "Security Audit",
      taskMatch: "security-*, audit",
      primaryProvider: "claude-opus",
      fallbackChain: ["gemini-neon", "local-bonsai"],
      offloadTarget: "remote-pool",
    });
    expect(rules.length).toBe(initialCount + 1);
    const added = rules[rules.length - 1];
    expect(added.builtIn).toBe(false);
    expect(added.id).toBe("custom-security-audit");
    expect(added.priority).toBe(60);

    // Reorder up swaps priority with previous rule (builtin-docs at 50)
    rules = reorderRule(rules, added.id, "up");
    const moved = rules.find((r) => r.id === added.id)!;
    const docs = rules.find((r) => r.id === "builtin-docs")!;
    expect(moved.priority).toBe(50);
    expect(docs.priority).toBe(60);

    // Delete custom rule succeeds
    rules = deleteRule(rules, added.id);
    expect(rules.length).toBe(initialCount);
    expect(rules.some((r) => r.id === added.id)).toBe(false);
  });

  it("evaluates dry-run routes by priority, skips disabled rules, supports globs, and deduplicates chain", () => {
    let rules = createDefaultRules();

    // Exact built-in match
    const reviewRoute = evaluateRoute("review", rules);
    expect(reviewRoute.matched).toBe(true);
    expect(reviewRoute.matchedRule?.id).toBe("builtin-review");
    expect(reviewRoute.providerChain).toEqual(["claude-opus", "gemini-neon", "codex"]);
    expect(reviewRoute.offloadTarget).toBe("auto");

    // Add higher-priority custom glob rule overriding rust-core
    rules = addCustomRule(rules, {
      id: "custom-rust-fast",
      name: "Fast Rust Override",
      taskMatch: "rust-*",
      primaryProvider: "local-bonsai",
      fallbackChain: ["local-bonsai", "codex", "ollama"],
      offloadTarget: "local",
      priority: 5,
    });
    const rustRoute = evaluateRoute("rust-core", rules);
    expect(rustRoute.matched).toBe(true);
    expect(rustRoute.matchedRule?.id).toBe("custom-rust-fast");
    // Deduplicates repeated primaryProvider in fallbackChain
    expect(rustRoute.providerChain).toEqual(["local-bonsai", "codex", "ollama"]);
    expect(rustRoute.offloadTarget).toBe("local");

    // Disabling custom rule falls back to built-in rust-core
    rules = updateRule(rules, "custom-rust-fast", { enabled: false });
    const fallbackRust = evaluateRoute("rust-core", rules);
    expect(fallbackRust.matched).toBe(true);
    expect(fallbackRust.matchedRule?.id).toBe("builtin-rust-core");
    expect(fallbackRust.providerChain).toEqual(["codex", "claude-opus", "local-bonsai"]);

    // Unmatched & empty task kinds
    const unmatched = evaluateRoute("unknown-category", rules);
    expect(unmatched.matched).toBe(false);
    expect(unmatched.matchedRule).toBeNull();
    expect(unmatched.providerChain).toEqual([]);

    const empty = evaluateRoute("   ", rules);
    expect(empty.matched).toBe(false);
    expect(empty.providerChain).toEqual([]);
  });

  it("parses and formats fallback chains cleanly", () => {
    expect(parseFallbackChain(" codex, gemini-neon , , codex , ollama ")).toEqual([
      "codex",
      "gemini-neon",
      "ollama",
    ]);
    expect(formatFallbackChain(["codex", "ollama"])).toBe("codex, ollama");
  });

  it("matches globs without catastrophic backtracking on repeated wildcards", () => {
    const text = "a".repeat(5000);
    const start = Date.now();
    expect(globMatches("*a*a*a*a*a*a*x", text)).toBe(false);
    expect(globMatches("*a*a*a*a*a*a*a*a*a*a*b", `${text}c`)).toBe(false);
    expect(Date.now() - start).toBeLessThan(1000);
    expect(globMatches("*a*a*a*a*a*a*", text)).toBe(true);
    expect(globMatches("Review-*", "review-pr")).toBe(true);
    expect(globMatches("rev?ew", "review")).toBe(true);
    expect(globMatches("a.c", "abc")).toBe(false);
    expect(globMatches("sec(urity)*", "sec(urity)-scan")).toBe(true);
    expect(globMatches("**", "")).toBe(true);
    expect(globMatches("", "x")).toBe(false);
    expect(matchesTaskPattern("a".repeat(5000), "*a*a*a*a*a*a*x, a*")).toBe(true);
  });

  it("moves a rule exactly one position when priorities are tied", () => {
    const base = createDefaultRules();
    const tied = base.map((r, i) => (i < 3 ? { ...r, priority: 10 } : r));
    const ids = sortRulesByPriority(tied).map((r) => r.id);

    const down = reorderRule(tied, ids[0], "down");
    expect(sortRulesByPriority(down).map((r) => r.id)).toEqual([
      ids[1],
      ids[0],
      ...ids.slice(2),
    ]);
    expect(new Set(down.map((r) => r.priority)).size).toBe(down.length);

    const up = reorderRule(tied, ids[2], "up");
    expect(sortRulesByPriority(up).map((r) => r.id)).toEqual([
      ids[0],
      ids[2],
      ids[1],
      ...ids.slice(3),
    ]);

    // Repeated down moves advance one slot each
    const twice = reorderRule(down, ids[0], "down");
    expect(sortRulesByPriority(twice).map((r) => r.id).indexOf(ids[0])).toBe(2);
  });

  it("exposes a known model catalog and merges custom models into the option list", () => {
    expect(KNOWN_ROUTING_MODELS).toEqual([
      "claude-opus",
      "claude-sonnet",
      "codex",
      "gemini-neon",
      "gemini-helium",
      "gpt-6.3-astra",
      "claude-fable-5-2",
      "gemini-hydrogen",
      "local-bonsai",
      "ollama",
      "colab-t4",
    ]);
    expect(getModelOptions([])).toEqual([...KNOWN_ROUTING_MODELS]);
    expect(getModelOptions(["codex", " my-model ", "my-model", ""])).toEqual([
      ...KNOWN_ROUTING_MODELS,
      "my-model",
    ]);
  });

  it("toggles fallback models without mutating the input chain", () => {
    const chain = ["gemini-neon", "codex"];
    const added = toggleFallbackModel(chain, "ollama");
    expect(added).toEqual(["gemini-neon", "codex", "ollama"]);
    expect(chain).toEqual(["gemini-neon", "codex"]);

    expect(toggleFallbackModel(added, "gemini-neon")).toEqual(["codex", "ollama"]);
    expect(toggleFallbackModel(chain, "  custom-x ")).toEqual(["gemini-neon", "codex", "custom-x"]);
    expect(toggleFallbackModel(chain, "   ")).toEqual(chain);
    expect(toggleFallbackModel(chain, "   ")).not.toBe(chain);
  });

  it("reorders fallback models one slot and ignores edges or absent models", () => {
    const chain = ["a", "b", "c"];
    expect(moveFallbackModel(chain, "b", "up")).toEqual(["b", "a", "c"]);
    expect(moveFallbackModel(chain, "b", "down")).toEqual(["a", "c", "b"]);
    expect(moveFallbackModel(chain, "a", "up")).toEqual(chain);
    expect(moveFallbackModel(chain, "c", "down")).toEqual(chain);
    expect(moveFallbackModel(chain, "missing", "up")).toEqual(chain);
    expect(chain).toEqual(["a", "b", "c"]);
  });
});

describe("Lifecycle: structural isDirty, apply cloning, discard, and resetDefaults", () => {
  it("computes structural isDirty accurately for limits and rules", () => {
    const state = createProRoutingState();
    expect(isDirty(state.draft, state.committed)).toBe(false);

    // Mutate limit
    state.draft.limits.maxConcurrentAgents = 4;
    expect(isDirty(state.draft, state.committed)).toBe(true);

    // Revert limit back to null
    state.draft.limits.maxConcurrentAgents = null;
    expect(isDirty(state.draft, state.committed)).toBe(false);

    // Mutate fallback chain
    state.draft.rules[0].fallbackChain.push("ollama");
    expect(isDirty(state.draft, state.committed)).toBe(true);
  });

  it("clones draft on apply so subsequent draft mutations never mutate committed", () => {
    const state = createProRoutingState();
    state.draft.limits.maxOpenPrs = 15;
    state.draft.rules = addCustomRule(state.draft.rules, {
      name: "Custom Docs",
      taskMatch: "custom",
      primaryProvider: "ollama",
      fallbackChain: ["local-bonsai"],
      offloadTarget: "colab",
    });

    const applied = applyDraft(state);
    expect(applied.applied).toBe(true);
    expect(isDirty(applied.next.draft, applied.next.committed)).toBe(false);
    expect(applied.next.committed.limits.maxOpenPrs).toBe(15);

    // Mutate draft after apply and verify committed stays completely isolated
    applied.next.draft.limits.maxOpenPrs = 99;
    applied.next.draft.rules[0].fallbackChain.push("mutated-provider");
    expect(applied.next.committed.limits.maxOpenPrs).toBe(15);
    expect(applied.next.committed.rules[0].fallbackChain).not.toContain("mutated-provider");
  });

  it("refuses apply when config has invalid limits or rules", () => {
    const state = createProRoutingState();
    state.draft.limits.maxQueueDepth = 0;
    const res = applyDraft(state);
    expect(res.applied).toBe(false);
    expect(res.validation.valid).toBe(false);
    expect(res.validation.limitErrors.maxQueueDepth).toBeTruthy();
    expect(res.next.committed.limits.maxQueueDepth).toBeNull();

    const invalidRuleConfig = createDefaultConfig();
    invalidRuleConfig.rules[0].primaryProvider = "   ";
    const ruleCheck = validateConfig(invalidRuleConfig);
    expect(ruleCheck.valid).toBe(false);
    expect(ruleCheck.ruleErrors["builtin-review"]?.length).toBeGreaterThan(0);
  });

  it("discards draft back to committed and resetDefaults restores Unlimited limits + default rules", () => {
    let state = createProRoutingState();
    state.draft.limits.maxBacklogItems = 50;
    state.draft.limits.maxHourlyDelegates = 20;
    state.draft.rules = addCustomRule(state.draft.rules, {
      name: "Nightly",
      taskMatch: "nightly",
      primaryProvider: "local-bonsai",
    });

    const applied = applyDraft(state);
    expect(applied.applied).toBe(true);
    state = applied.next;

    // Make further uncommitted edits then discard
    state.draft.limits.maxOpenPrs = 5;
    expect(isDirty(state.draft, state.committed)).toBe(true);
    state = discardDraft(state);
    expect(isDirty(state.draft, state.committed)).toBe(false);
    expect(state.draft.limits.maxOpenPrs).toBeNull();
    expect(state.draft.limits.maxBacklogItems).toBe(50);

    // Reset to defaults stages Unlimited limits + default rules
    state = resetDefaults(state);
    expect(isDirty(state.draft, state.committed)).toBe(true);
    expect(state.draft.limits).toEqual(createDefaultLimits());
    expect(state.draft.rules).toEqual(createDefaultRules());
    // Committed remains untouched until Apply
    expect(state.committed.limits.maxBacklogItems).toBe(50);
  });
});

describe("ProRoutingPanel & ProRoutingPanelView SSR render tests", () => {
  it("renders default Unlimited fleet limits, routing rules, and dry-run evaluation", () => {
    const html = renderToStaticMarkup(<ProRoutingPanel />);
    expect(html).toContain("Pro Routing Rules &amp; Fleet Limits");
    expect(html).toContain("5/5 Limits Unlimited");
    expect(html).toContain("5/5 Rules Active");
    expect(html).toContain("Fleet Limits (Default: Unlimited)");

    // All 5 fleet limit cards default to Unlimited with checked toggle
    for (const field of FLEET_LIMIT_FIELDS) {
      expect(html).toContain(`data-testid="pr-limit-card-${field.key}"`);
      expect(html).toMatch(
        new RegExp(`data-testid="pr-limit-badge-${field.key}">Unlimited<`),
      );
      expect(html).toMatch(
        new RegExp(`data-testid="pr-limit-unlimited-${field.key}"[^>]*checked=""`),
      );
    }

    // Dry-run defaults to "review" -> claude-opus -> gemini-neon -> codex
    expect(html).toContain("Matched rule &quot;Code Review&quot;");
    expect(html).toContain("claude-opus");
    expect(html).toContain("gemini-neon");
    expect(html).toContain("codex");

    // Clean state disables Apply & Discard
    expect(html).toMatch(/data-testid="pro-routing-apply-btn"[^>]*disabled=""/);
    expect(html).toMatch(/data-testid="pro-routing-discard-btn"[^>]*disabled=""/);
  });

  it("renders controlled inputs, dirty banner enabled actions, custom rule delete button, and inline limit errors", () => {
    const state = createProRoutingState();
    state.draft.limits.maxOpenPrs = 8;
    state.draft.rules = addCustomRule(state.draft.rules, {
      id: "custom-qa",
      name: "QA Sweep",
      taskMatch: "qa-*",
      primaryProvider: "gemini-neon",
      fallbackChain: ["codex"],
      offloadTarget: "colab",
    });

    const limitInputs = limitsToRawInputs(state.draft.limits);
    limitInputs.maxQueueDepth = "1.5";

    const limitErrors: Record<FleetLimitKey, string | null> = {
      maxOpenPrs: null,
      maxConcurrentAgents: null,
      maxBacklogItems: null,
      maxQueueDepth: validateLimitInput("1.5").error,
      maxHourlyDelegates: null,
    };

    const html = renderToStaticMarkup(
      <ProRoutingPanelView
        {...makeViewProps({
          draft: state.draft,
          committed: state.committed,
          limitInputs,
          limitInputErrors: limitErrors,
          dryRunTask: "qa-smoke",
        })}
      />,
    );

    // Controlled input values rendered
    expect(html).toContain('value="8"');
    expect(html).toContain('value="1.5"');
    expect(html).toContain("Must be a whole integer (decimals are not allowed).");
    expect(html).toContain("Fix validation errors before applying changes");

    // Apply stays disabled while errors exist, Discard is enabled
    expect(html).toMatch(/data-testid="pro-routing-apply-btn"[^>]*disabled=""/);
    expect(html).not.toMatch(/data-testid="pro-routing-discard-btn"[^>]*disabled=""/);

    // Custom rule has Delete button; built-in rule does not
    expect(html).toContain('data-testid="pr-rule-delete-custom-qa"');
    expect(html).not.toContain('data-testid="pr-rule-delete-builtin-review"');

    // Dry-run matches custom-qa
    expect(html).toContain("Matched rule &quot;QA Sweep&quot;");
  });

  it("enables Apply Changes when dirty and all inputs are valid", () => {
    const state = createProRoutingState();
    state.draft.limits.maxConcurrentAgents = 6;

    const html = renderToStaticMarkup(
      <ProRoutingPanelView
        {...makeViewProps({
          draft: state.draft,
          committed: state.committed,
          limitInputs: limitsToRawInputs(state.draft.limits),
        })}
      />,
    );

    expect(html).toContain("Unsaved routing or limit changes");
    expect(html).toContain("4/5 Limits Unlimited");
    expect(html).not.toMatch(/data-testid="pro-routing-apply-btn"[^>]*disabled=""/);
    expect(html).not.toMatch(/data-testid="pro-routing-discard-btn"[^>]*disabled=""/);
  });

  it("renders initialConfig bounded limits cleanly on initial mount", () => {
    const customLimits: FleetLimits = {
      maxOpenPrs: 10,
      maxConcurrentAgents: null,
      maxBacklogItems: 250,
      maxQueueDepth: null,
      maxHourlyDelegates: 30,
    };
    const html = renderToStaticMarkup(
      <ProRoutingPanel initialConfig={{ limits: customLimits }} initialDryRunTask="rust-core" />,
    );
    expect(html).toContain("2/5 Limits Unlimited");
    expect(html).toContain('data-testid="pr-limit-badge-maxOpenPrs">10<');
    expect(html).toContain('data-testid="pr-limit-badge-maxConcurrentAgents">Unlimited<');
    expect(html).toContain("Matched rule &quot;Rust Core&quot;");
  });

  it("renders Primary Model as a select and the Fallback Chain as a closed checkbox dropdown", () => {
    const html = renderToStaticMarkup(<ProRoutingPanel />);
    const select = html.match(
      /<select[^>]*data-testid="pr-rule-primary-builtin-review"[^>]*>[\s\S]*?<\/select>/,
    );
    expect(select).not.toBeNull();
    for (const model of KNOWN_ROUTING_MODELS) {
      expect(select![0]).toContain(`<option value="${model}"`);
    }
    expect(select![0]).toContain("+ Custom model…");
    expect(select![0]).toMatch(/<option value="claude-opus" selected=""/);

    // Trigger shows selected pills and count; menu stays closed until opened
    expect(tagFor(html, "pr-rule-fallbacks-builtin-review-trigger")).toContain('aria-expanded="false"');
    expect(html).toContain('data-testid="pr-rule-fallbacks-builtin-review-count">2 selected<');
    expect(html).not.toContain('data-testid="pr-rule-fallbacks-builtin-review-menu"');
    expect(html).not.toContain("comma-separated");
  });

  it("renders an open fallback dropdown with checked/unchecked boxes, order buttons, and a custom input", () => {
    const html = renderToStaticMarkup(
      <ModelMultiSelect
        selected={["gemini-neon", "my-custom-model"]}
        onChange={noop}
        testId="ms"
        labelledBy="ms-label"
        defaultOpen
      />,
    );
    expect(tagFor(html, "ms-trigger")).toContain('aria-expanded="true"');
    expect(html).toContain('data-testid="ms-count">2 selected<');
    expect(html).toContain('data-testid="ms-menu"');

    // Checked: selected known + custom (appended after catalog); unchecked: others
    expect(tagFor(html, "ms-option-gemini-neon")).toContain('checked=""');
    expect(tagFor(html, "ms-option-my-custom-model")).toContain('checked=""');
    expect(tagFor(html, "ms-option-codex")).not.toContain('checked=""');
    for (const model of KNOWN_ROUTING_MODELS) {
      expect(html).toContain(`data-testid="ms-option-${model}"`);
    }

    // Reorder buttons only for selected items; first Up and last Down disabled
    expect(tagFor(html, "ms-up-gemini-neon")).toContain('disabled=""');
    expect(tagFor(html, "ms-down-gemini-neon")).not.toContain('disabled=""');
    expect(tagFor(html, "ms-down-my-custom-model")).toContain('disabled=""');
    expect(html).not.toContain('data-testid="ms-up-codex"');

    // "+ Custom model" input; Add disabled while empty
    expect(html).toContain('placeholder="+ Custom model"');
    expect(tagFor(html, "ms-custom-add")).toContain('disabled=""');
  });

  it("renders selected models first in exact chain order with 1-based position badges", () => {
    const chain = ["ollama", "my-custom-model", "claude-opus", "gemini-neon"];
    const html = renderToStaticMarkup(
      <ModelMultiSelect selected={chain} onChange={noop} testId="ms" labelledBy="l" defaultOpen />,
    );
    const order = [...html.matchAll(/data-testid="ms-option-([^"]+)"/g)].map((m) => m[1]);
    expect(order.slice(0, chain.length)).toEqual(chain);
    const unselected = order.slice(chain.length);
    expect(unselected).toEqual(KNOWN_ROUTING_MODELS.filter((m) => !chain.includes(m)));
    expect(unselected.length).toBeGreaterThan(0);
    chain.forEach((model, i) => {
      expect(html).toContain(`data-testid="ms-position-${model}">#${i + 1}<`);
    });
    expect(html).not.toContain('data-testid="ms-position-codex"');
  });

  it("exposes disclosure ARIA: no aria-haspopup, aria-expanded, aria-controls matching the menu id", () => {
    const closed = renderToStaticMarkup(
      <ModelMultiSelect selected={["codex"]} onChange={noop} testId="ms" labelledBy="l" />,
    );
    expect(tagFor(closed, "ms-trigger")).toContain('aria-expanded="false"');
    expect(tagFor(closed, "ms-trigger")).not.toContain("aria-haspopup");
    expect(tagFor(closed, "ms-trigger")).not.toContain("aria-controls");

    const open = renderToStaticMarkup(
      <ModelMultiSelect selected={["codex"]} onChange={noop} testId="ms" labelledBy="l" defaultOpen />,
    );
    const trigger = tagFor(open, "ms-trigger");
    expect(trigger).toContain('aria-expanded="true"');
    expect(trigger).not.toContain("aria-haspopup");
    const controls = /aria-controls="([^"]+)"/.exec(trigger)?.[1];
    expect(controls).toBeTruthy();
    expect(tagFor(open, "ms-menu")).toContain(`id="${controls}"`);
  });

  it("preserves an untrimmed custom primary model as the selected option", () => {
    const html = renderToStaticMarkup(
      <ModelSelect value="  my-private-llm " onChange={noop} testId="ps" labelledBy="l" />,
    );
    expect(html).toMatch(/<option value="  my-private-llm " selected="">/);
    expect(html).not.toMatch(/<option value="my-private-llm"/);
  });

  it("does not duplicate a catalog model when the stored value is padded", () => {
    const html = renderToStaticMarkup(
      <ModelSelect value="  codex " onChange={noop} testId="ps" labelledBy="l" />,
    );
    expect(html).toMatch(/<option value="  codex " selected="">/);
    expect(html.match(/<option value="codex"/g) ?? []).toHaveLength(0);
    expect(html.match(/<option value="[^"]*codex[^"]*"/g) ?? []).toHaveLength(1);
  });

  it("shows an empty-state trigger and collapses extra pills into a +N counter", () => {
    const empty = renderToStaticMarkup(
      <ModelMultiSelect selected={[]} onChange={noop} testId="ms" labelledBy="l" />,
    );
    expect(empty).toContain("None selected");
    expect(empty).toContain('data-testid="ms-count">0 selected<');

    const many = renderToStaticMarkup(
      <ModelMultiSelect
        selected={["claude-opus", "codex", "ollama", "colab-t4", "gemini-neon"]}
        onChange={noop}
        testId="ms"
        labelledBy="l"
      />,
    );
    expect(many).toContain('data-testid="ms-count">5 selected<');
    expect(many).toContain(">+2<");
    expect(many).not.toContain(">colab-t4<");
  });

  it("renders ModelSelect with a custom primary model preserved and an editable custom input", () => {
    const custom = renderToStaticMarkup(
      <ModelSelect value="my-private-llm" onChange={noop} testId="ps" labelledBy="l" />,
    );
    expect(custom).toMatch(/<option value="my-private-llm" selected="">/);
    expect(custom).not.toContain('data-testid="ps-custom-input"');

    const customMode = renderToStaticMarkup(
      <ModelSelect value="" onChange={noop} testId="ps" labelledBy="l" defaultCustom />,
    );
    expect(customMode).toMatch(/<option value="__custom__" selected="">/);
    expect(customMode).toContain('data-testid="ps-custom-input"');

    const placeholder = renderToStaticMarkup(
      <ModelSelect value="" onChange={noop} testId="ps" labelledBy="l" />,
    );
    expect(placeholder).toContain("Select a model…");
  });

  it("keeps custom models from a rule's fallback chain selectable in the panel", () => {
    const state = createProRoutingState();
    state.draft.rules = updateRule(state.draft.rules, "builtin-review", {
      fallbackChain: ["gemini-neon", "bespoke-llm"],
    });
    const html = renderToStaticMarkup(
      <ProRoutingPanelView
        {...makeViewProps({ draft: state.draft, committed: state.committed })}
      />,
    );
    expect(html).toContain('data-testid="pr-rule-fallbacks-builtin-review-count">2 selected<');
    expect(html).toContain(">bespoke-llm<");
  });
});
