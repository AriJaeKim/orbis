import { readStoredJson, writeStoredJson, type StorageLike } from "./storage";

export const PRO_SAFETY_STORAGE_KEY = "fw_desktop_pro_safety_cfg_v1";

export type SafetyItemCategory = "hook" | "rule";

export interface ProSafetyItemSpec {
  id: string;
  category: SafetyItemCategory;
  name: string;
  description: string;
  involves: readonly string[];
  defaultEnabled: boolean;
}

export const PRO_SAFETY_HOOKS: readonly ProSafetyItemSpec[] = [
  {
    id: "pre_tool_safety_guard",
    category: "hook",
    name: "Pre-Tool Safety Guard",
    description: "Validates destructive shell, file, and branch actions before tool execution.",
    involves: ["run_command", "rm -rf", "git push --force", "deploy --prod", "write_file"],
    defaultEnabled: true,
  },
  {
    id: "secret_pii_redaction_hook",
    category: "hook",
    name: "Secret & PII Redaction Hook",
    description: "Scrubs raw API keys, bearer tokens, and PII before logs or model context leave the host.",
    involves: ["env", "api_key", "bearer_token", ".env", "stdout/stderr", "audit_log"],
    defaultEnabled: true,
  },
  {
    id: "quota_pacing_gate_hook",
    category: "hook",
    name: "Quota & Pacing Gate Hook",
    description: "Checks provider usage budgets and hold windows before dispatching heavy agent runs.",
    involves: ["usage_status", "pace_status", "team_gate", "delegate_task"],
    defaultEnabled: true,
  },
  {
    id: "turn_tail_resource_meter_hook",
    category: "hook",
    name: "Turn-Tail Resource Meter Hook",
    description: "Samples host RAM, CPU, and free disk space at each turn boundary to throttle runaway builds.",
    involves: ["turn_complete", "ram_gate_pct", "cpu_gate_pct", "disk_free_gb"],
    defaultEnabled: true,
  },
  {
    id: "context_auto_compact_guard",
    category: "hook",
    name: "Context / Auto-Compact Guard",
    description: "Triggers safe compaction and writes a handoff summary before context saturation or clear.",
    involves: ["context_window", "auto_compact", "handoff_summary", "auto_clear"],
    defaultEnabled: true,
  },
] as const;

export const PRO_SAFETY_RULES: readonly ProSafetyItemSpec[] = [
  {
    id: "rule_block_prod_force_push",
    category: "rule",
    name: "Block Production & Main Force-Push",
    description: "Requires explicit operator confirmation before pushing main/master or deploying production.",
    involves: ["git push --force", "git push origin main", "deploy --prod"],
    defaultEnabled: true,
  },
  {
    id: "rule_worktree_isolation",
    category: "rule",
    name: "Require Worktree Isolation for Edits",
    description: "Keeps concurrent feature edits isolated in dedicated worktrees outside shared root checkouts.",
    involves: ["git worktree add", "git checkout", "edit_file"],
    defaultEnabled: true,
  },
  {
    id: "rule_block_recursive_delete",
    category: "rule",
    name: "Block Destructive Recursive Delete",
    description: "Prevents recursive deletion outside scratch folders and blocks junction traversal.",
    involves: ["rm -rf", "Remove-Item -Recurse", "rmdir /s", "junction_guard"],
    defaultEnabled: true,
  },
  {
    id: "rule_validate_untrusted_boundaries",
    category: "rule",
    name: "Validate Untrusted Input Boundaries",
    description: "Rejects malformed payloads and raw secrets at config, IPC, and storage boundaries.",
    involves: ["config.json", "ipc_invoke", "localStorage", "webhook_payload"],
    defaultEnabled: true,
  },
] as const;

export const ALL_PRO_SAFETY_ITEMS: readonly ProSafetyItemSpec[] = [
  ...PRO_SAFETY_HOOKS,
  ...PRO_SAFETY_RULES,
];

export interface ProSafetyConfig {
  masterDisableHooks: boolean;
  enabledById: Record<string, boolean>;
}

export function defaultProSafetyConfig(): ProSafetyConfig {
  const enabledById: Record<string, boolean> = {};
  for (const item of ALL_PRO_SAFETY_ITEMS) {
    enabledById[item.id] = item.defaultEnabled;
  }
  return {
    masterDisableHooks: false,
    enabledById,
  };
}

export function normalizeProSafetyConfig(raw?: Partial<ProSafetyConfig> | null): ProSafetyConfig {
  const defaults = defaultProSafetyConfig();
  if (!raw) return defaults;

  const rawMap = raw.enabledById && typeof raw.enabledById === "object" ? raw.enabledById : {};
  const enabledById: Record<string, boolean> = {};
  for (const item of ALL_PRO_SAFETY_ITEMS) {
    const val = rawMap[item.id];
    enabledById[item.id] = typeof val === "boolean" ? val : item.defaultEnabled;
  }

  return {
    masterDisableHooks: typeof raw.masterDisableHooks === "boolean" ? raw.masterDisableHooks : false,
    enabledById,
  };
}

export function loadProSafetyConfig(storage?: StorageLike | null): ProSafetyConfig {
  return normalizeProSafetyConfig(readStoredJson<ProSafetyConfig>(PRO_SAFETY_STORAGE_KEY, storage));
}

export function saveProSafetyConfig(config: ProSafetyConfig, storage?: StorageLike | null): boolean {
  return writeStoredJson(PRO_SAFETY_STORAGE_KEY, normalizeProSafetyConfig(config), storage);
}

export type ProSafetyAction =
  | { type: "toggle_item"; id: string; enabled?: boolean }
  | { type: "toggle_master_disable"; disabled?: boolean }
  | { type: "reset" };

export function reduceProSafetyConfig(state: ProSafetyConfig, action: ProSafetyAction): ProSafetyConfig {
  switch (action.type) {
    case "toggle_item": {
      if (!(action.id in state.enabledById)) return state;
      return {
        ...state,
        enabledById: {
          ...state.enabledById,
          [action.id]: action.enabled ?? !state.enabledById[action.id],
        },
      };
    }
    case "toggle_master_disable":
      return {
        ...state,
        masterDisableHooks: action.disabled ?? !state.masterDisableHooks,
      };
    case "reset":
      return defaultProSafetyConfig();
  }
}

export function formatInvolvesLine(involves: readonly string[]): string {
  return `Involves: ${involves.join(", ")}`;
}
