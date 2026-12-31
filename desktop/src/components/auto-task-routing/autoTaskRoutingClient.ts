import { V1_ROUTES } from "../../generated/v1-client";
import { invoke } from "@tauri-apps/api/core";
import { isLiveTauri } from "../../api";
import { browserDaemonFetchJson } from "../../browserDaemonTransport";

export const taskTiers = ["light", "standard", "complex"] as const;
export type TaskTier = typeof taskTiers[number];
export type Effort = "low" | "medium" | "high";
export const effortsByTier: Record<TaskTier, Effort[]> = {
  light: ["low"],
  standard: ["low", "medium"],
  complex: ["low", "medium", "high"],
};

export interface RoutingRule {
  id: string;
  label: string;
  tier: TaskTier;
  model: string;
  effort: Effort;
  match_keywords: string[];
  enabled: boolean;
}

export type StoredRule = RoutingRule | { id: string; task_match: string; [key: string]: unknown };

export function isProRule(rule: StoredRule): rule is Exclude<StoredRule, RoutingRule> {
  return !!rule && typeof rule === "object" && "task_match" in rule;
}

export interface RoutingSettings {
  toggles: { auto_routing_rules: StoredRule[] };
  auto_routing_models: Record<TaskTier, string[]>;
}

export interface RoutingClient {
  load: () => Promise<RoutingSettings>;
  save: (rules: StoredRule[]) => Promise<RoutingSettings>;
}

async function request(rules?: StoredRule[]): Promise<RoutingSettings> {
  const payload = rules && { auto_routing_rules: rules };
  const response = isLiveTauri()
    ? await (payload
      ? invoke<RoutingSettings>("daemon_patch_toggles", { payload })
      : invoke<RoutingSettings>("daemon_get_toggles"))
    : await browserDaemonFetchJson({
      path: payload ? V1_ROUTES.patchToggles : V1_ROUTES.getToggles,
      method: payload ? "PATCH" : "GET",
      body: payload,
    }) as unknown as RoutingSettings;

  if (!Array.isArray(response.toggles?.auto_routing_rules)
      || !taskTiers.every((tier) => Array.isArray(response.auto_routing_models?.[tier]))) {
    throw new Error("This daemon does not provide Auto-Mode Task Routing settings.");
  }
  return response;
}

export const autoTaskRoutingClient: RoutingClient = {
  load: () => request(),
  save: (rules) => request(rules),
};
