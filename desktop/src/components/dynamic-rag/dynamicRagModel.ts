/**
 * Dynamic RAG Mode (Auto + Mix-and-Match) pure state model, validation, and localStorage persistence.
 *
 * Supports:
 * - Global routing mode: Auto (task-aware), Mix-and-Match (composable engine checkboxes), or Off
 * - 8 composable RAG engines (Symbol/AST, Docs/Specs, Thread History, Git Diff/PR,
 *   Test Receipts, Hybrid Embeddings, Federated Peer, Custom Sources)
 * - Editable & custom-creatable user Custom Sources (folder, SQLite index, or local endpoint)
 * - Editable & custom-creatable per-project overrides (Inherit, Auto, Mix-and-Match, or Off)
 * - Strict untrusted-input sanitization and bounded budget constants (KV-cache safe user-turn tail injection)
 */

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

export const DYNAMIC_RAG_STORAGE_KEY = "fw_dynamic_rag_config_v1";
export const DYNAMIC_RAG_CARD_ID = "dynamic-rag-settings";

/** Bounded prompt-stage RAG limits (mirrors rag-pipeline-wiring-spec.md). */
export const DEFAULT_MAX_INJECT_BYTES = 6144;
export const MIN_INJECT_BYTES = 512;
export const MAX_INJECT_BYTES_LIMIT = 32768;
export const DEFAULT_STAGE_TIMEOUT_MS = 1500;
export const MIN_STAGE_TIMEOUT_MS = 250;
export const MAX_STAGE_TIMEOUT_MS = 10000;

export const MAX_CUSTOM_SOURCES = 24;
export const MAX_PROJECT_OVERRIDES = 32;
export const MAX_LABEL_LENGTH = 64;
export const MAX_TARGET_LENGTH = 260;

export const RAG_MODES = ["auto", "mix", "off"] as const;
export type RagRoutingMode = (typeof RAG_MODES)[number];
export type ActiveRagRoutingMode = "auto" | "mix";

export const PROJECT_OVERRIDE_MODES = ["inherit", "auto", "mix", "off"] as const;
export type ProjectRagOverrideMode = (typeof PROJECT_OVERRIDE_MODES)[number];

export const RAG_ENGINE_IDS = [
  "symbol_ast",
  "docs_specs",
  "thread_history",
  "git_diff_pr",
  "test_receipts",
  "hybrid_embeddings",
  "federated_peer",
  "custom_sources",
] as const;

export type RagEngineId = (typeof RAG_ENGINE_IDS)[number];

export interface RagEngineDefinition {
  id: RagEngineId;
  label: string;
  description: string;
  defaultEnabled: boolean;
}

export const RAG_ENGINE_CATALOG: readonly RagEngineDefinition[] = [
  {
    id: "symbol_ast",
    label: "Symbol/AST",
    description: "Exact signatures and call graphs for code and refactor tasks.",
    defaultEnabled: true,
  },
  {
    id: "docs_specs",
    label: "Docs/Specs",
    description: "Chunked markdown, ADRs, and UI design guides.",
    defaultEnabled: true,
  },
  {
    id: "thread_history",
    label: "Thread History",
    description: "Past conversations, locked decisions, and delegate verdicts.",
    defaultEnabled: true,
  },
  {
    id: "git_diff_pr",
    label: "Git Diff/PR",
    description: "Recent commits, merged PRs, and regression context.",
    defaultEnabled: false,
  },
  {
    id: "test_receipts",
    label: "Test Receipts",
    description: "Past failures, flaky tests, and verified fixes.",
    defaultEnabled: false,
  },
  {
    id: "hybrid_embeddings",
    label: "Hybrid Embeddings",
    description: "Conceptual and fuzzy cross-repo FTS5 + local embeddings (RRF).",
    defaultEnabled: false,
  },
  {
    id: "federated_peer",
    label: "Federated Peer",
    description: "Tailscale peer RAG for thin, wearable, or low-RAM devices.",
    defaultEnabled: false,
  },
  {
    id: "custom_sources",
    label: "Custom Sources",
    description: "User-defined folders, SQLite indexes, or local endpoints.",
    defaultEnabled: false,
  },
] as const;

export const CUSTOM_SOURCE_KINDS = ["folder", "sqlite", "endpoint"] as const;
export type CustomRagSourceKind = (typeof CUSTOM_SOURCE_KINDS)[number];

export const CUSTOM_SOURCE_KIND_LABELS: Readonly<Record<CustomRagSourceKind, string>> = {
  folder: "Folder",
  sqlite: "SQLite Index",
  endpoint: "Local Endpoint",
};

export interface CustomRagSource {
  id: string;
  name: string;
  kind: CustomRagSourceKind;
  target: string;
  enabled: boolean;
}

export interface ProjectRagOverride {
  id: string;
  projectName: string;
  mode: ProjectRagOverrideMode;
  engines: Record<RagEngineId, boolean>;
}

export interface DynamicRagConfig {
  mode: RagRoutingMode;
  lastActiveMode: ActiveRagRoutingMode;
  engines: Record<RagEngineId, boolean>;
  customSources: CustomRagSource[];
  projectOverrides: ProjectRagOverride[];
  maxInjectBytes: number;
  stageTimeoutMs: number;
}

export interface CustomSourceDraft {
  name: string;
  kind: CustomRagSourceKind;
  target: string;
}

export interface ProjectOverrideDraft {
  projectName: string;
  mode: ProjectRagOverrideMode;
}

export interface ValidationResult {
  ok: boolean;
  error?: string;
}

export type DynamicRagAction =
  | { type: "set_mode"; mode: RagRoutingMode }
  | { type: "toggle_enabled" }
  | { type: "toggle_engine"; engineId: RagEngineId; enabled?: boolean }
  | { type: "set_max_inject_bytes"; value: number }
  | { type: "set_stage_timeout_ms"; value: number }
  | { type: "add_custom_source"; draft: CustomSourceDraft }
  | { type: "update_custom_source"; id: string; draft: CustomSourceDraft }
  | { type: "toggle_custom_source"; id: string }
  | { type: "delete_custom_source"; id: string }
  | { type: "add_project_override"; draft: ProjectOverrideDraft; engines?: Partial<Record<RagEngineId, boolean>> }
  | { type: "update_project_override"; id: string; projectName: string; mode: ProjectRagOverrideMode }
  | { type: "toggle_project_engine"; id: string; engineId: RagEngineId }
  | { type: "delete_project_override"; id: string }
  | { type: "reset" };

const UNSAFE_SCHEME_PATTERN = /^(?:javascript|data|vbscript|file):/i;
const CONTROL_CHARS_PATTERN = /[\u0000-\u001f\u007f]/g;
const MODE_SET = new Set<string>(RAG_MODES);
const PROJECT_MODE_SET = new Set<string>(PROJECT_OVERRIDE_MODES);
const KIND_SET = new Set<string>(CUSTOM_SOURCE_KINDS);

function resolveStorage(explicit?: StorageLike | null): StorageLike | null {
  if (explicit !== undefined) return explicit;
  try {
    if (typeof window !== "undefined" && window.localStorage) {
      return window.localStorage;
    }
  } catch {
    return null;
  }
  return null;
}

function clampInt(value: unknown, min: number, max: number, fallback: number): number {
  const num = typeof value === "number" ? value : typeof value === "string" && value.trim() !== "" ? Number(value) : NaN;
  if (!Number.isFinite(num)) return fallback;
  return Math.min(max, Math.max(min, Math.round(num)));
}

function sanitizeText(value: unknown, maxLength: number): string {
  if (typeof value !== "string") return "";
  return value.replace(CONTROL_CHARS_PATTERN, " ").trim().slice(0, maxLength);
}

function stableHash(input: string): string {
  let hash = 2166136261;
  for (let i = 0; i < input.length; i += 1) {
    hash ^= input.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  return (hash >>> 0).toString(16);
}

export function createDefaultEngineMap(): Record<RagEngineId, boolean> {
  const map = {} as Record<RagEngineId, boolean>;
  for (const engine of RAG_ENGINE_CATALOG) {
    map[engine.id] = engine.defaultEnabled;
  }
  return map;
}

export function createDefaultDynamicRagConfig(): DynamicRagConfig {
  return {
    mode: "auto",
    lastActiveMode: "auto",
    engines: createDefaultEngineMap(),
    customSources: [],
    projectOverrides: [],
    maxInjectBytes: DEFAULT_MAX_INJECT_BYTES,
    stageTimeoutMs: DEFAULT_STAGE_TIMEOUT_MS,
  };
}

export function countEnabledEngines(engines: Record<RagEngineId, boolean>): number {
  let count = 0;
  for (const id of RAG_ENGINE_IDS) {
    if (engines[id]) count += 1;
  }
  return count;
}

export function validateCustomSourceDraft(draft: CustomSourceDraft): ValidationResult {
  const name = sanitizeText(draft.name, MAX_LABEL_LENGTH);
  if (name.length === 0) {
    return { ok: false, error: "Source name is required." };
  }
  if (!KIND_SET.has(draft.kind)) {
    return { ok: false, error: "Select a valid source type." };
  }
  const target = sanitizeText(draft.target, MAX_TARGET_LENGTH);
  if (target.length === 0) {
    return { ok: false, error: "Folder path, SQLite file, or endpoint URL is required." };
  }
  if (UNSAFE_SCHEME_PATTERN.test(target)) {
    return { ok: false, error: "Disallowed URL scheme in source target." };
  }
  if (draft.kind === "endpoint" && !/^https?:\/\/[^\s]+$/i.test(target)) {
    return { ok: false, error: "Local endpoints must use an http or https URL." };
  }
  return { ok: true };
}

export function validateProjectOverrideDraft(
  draft: ProjectOverrideDraft,
  existing: readonly ProjectRagOverride[],
  editingId?: string,
): ValidationResult {
  const projectName = sanitizeText(draft.projectName, MAX_LABEL_LENGTH);
  if (projectName.length === 0) {
    return { ok: false, error: "Project name is required." };
  }
  if (!PROJECT_MODE_SET.has(draft.mode)) {
    return { ok: false, error: "Select a valid project RAG mode." };
  }
  const normalized = projectName.toLowerCase();
  const duplicate = existing.some(
    (entry) => entry.id !== editingId && entry.projectName.toLowerCase() === normalized,
  );
  if (duplicate) {
    return { ok: false, error: `Override for "${projectName}" already exists.` };
  }
  return { ok: true };
}

function sanitizeEngineMap(raw: unknown, fallback: Record<RagEngineId, boolean>): Record<RagEngineId, boolean> {
  const out = { ...fallback };
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return out;
  const rec = raw as Record<string, unknown>;
  for (const id of RAG_ENGINE_IDS) {
    if (typeof rec[id] === "boolean") {
      out[id] = rec[id] as boolean;
    }
  }
  return out;
}

export function sanitizeDynamicRagConfig(raw: unknown): DynamicRagConfig {
  const defaults = createDefaultDynamicRagConfig();
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return defaults;
  const obj = raw as Record<string, unknown>;
  const mode: RagRoutingMode =
    typeof obj.mode === "string" && MODE_SET.has(obj.mode) ? (obj.mode as RagRoutingMode) : defaults.mode;
  const lastActiveMode: ActiveRagRoutingMode =
    obj.lastActiveMode === "auto" || obj.lastActiveMode === "mix"
      ? obj.lastActiveMode
      : mode === "mix"
        ? "mix"
        : "auto";
  const engines = sanitizeEngineMap(obj.engines, defaults.engines);

  const customSources: CustomRagSource[] = [];
  const seenSourceIds = new Set<string>();
  if (Array.isArray(obj.customSources)) {
    for (const item of obj.customSources.slice(0, MAX_CUSTOM_SOURCES)) {
      if (!item || typeof item !== "object" || Array.isArray(item)) continue;
      const rec = item as Record<string, unknown>;
      const kind: CustomRagSourceKind =
        typeof rec.kind === "string" && KIND_SET.has(rec.kind) ? (rec.kind as CustomRagSourceKind) : "folder";
      const name = sanitizeText(rec.name, MAX_LABEL_LENGTH);
      const target = sanitizeText(rec.target, MAX_TARGET_LENGTH);
      if (!validateCustomSourceDraft({ name, kind, target }).ok) continue;
      const rawId = sanitizeText(rec.id, MAX_LABEL_LENGTH);
      const id = rawId && !seenSourceIds.has(rawId) ? rawId : `src-${stableHash(`${name}:${kind}:${target}:${customSources.length}`)}`;
      seenSourceIds.add(id);
      customSources.push({
        id,
        name,
        kind,
        target,
        enabled: rec.enabled !== false,
      });
    }
  }

  const projectOverrides: ProjectRagOverride[] = [];
  const seenProjects = new Set<string>();
  if (Array.isArray(obj.projectOverrides)) {
    for (const item of obj.projectOverrides.slice(0, MAX_PROJECT_OVERRIDES)) {
      if (!item || typeof item !== "object" || Array.isArray(item)) continue;
      const rec = item as Record<string, unknown>;
      const projectName = sanitizeText(rec.projectName, MAX_LABEL_LENGTH);
      if (!projectName) continue;
      const normalized = projectName.toLowerCase();
      if (seenProjects.has(normalized)) continue;
      seenProjects.add(normalized);
      const overrideMode: ProjectRagOverrideMode =
        typeof rec.mode === "string" && PROJECT_MODE_SET.has(rec.mode)
          ? (rec.mode as ProjectRagOverrideMode)
          : "inherit";
      const rawId = sanitizeText(rec.id, MAX_LABEL_LENGTH);
      const id = rawId || `proj-${stableHash(`${normalized}:${projectOverrides.length}`)}`;
      projectOverrides.push({
        id,
        projectName,
        mode: overrideMode,
        engines: sanitizeEngineMap(rec.engines, engines),
      });
    }
  }

  return {
    mode,
    lastActiveMode,
    engines,
    customSources,
    projectOverrides,
    maxInjectBytes: clampInt(obj.maxInjectBytes, MIN_INJECT_BYTES, MAX_INJECT_BYTES_LIMIT, defaults.maxInjectBytes),
    stageTimeoutMs: clampInt(obj.stageTimeoutMs, MIN_STAGE_TIMEOUT_MS, MAX_STAGE_TIMEOUT_MS, defaults.stageTimeoutMs),
  };
}

export function loadDynamicRagConfig(storage?: StorageLike | null): DynamicRagConfig {
  const store = resolveStorage(storage);
  if (!store) return createDefaultDynamicRagConfig();
  try {
    const raw = store.getItem(DYNAMIC_RAG_STORAGE_KEY);
    if (!raw) return createDefaultDynamicRagConfig();
    return sanitizeDynamicRagConfig(JSON.parse(raw));
  } catch {
    return createDefaultDynamicRagConfig();
  }
}

export function saveDynamicRagConfig(config: DynamicRagConfig, storage?: StorageLike | null): boolean {
  const store = resolveStorage(storage);
  if (!store) return false;
  try {
    store.setItem(DYNAMIC_RAG_STORAGE_KEY, JSON.stringify(config));
    return true;
  } catch {
    return false;
  }
}

export function reduceDynamicRagConfig(state: DynamicRagConfig, action: DynamicRagAction): DynamicRagConfig {
  switch (action.type) {
    case "set_mode": {
      if (!MODE_SET.has(action.mode)) return state;
      return {
        ...state,
        mode: action.mode,
        lastActiveMode: action.mode === "off" ? state.lastActiveMode : action.mode,
      };
    }

    case "toggle_enabled": {
      if (state.mode === "off") {
        return {
          ...state,
          mode: state.lastActiveMode,
        };
      }
      return {
        ...state,
        mode: "off",
        lastActiveMode: state.mode,
      };
    }

    case "toggle_engine": {
      const nextVal = action.enabled ?? !state.engines[action.engineId];
      return {
        ...state,
        mode: state.mode === "auto" ? "mix" : state.mode,
        lastActiveMode: state.mode === "off" ? state.lastActiveMode : "mix",
        engines: {
          ...state.engines,
          [action.engineId]: nextVal,
        },
      };
    }

    case "set_max_inject_bytes":
      return {
        ...state,
        maxInjectBytes: clampInt(action.value, MIN_INJECT_BYTES, MAX_INJECT_BYTES_LIMIT, state.maxInjectBytes),
      };

    case "set_stage_timeout_ms":
      return {
        ...state,
        stageTimeoutMs: clampInt(action.value, MIN_STAGE_TIMEOUT_MS, MAX_STAGE_TIMEOUT_MS, state.stageTimeoutMs),
      };

    case "add_custom_source": {
      if (state.customSources.length >= MAX_CUSTOM_SOURCES) return state;
      if (!validateCustomSourceDraft(action.draft).ok) return state;
      const name = sanitizeText(action.draft.name, MAX_LABEL_LENGTH);
      const target = sanitizeText(action.draft.target, MAX_TARGET_LENGTH);
      const id = `src-${stableHash(`${name}:${action.draft.kind}:${target}:${state.customSources.length}`)}`;
      const uniqueId = state.customSources.some((s) => s.id === id) ? `${id}-${state.customSources.length + 1}` : id;
      const created: CustomRagSource = {
        id: uniqueId,
        name,
        kind: action.draft.kind,
        target,
        enabled: true,
      };
      return {
        ...state,
        engines: {
          ...state.engines,
          custom_sources: true,
        },
        customSources: [...state.customSources, created],
      };
    }

    case "update_custom_source": {
      if (!validateCustomSourceDraft(action.draft).ok) return state;
      const name = sanitizeText(action.draft.name, MAX_LABEL_LENGTH);
      const target = sanitizeText(action.draft.target, MAX_TARGET_LENGTH);
      return {
        ...state,
        customSources: state.customSources.map((src) =>
          src.id === action.id ? { ...src, name, kind: action.draft.kind, target } : src,
        ),
      };
    }

    case "toggle_custom_source":
      return {
        ...state,
        customSources: state.customSources.map((src) =>
          src.id === action.id ? { ...src, enabled: !src.enabled } : src,
        ),
      };

    case "delete_custom_source":
      return {
        ...state,
        customSources: state.customSources.filter((src) => src.id !== action.id),
      };

    case "add_project_override": {
      if (state.projectOverrides.length >= MAX_PROJECT_OVERRIDES) return state;
      if (!validateProjectOverrideDraft(action.draft, state.projectOverrides).ok) return state;
      const projectName = sanitizeText(action.draft.projectName, MAX_LABEL_LENGTH);
      const id = `proj-${stableHash(`${projectName.toLowerCase()}:${state.projectOverrides.length}`)}`;
      const uniqueId = state.projectOverrides.some((p) => p.id === id) ? `${id}-${state.projectOverrides.length + 1}` : id;
      const created: ProjectRagOverride = {
        id: uniqueId,
        projectName,
        mode: action.draft.mode,
        engines: sanitizeEngineMap(action.engines, state.engines),
      };
      return {
        ...state,
        projectOverrides: [...state.projectOverrides, created],
      };
    }

    case "update_project_override": {
      if (
        !validateProjectOverrideDraft(
          { projectName: action.projectName, mode: action.mode },
          state.projectOverrides,
          action.id,
        ).ok
      ) {
        return state;
      }
      const projectName = sanitizeText(action.projectName, MAX_LABEL_LENGTH);
      return {
        ...state,
        projectOverrides: state.projectOverrides.map((entry) =>
          entry.id === action.id ? { ...entry, projectName, mode: action.mode } : entry,
        ),
      };
    }

    case "toggle_project_engine":
      return {
        ...state,
        projectOverrides: state.projectOverrides.map((entry) => {
          if (entry.id !== action.id) return entry;
          return {
            ...entry,
            mode: entry.mode === "inherit" || entry.mode === "auto" ? "mix" : entry.mode,
            engines: {
              ...entry.engines,
              [action.engineId]: !entry.engines[action.engineId],
            },
          };
        }),
      };

    case "delete_project_override":
      return {
        ...state,
        projectOverrides: state.projectOverrides.filter((entry) => entry.id !== action.id),
      };

    case "reset":
      return createDefaultDynamicRagConfig();

    default:
      return state;
  }
}

export function formatDynamicRagSummary(config: DynamicRagConfig): string {
  const overridesCount = config.projectOverrides.length;
  const overridesSuffix = overridesCount > 0 ? ` · ${overridesCount} ${overridesCount === 1 ? "project override" : "project overrides"}` : "";
  if (config.mode === "off") {
    return `Off${overridesSuffix}`;
  }
  if (config.mode === "auto") {
    return `Auto (task-aware)${overridesSuffix}`;
  }
  const activeCount = countEnabledEngines(config.engines);
  return `Mix-and-Match · ${activeCount}/${RAG_ENGINE_IDS.length} engines${overridesSuffix}`;
}
