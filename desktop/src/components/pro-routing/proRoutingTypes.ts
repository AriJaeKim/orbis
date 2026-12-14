export type OffloadTarget = "local" | "remote-pool" | "colab" | "auto";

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
