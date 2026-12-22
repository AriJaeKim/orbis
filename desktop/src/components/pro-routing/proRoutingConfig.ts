import type {
  OffloadTarget,
  RoutingRule,
  FleetLimits,
  FleetLimitKey,
  FleetLimitFieldMeta,
  ProRoutingConfig,
  ProRoutingState,
  LimitValidationResult,
  ConfigValidationResult,
} from "./proRoutingTypes";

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
  "gemini-helium",
  "gpt-6.3-astra",
  "claude-opus-5-6",
  "claude-sonnet-5-6",
  "claude-fable-5-2",
  "gemini-hydrogen",
  "local-bonsai",
  "ollama",
  "colab-t4",
] as const;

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
