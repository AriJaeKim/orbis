// Pure model, validation, dry-run route evaluation, and draft/commit lifecycle
// for Desktop Pro Routing Rules & Editable Fleet Limits.

export type OffloadTarget = "local" | "remote-pool" | "colab" | "auto";

export const OFFLOAD_TARGETS: readonly OffloadTarget[] = [
  "local",
  "remote-pool",
  "colab",
  "auto",
] as const;

export const OFFLOAD_TARGET_LABELS: Readonly<Record<OffloadTarget, string>> = {
  local: "Local machine",
  "remote-pool": "Remote pool",
  colab: "Colab GPU",
  auto: "Auto (policy)",
};

/// Catalog of models offered in the Primary Model select and the Fallback Chain checkbox dropdown.
export const KNOWN_ROUTING_MODELS: readonly string[] = [
  "claude-opus",
  "claude-sonnet",
  "codex",
  "gemini-neon",
  "gemini-hydrogen",
  "local-bonsai",
  "ollama",
  "colab-t4",
] as const;

export interface RoutingRule {
  id: string;
  enabled: boolean;
  name: string;
  taskMatch: string;
  primaryProvider: string;
  fallbackChain: string[];
  offloadTarget: OffloadTarget;
  priority: number;
  builtIn: boolean;
}

export interface FleetLimits {
  maxOpenPrs: number | null;
  maxConcurrentAgents: number | null;
  maxBacklogItems: number | null;
  maxQueueDepth: number | null;
  maxHourlyDelegates: number | null;
}

export type FleetLimitKey = keyof FleetLimits;

export interface FleetLimitFieldMeta {
  key: FleetLimitKey;
  label: string;
  description: string;
}

export const FLEET_LIMIT_FIELDS: readonly FleetLimitFieldMeta[] = [
  {
    key: "maxOpenPrs",
    label: "Max Open PRs",
    description: "Concurrent open pull requests managed by the fleet.",
  },
  {
    key: "maxConcurrentAgents",
    label: "Max Concurrent Agents",
    description: "Parallel worker agents running at the same time.",
  },
  {
    key: "maxBacklogItems",
    label: "Max Backlog Items",
    description: "Maximum queued backlog tasks accepted for dispatch.",
  },
  {
    key: "maxQueueDepth",
    label: "Max Queue Depth",
    description: "Maximum pending entries in the verification / gate queue.",
  },
  {
    key: "maxHourlyDelegates",
    label: "Max Hourly Delegates",
    description: "Maximum delegated worker launches per rolling hour.",
  },
] as const;

export const UNLIMITED_LABEL = "Unlimited";
export const MIN_LIMIT_VALUE = 1;
export const MAX_LIMIT_VALUE = 100_000;

export const DEFAULT_FLEET_LIMITS: Readonly<FleetLimits> = {
  maxOpenPrs: null,
  maxConcurrentAgents: null,
  maxBacklogItems: null,
  maxQueueDepth: null,
  maxHourlyDelegates: null,
};

export const DEFAULT_ROUTING_RULES: readonly RoutingRule[] = [
  {
    id: "builtin-review",
    enabled: true,
    name: "Code Review",
    taskMatch: "review",
    primaryProvider: "claude-opus",
    fallbackChain: ["gemini-neon", "codex"],
    offloadTarget: "auto",
    priority: 10,
    builtIn: true,
  },
  {
    id: "builtin-rust-core",
    enabled: true,
    name: "Rust Core",
    taskMatch: "rust-core",
    primaryProvider: "codex",
    fallbackChain: ["claude-opus", "local-bonsai"],
    offloadTarget: "local",
    priority: 20,
    builtIn: true,
  },
  {
    id: "builtin-ui-polish",
    enabled: true,
    name: "UI Polish",
    taskMatch: "ui-polish",
    primaryProvider: "gemini-neon",
    fallbackChain: ["claude-opus", "codex"],
    offloadTarget: "auto",
    priority: 30,
    builtIn: true,
  },
  {
    id: "builtin-heavy-verify",
    enabled: true,
    name: "Heavy Verification",
    taskMatch: "heavy-verify",
    primaryProvider: "local-bonsai",
    fallbackChain: ["ollama", "codex"],
    offloadTarget: "remote-pool",
    priority: 40,
    builtIn: true,
  },
  {
    id: "builtin-docs",
    enabled: true,
    name: "Docs & Triage",
    taskMatch: "docs",
    primaryProvider: "ollama",
    fallbackChain: ["local-bonsai", "gemini-neon"],
    offloadTarget: "colab",
    priority: 50,
    builtIn: true,
  },
];

export interface ProRoutingConfig {
  rules: RoutingRule[];
  limits: FleetLimits;
}

export interface ProRoutingState {
  committed: ProRoutingConfig;
  draft: ProRoutingConfig;
}

export type LimitValidationResult =
  | { valid: true; value: number | null; error: null }
  | { valid: false; value: null; error: string };

export interface ConfigValidationResult {
  valid: boolean;
  limitErrors: Record<FleetLimitKey, string | null>;
  ruleErrors: Record<string, string[]>;
}

export interface RouteEvaluationResult {
  taskKind: string;
  matched: boolean;
  matchedRule: RoutingRule | null;
  providerChain: string[];
  offloadTarget: OffloadTarget | null;
  reason: string;
}

export interface NewCustomRuleInput {
  id?: string;
  enabled?: boolean;
  name: string;
  taskMatch: string;
  primaryProvider: string;
  fallbackChain?: string[];
  offloadTarget?: OffloadTarget;
  priority?: number;
}

export function cloneRule(rule: RoutingRule): RoutingRule {
  return {
    ...rule,
    fallbackChain: [...rule.fallbackChain],
  };
}

export function cloneLimits(limits: FleetLimits): FleetLimits {
  return {
    maxOpenPrs: limits.maxOpenPrs,
    maxConcurrentAgents: limits.maxConcurrentAgents,
    maxBacklogItems: limits.maxBacklogItems,
    maxQueueDepth: limits.maxQueueDepth,
    maxHourlyDelegates: limits.maxHourlyDelegates,
  };
}

export function cloneConfig(config: ProRoutingConfig): ProRoutingConfig {
  return {
    rules: config.rules.map(cloneRule),
    limits: cloneLimits(config.limits),
  };
}

export function createDefaultLimits(): FleetLimits {
  return cloneLimits(DEFAULT_FLEET_LIMITS);
}

export function createDefaultRules(): RoutingRule[] {
  return DEFAULT_ROUTING_RULES.map(cloneRule);
}

export function createDefaultConfig(): ProRoutingConfig {
  return {
    rules: createDefaultRules(),
    limits: createDefaultLimits(),
  };
}

export function createProRoutingState(initial?: Partial<ProRoutingConfig>): ProRoutingState {
  const base: ProRoutingConfig = {
    rules: initial?.rules ? initial.rules.map(cloneRule) : createDefaultRules(),
    limits: initial?.limits ? cloneLimits(initial.limits) : createDefaultLimits(),
  };
  return {
    committed: cloneConfig(base),
    draft: cloneConfig(base),
  };
}

export function formatLimit(val: number | null): string {
  if (val === null) {
    return UNLIMITED_LABEL;
  }
  return String(val);
}

export function validateLimitInput(raw: string | number | null | undefined): LimitValidationResult {
  if (raw === null || raw === undefined) {
    return { valid: true, value: null, error: null };
  }

  if (typeof raw === "string") {
    const trimmed = raw.trim();
    if (trimmed === "" || trimmed.toLowerCase() === "unlimited") {
      return { valid: true, value: null, error: null };
    }
    if (/^[+-]?\d+\.\d+$/.test(trimmed)) {
      return {
        valid: false,
        value: null,
        error: "Must be a whole integer (decimals are not allowed).",
      };
    }
    if (!/^[+-]?\d+$/.test(trimmed)) {
      return {
        valid: false,
        value: null,
        error: `Must be a positive integer (${MIN_LIMIT_VALUE}–${MAX_LIMIT_VALUE}) or Unlimited.`,
      };
    }
    const parsed = Number(trimmed);
    if (!Number.isSafeInteger(parsed)) {
      return {
        valid: false,
        value: null,
        error: `Must be a positive integer (${MIN_LIMIT_VALUE}–${MAX_LIMIT_VALUE}) or Unlimited.`,
      };
    }
    if (parsed < MIN_LIMIT_VALUE) {
      return {
        valid: false,
        value: null,
        error: `Limit must be at least ${MIN_LIMIT_VALUE} (or Unlimited).`,
      };
    }
    if (parsed > MAX_LIMIT_VALUE) {
      return {
        valid: false,
        value: null,
        error: `Limit cannot exceed ${MAX_LIMIT_VALUE}.`,
      };
    }
    return { valid: true, value: parsed, error: null };
  }

  if (typeof raw === "number") {
    if (!Number.isFinite(raw) || Number.isNaN(raw)) {
      return {
        valid: false,
        value: null,
        error: `Must be a finite positive integer (${MIN_LIMIT_VALUE}–${MAX_LIMIT_VALUE}) or Unlimited.`,
      };
    }
    if (!Number.isInteger(raw)) {
      return {
        valid: false,
        value: null,
        error: "Must be a whole integer (decimals are not allowed).",
      };
    }
    if (raw < MIN_LIMIT_VALUE) {
      return {
        valid: false,
        value: null,
        error: `Limit must be at least ${MIN_LIMIT_VALUE} (or Unlimited).`,
      };
    }
    if (raw > MAX_LIMIT_VALUE) {
      return {
        valid: false,
        value: null,
        error: `Limit cannot exceed ${MAX_LIMIT_VALUE}.`,
      };
    }
    return { valid: true, value: raw, error: null };
  }

  return {
    valid: false,
    value: null,
    error: `Must be a positive integer (${MIN_LIMIT_VALUE}–${MAX_LIMIT_VALUE}) or Unlimited.`,
  };
}

export function validateLimits(limits: FleetLimits): Record<FleetLimitKey, string | null> {
  return {
    maxOpenPrs: validateLimitInput(limits.maxOpenPrs).error,
    maxConcurrentAgents: validateLimitInput(limits.maxConcurrentAgents).error,
    maxBacklogItems: validateLimitInput(limits.maxBacklogItems).error,
    maxQueueDepth: validateLimitInput(limits.maxQueueDepth).error,
    maxHourlyDelegates: validateLimitInput(limits.maxHourlyDelegates).error,
  };
}

export function isOffloadTarget(value: string): value is OffloadTarget {
  return (OFFLOAD_TARGETS as readonly string[]).includes(value);
}

export function validateRule(rule: RoutingRule): string[] {
  const errors: string[] = [];
  if (!rule.id.trim()) {
    errors.push("Rule ID is required.");
  }
  if (!rule.name.trim()) {
    errors.push("Rule name is required.");
  }
  if (!rule.taskMatch.trim()) {
    errors.push("Task match pattern is required.");
  }
  if (!rule.primaryProvider.trim()) {
    errors.push("Primary provider/model is required.");
  }
  if (!Number.isFinite(rule.priority) || !Number.isInteger(rule.priority)) {
    errors.push("Priority must be an integer.");
  }
  if (!isOffloadTarget(rule.offloadTarget)) {
    errors.push("Offload target must be local, remote-pool, colab, or auto.");
  }
  return errors;
}

export function validateConfig(config: ProRoutingConfig): ConfigValidationResult {
  const limitErrors = validateLimits(config.limits);
  const ruleErrors: Record<string, string[]> = {};
  let valid = Object.values(limitErrors).every((err) => err === null);

  for (const rule of config.rules) {
    const errs = validateRule(rule);
    if (errs.length > 0) {
      ruleErrors[rule.id] = errs;
      valid = false;
    }
  }

  return { valid, limitErrors, ruleErrors };
}

export function parseFallbackChain(raw: string): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const part of raw.split(",")) {
    const trimmed = part.trim();
    if (!trimmed || seen.has(trimmed)) {
      continue;
    }
    seen.add(trimmed);
    out.push(trimmed);
  }
  return out;
}

export function formatFallbackChain(chain: readonly string[]): string {
  return chain.join(", ");
}

export function sortRulesByPriority(rules: readonly RoutingRule[]): RoutingRule[] {
  return rules
    .map((rule, index) => ({ rule, index }))
    .sort((a, b) => a.rule.priority - b.rule.priority || a.index - b.index)
    .map((entry) => entry.rule);
}

function slugifyId(text: string): string {
  const slug = text
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "");
  return slug || "rule";
}

export function addCustomRule(
  rules: readonly RoutingRule[],
  input: NewCustomRuleInput,
): RoutingRule[] {
  const existingIds = new Set(rules.map((r) => r.id));
  const baseId = input.id?.trim() || `custom-${slugifyId(input.name || input.taskMatch)}`;
  let id = baseId;
  let counter = 2;
  while (existingIds.has(id)) {
    id = `${baseId}-${counter}`;
    counter += 1;
  }

  const maxPriority = rules.reduce((max, r) => (r.priority > max ? r.priority : max), 0);
  const nextRule: RoutingRule = {
    id,
    enabled: input.enabled ?? true,
    name: input.name.trim(),
    taskMatch: input.taskMatch.trim(),
    primaryProvider: input.primaryProvider.trim(),
    fallbackChain: [...(input.fallbackChain ?? [])],
    offloadTarget: input.offloadTarget ?? "auto",
    priority:
      input.priority !== undefined && Number.isInteger(input.priority)
        ? input.priority
        : maxPriority + 10,
    builtIn: false,
  };

  return [...rules.map(cloneRule), nextRule];
}

export function updateRule(
  rules: readonly RoutingRule[],
  id: string,
  patch: Partial<Omit<RoutingRule, "id" | "builtIn">>,
): RoutingRule[] {
  return rules.map((rule) => {
    if (rule.id !== id) {
      return cloneRule(rule);
    }
    return {
      ...rule,
      ...patch,
      id: rule.id,
      builtIn: rule.builtIn,
      fallbackChain: patch.fallbackChain ? [...patch.fallbackChain] : [...rule.fallbackChain],
    };
  });
}

export function deleteRule(rules: readonly RoutingRule[], id: string): RoutingRule[] {
  const target = rules.find((r) => r.id === id);
  if (!target || target.builtIn) {
    return rules.map(cloneRule);
  }
  return rules.filter((r) => r.id !== id).map(cloneRule);
}

export function reorderRule(
  rules: readonly RoutingRule[],
  id: string,
  direction: "up" | "down",
): RoutingRule[] {
  const sorted = sortRulesByPriority(rules).map(cloneRule);
  const idx = sorted.findIndex((r) => r.id === id);
  if (idx === -1) {
    return sorted;
  }
  const targetIdx = direction === "up" ? idx - 1 : idx + 1;
  if (targetIdx < 0 || targetIdx >= sorted.length) {
    return sorted;
  }

  const current = sorted[idx];
  const neighbor = sorted[targetIdx];
  if (current.priority === neighbor.priority) {
    // Tied priorities: swap the array positions, then renormalize to strictly
    // sequential priorities so the move is exactly one position.
    sorted[idx] = neighbor;
    sorted[targetIdx] = current;
    return sorted.map((rule, position) => ({
      ...rule,
      priority: (position + 1) * PRIORITY_STEP,
    }));
  }

  const tmp = current.priority;
  current.priority = neighbor.priority;
  neighbor.priority = tmp;
  sorted[idx] = neighbor;
  sorted[targetIdx] = current;
  return sorted;
}

const PRIORITY_STEP = 10;

/// Case-insensitive glob matcher (`*` = any run, `?` = any one char) using an
/// iterative two-pointer walk with single-star backtracking: no regex, no
/// catastrophic backtracking, worst case O(text * pattern) with constant memory.
export function globMatches(pattern: string, text: string): boolean {
  const p = pattern.toLowerCase();
  const t = text.toLowerCase();
  let pi = 0;
  let ti = 0;
  let starIdx = -1;
  let matchIdx = 0;
  while (ti < t.length) {
    if (pi < p.length && p[pi] === "*") {
      starIdx = pi;
      matchIdx = ti;
      pi += 1;
    } else if (pi < p.length && (p[pi] === "?" || p[pi] === t[ti])) {
      pi += 1;
      ti += 1;
    } else if (starIdx !== -1) {
      pi = starIdx + 1;
      matchIdx += 1;
      ti = matchIdx;
    } else {
      return false;
    }
  }
  while (pi < p.length && p[pi] === "*") {
    pi += 1;
  }
  return pi === p.length;
}

/// Known catalog models first, then any custom models already selected (deduplicated, trimmed).
export function getModelOptions(selected: readonly string[]): string[] {
  const out = [...KNOWN_ROUTING_MODELS];
  const seen = new Set(out);
  for (const raw of selected) {
    const model = raw.trim();
    if (model && !seen.has(model)) {
      seen.add(model);
      out.push(model);
    }
  }
  return out;
}

/// Adds the model to the end of the chain, or removes it when already present. Never mutates `chain`.
export function toggleFallbackModel(chain: readonly string[], model: string): string[] {
  const trimmed = model.trim();
  if (!trimmed) {
    return [...chain];
  }
  return chain.includes(trimmed) ? chain.filter((m) => m !== trimmed) : [...chain, trimmed];
}

/// Moves a model one slot earlier/later in the chain (no-op at the edges or when absent).
export function moveFallbackModel(
  chain: readonly string[],
  model: string,
  direction: "up" | "down",
): string[] {
  const next = [...chain];
  const from = next.indexOf(model);
  const to = direction === "up" ? from - 1 : from + 1;
  if (from < 0 || to < 0 || to >= next.length) {
    return next;
  }
  [next[from], next[to]] = [next[to], next[from]];
  return next;
}

export function matchesTaskPattern(taskKind: string, taskMatch: string): boolean {
  const normalizedTask = taskKind.trim().toLowerCase();
  if (!normalizedTask) {
    return false;
  }
  const tokens = taskMatch
    .split(",")
    .map((t) => t.trim())
    .filter(Boolean);
  for (const token of tokens) {
    if (globMatches(token, normalizedTask)) {
      return true;
    }
  }
  return false;
}

export function evaluateRoute(
  taskKind: string,
  rules: readonly RoutingRule[],
): RouteEvaluationResult {
  const trimmedTask = taskKind.trim();
  if (!trimmedTask) {
    return {
      taskKind: "",
      matched: false,
      matchedRule: null,
      providerChain: [],
      offloadTarget: null,
      reason: "Enter a task kind or tag to evaluate routing.",
    };
  }

  const ordered = sortRulesByPriority(rules).filter((r) => r.enabled);
  const matched = ordered.find((rule) => matchesTaskPattern(trimmedTask, rule.taskMatch));

  if (!matched) {
    return {
      taskKind: trimmedTask,
      matched: false,
      matchedRule: null,
      providerChain: [],
      offloadTarget: null,
      reason: `No enabled routing rule matched "${trimmedTask}".`,
    };
  }

  const providerChain: string[] = [];
  const seen = new Set<string>();
  for (const candidate of [matched.primaryProvider, ...matched.fallbackChain]) {
    const normalized = candidate.trim();
    if (!normalized || seen.has(normalized)) {
      continue;
    }
    seen.add(normalized);
    providerChain.push(normalized);
  }

  return {
    taskKind: trimmedTask,
    matched: true,
    matchedRule: cloneRule(matched),
    providerChain,
    offloadTarget: matched.offloadTarget,
    reason: `Matched rule "${matched.name}" (priority ${matched.priority}, pattern "${matched.taskMatch}").`,
  };
}

function rulesEqual(a: readonly RoutingRule[], b: readonly RoutingRule[]): boolean {
  if (a.length !== b.length) {
    return false;
  }
  for (let i = 0; i < a.length; i += 1) {
    const ra = a[i];
    const rb = b[i];
    if (
      ra.id !== rb.id ||
      ra.enabled !== rb.enabled ||
      ra.name !== rb.name ||
      ra.taskMatch !== rb.taskMatch ||
      ra.primaryProvider !== rb.primaryProvider ||
      ra.offloadTarget !== rb.offloadTarget ||
      ra.priority !== rb.priority ||
      ra.builtIn !== rb.builtIn ||
      ra.fallbackChain.length !== rb.fallbackChain.length
    ) {
      return false;
    }
    for (let j = 0; j < ra.fallbackChain.length; j += 1) {
      if (ra.fallbackChain[j] !== rb.fallbackChain[j]) {
        return false;
      }
    }
  }
  return true;
}

function limitsEqual(a: FleetLimits, b: FleetLimits): boolean {
  return (
    a.maxOpenPrs === b.maxOpenPrs &&
    a.maxConcurrentAgents === b.maxConcurrentAgents &&
    a.maxBacklogItems === b.maxBacklogItems &&
    a.maxQueueDepth === b.maxQueueDepth &&
    a.maxHourlyDelegates === b.maxHourlyDelegates
  );
}

export function configsEqual(a: ProRoutingConfig, b: ProRoutingConfig): boolean {
  return limitsEqual(a.limits, b.limits) && rulesEqual(a.rules, b.rules);
}

export function isDirty(draft: ProRoutingConfig, committed: ProRoutingConfig): boolean {
  return !configsEqual(draft, committed);
}

export function applyDraft(state: ProRoutingState): {
  next: ProRoutingState;
  applied: boolean;
  validation: ConfigValidationResult;
} {
  const validation = validateConfig(state.draft);
  if (!validation.valid) {
    return { next: state, applied: false, validation };
  }
  const snapshot = cloneConfig(state.draft);
  return {
    next: {
      committed: cloneConfig(snapshot),
      draft: cloneConfig(snapshot),
    },
    applied: true,
    validation,
  };
}

export function discardDraft(state: ProRoutingState): ProRoutingState {
  return {
    committed: cloneConfig(state.committed),
    draft: cloneConfig(state.committed),
  };
}

export function resetDefaults(state: ProRoutingState): ProRoutingState {
  return {
    committed: cloneConfig(state.committed),
    draft: createDefaultConfig(),
  };
}
