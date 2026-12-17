import { invoke } from "@tauri-apps/api/core";
import { V1_CLIENT, V1_ROUTES, type V1Requests } from "../generated/v1-client";
import { api, isLiveTauri } from "../api";
import { browserDaemonFetchJson, shouldUseBrowserDaemonTransport } from "../browserDaemonTransport";
import type { ContextWindowConfig, AutoClearPolicy } from "../components/operator-controls/contextWindowState";
import type { RagServerSnapshot } from "../components/rag-visualizer/ragVisualizerTypes";
import type { ReconcileDecisionHandler, SubmitDecisionHandler } from "../components/approval-inbox/approvalInboxModel";
import {
  defaultTeamCloudState,
  type InviteDraft, type TeamRole, type XrealHudTelemetry,
} from "../components/cloud-hud/cloudHudState";
import type { BookmarkItemView } from "../queueBookmarksModel";
import { bookmarkList, count, mapBacklog, mapProviderAuth, mapRagContents, object, receipt, teammate, text } from "./panelFeedModels";
export { mapBacklog, mapProviderAuth, mapRagContents, type ProviderAuthFeed, type RagFeed } from "./panelFeedModels";
import { createDefaultEngineMap, type DynamicRagConfig, type RagEngineId } from "../components/dynamic-rag/dynamicRagModel";
import {
  DEFAULT_REFILL_HOOK_CONFIG, fromSlotRefillConfig, toSlotRefillConfig,
  validateMaxActiveStreams, validateRamCeilingPct, type SlotRefillWireConfig,
} from "../components/refill-hook/refillHookModel";
import { normalizeHardwareGatesConfig, type HardwareGatesConfig } from "../components/operator-controls/hardwareGatesState";
import { isProRule, taskTiers, type RoutingRule, type StoredRule } from "../components/auto-task-routing/autoTaskRoutingClient";
import { DEFAULT_FLEET_LIMITS, sortRulesByPriority, type ProRoutingConfig } from "../components/pro-routing/proRoutingModel";
import {
  createDefaultProviderPacing, isProviderPacingDirty, providerIds, paceModes, type ProviderPacingConfig,
} from "../components/provider-pacing/providerPacingModel";

/// Daemon feeds for the Panels and Schedules views. Every read is a real daemon request: the Tauri shell sends
/// it through the allowlisted `daemon_panel_request` command, and a browser-hosted shell uses the same-origin
/// cookie transport. Mappers fail closed: a reply that does not match the expected shape throws, so the panel
/// shows its unavailable state instead of invented values.

type Json = Record<string, unknown>;
type Method = "GET" | "POST" | "PUT";

/// Replies from these routes do not stamp `schema_version`.
const UNSTAMPED = new Set<string>([V1_ROUTES.getRagContents, V1_ROUTES.getBacklog]);

export async function apiJson(method: Method, route: string, body?: Json): Promise<Json> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserDaemonFetchJson({ method, path: route, body, requireSchemaVersion: !UNSTAMPED.has(route) });
  }
  return invoke<Json>("daemon_panel_request", { request: body === undefined ? { method, route } : { method, route, body } });
}

export const loadRagFeed = async () => mapRagContents(await apiJson("GET", V1_ROUTES.getRagContents));

export const loadProviderAuth = async () => mapProviderAuth(await V1_CLIENT.getProvidersAuth(apiJson), Date.now());

// ---- Context policy (/v1/context-policy) ----

const AUTO_WINDOW_K = 200;
const IDLE_MINUTES = 30;
const CONTEXT_POLICY = "/v1/context-policy";
function clearPolicy(trigger: unknown): AutoClearPolicy | null {
  if (trigger === "after_task_handoff" || trigger === "at_95_full" || trigger === "manual_only") return trigger;
  return object(trigger).after_idle_minutes === IDLE_MINUTES ? "after_30m_idle" : null;
}

export function mapContextPolicy(reply: unknown): ContextWindowConfig {
  const policy = object(object(reply).context_policy);
  const pct = policy.auto_compact_threshold_pct;
  const window = policy.context_window_k_tokens;
  const autoClearPolicy = clearPolicy(policy.auto_clear_trigger);
  if (typeof policy.auto_compact_enabled !== "boolean" || typeof policy.auto_clear_enabled !== "boolean" ||
      typeof pct !== "number" || !autoClearPolicy || (window !== null && count(window) === null)) {
    throw new Error("Invalid context policy");
  }
  return {
    autoCompactEnabled: policy.auto_compact_enabled,
    autoCompactThresholdPct: pct,
    autoClearEnabled: policy.auto_clear_enabled,
    autoClearPolicy,
    contextWindowMode: window === null ? "auto" : "custom",
    contextWindowK: window === null ? AUTO_WINDOW_K : window as number,
  };
}

export interface Setting<T> {
  value: T;
  note?: string;
  save: (next: T) => Promise<Setting<T>>;
}

function contextSetting(reply: Json): Setting<ContextWindowConfig> {
  return {
    value: mapContextPolicy(reply),
    save: async (next) => contextSetting(await apiJson("PUT", CONTEXT_POLICY, {
      ...object(reply.context_policy),
      auto_compact_enabled: next.autoCompactEnabled,
      auto_compact_threshold_pct: next.autoCompactThresholdPct,
      auto_clear_enabled: next.autoClearEnabled,
      auto_clear_trigger: next.autoClearPolicy === "after_30m_idle"
        ? { after_idle_minutes: IDLE_MINUTES } : next.autoClearPolicy,
      context_window_k_tokens: next.contextWindowMode === "auto" ? null : next.contextWindowK,
    })),
  };
}
export const loadContextPolicy = async () => contextSetting(await apiJson("GET", CONTEXT_POLICY));

export const loadBacklog = async () => mapBacklog(await V1_CLIENT.getBacklog(apiJson));

// Engine settings are replaced as a whole. Keep sibling settings and refuse stale replacements.
const TOGGLES = V1_ROUTES.getToggles;
const TAILSCALE = V1_ROUTES.getTailscaleStatus;
const RULE_PRIORITY_STEP = 10;
const EMPTY_ENGINE = {
  disk_free_gb: null, tailscale_enabled: false, tailscale_hosts: "", phone_https_bridge: false,
  parallel_streams: null,
  slot_refill: { enabled: false, min_active_streams: DEFAULT_REFILL_HOOK_CONFIG.minActiveStreams },
  limits: { max_open_prs: null, max_concurrent_agents: null, max_backlog_items: null },
};

export async function toggles(payload?: Json) {
  const reply = shouldUseBrowserDaemonTransport(isLiveTauri())
    ? await browserDaemonFetchJson({
      method: payload ? "PATCH" : "GET", path: TOGGLES, body: payload, requireSchemaVersion: true,
    })
    : payload ? await invoke<Json>("daemon_patch_toggles", { payload }) : await invoke<Json>("daemon_get_toggles");
  if (!Object.keys(object(reply.toggles)).length || (payload && reply.ok !== true)) {
    throw new Error("Unconfirmed toggle state");
  }
  return object(reply.toggles);
}

function airGapSetting(state: Json, requested?: boolean): Setting<boolean> {
  const value = state.air_gap_mode;
  if (typeof value !== "boolean" || (requested !== undefined && value !== requested)) {
    throw new Error("Unconfirmed air-gap preference");
  }
  return {
    value,
    save: async (next) => airGapSetting(await toggles({ air_gap_mode: next }), next),
  };
}

export const loadAirGap = async () => airGapSetting(await toggles());

function engineSettings(state: Json) {
  if (state.engine_settings === undefined) return EMPTY_ENGINE;
  const engine = object(state.engine_settings);
  const slot = object(engine.slot_refill);
  const limits = object(engine.limits);
  const optional = [engine.disk_free_gb, engine.parallel_streams,
    limits.max_open_prs, limits.max_concurrent_agents, limits.max_backlog_items];
  if (typeof engine.tailscale_enabled !== "boolean" || typeof engine.tailscale_hosts !== "string" ||
      typeof engine.phone_https_bridge !== "boolean" || typeof slot.enabled !== "boolean" ||
      !count(slot.min_active_streams) ||
      (slot.max_active_streams != null && (typeof slot.max_active_streams !== "number" ||
        !validateMaxActiveStreams(slot.max_active_streams, Number(slot.min_active_streams)).valid)) ||
      (slot.max_ram_pct !== undefined && (typeof slot.max_ram_pct !== "number" || !validateRamCeilingPct(slot.max_ram_pct).valid)) ||
      optional.some((v) => v !== null && !count(v))) {
    throw new Error("Invalid engine settings");
  }
  return engine as unknown as Engine;
}

type Engine = {
  disk_free_gb: number | null;
  tailscale_enabled: boolean;
  tailscale_hosts: string;
  phone_https_bridge: boolean;
  parallel_streams: number | null;
  slot_refill: Pick<SlotRefillWireConfig, "enabled" | "min_active_streams"> & Partial<SlotRefillWireConfig>;
  limits: Record<keyof typeof EMPTY_ENGINE.limits, number | null>;
};

async function patchEngine(state: Json, next: Engine, rules?: StoredRule[]) {
  const current = await toggles();
  if (JSON.stringify(current.engine_settings) !== JSON.stringify(state.engine_settings) ||
      (rules && JSON.stringify(current.auto_routing_rules) !== JSON.stringify(state.auto_routing_rules))) {
    throw new Error("Settings changed");
  }
  return toggles({
    ...(JSON.stringify(next) === JSON.stringify(engineSettings(state)) ? {} : { engine_settings: next }),
    ...(rules && { auto_routing_rules: rules }),
  });
}

type Refill = ReturnType<typeof fromSlotRefillConfig>;
function refillSetting(state: Json): Setting<Refill> {
  const engine = engineSettings(state);
  const value = fromSlotRefillConfig(engine.slot_refill);
  return {
    value,
    async save(next) {
      return refillSetting(await patchEngine(state, { ...engine, slot_refill: toSlotRefillConfig(next) }));
    },
  };
}
export const loadRefill = async () => refillSetting(await toggles());

function hardwareSetting(state: Json, tail: Json): Setting<HardwareGatesConfig> {
  const engine = engineSettings(state);
  const hosts = engine.tailscale_hosts.split(",").map((hostname) => hostname.trim()).filter(Boolean);
  const value = normalizeHardwareGatesConfig({
    storageGateMode: engine.disk_free_gb === null ? "auto" : "limit",
    storageGateFreeGb: engine.disk_free_gb ?? undefined,
    parallelRunsMode: engine.parallel_streams === null ? "auto" : "limit",
    parallelRunsMax: engine.parallel_streams ?? undefined,
    prQueueCapMode: engine.limits.max_open_prs === null ? "unlimited" : "limit",
    prQueueCapMax: engine.limits.max_open_prs ?? undefined,
    tailscaleEnabled: engine.tailscale_enabled,
    tailscaleHosts: hosts.map((hostname) => ({ hostname, label: hostname, online: false })),
  });
  const peerCount = count(tail.online_peers);
  const health = tail.available === true && typeof tail.connected === "boolean"
    ? tail.connected ? "connected" : "disconnected" : "unavailable";
  return {
    value,
    note: `Tailscale ${health}. Online peers: ${peerCount ?? "unknown"}. Individual peer status is unavailable.`,
    async save(next) {
      const keys = ["ramGatePct", "cpuGateMode", "cpuGatePct", "coreMode", "customCoreEndpoint"] as const;
      if (keys.some((key) => next[key] !== value[key])) throw new Error("Unsupported hardware controls");
      const update = { ...engine };
      if (value.storageGateMode !== next.storageGateMode || value.storageGateFreeGb !== next.storageGateFreeGb) {
        update.disk_free_gb = next.storageGateMode === "auto" ? null : next.storageGateFreeGb;
      }
      if (value.parallelRunsMode !== next.parallelRunsMode || value.parallelRunsMax !== next.parallelRunsMax) {
        update.parallel_streams = next.parallelRunsMode === "auto" ? null : next.parallelRunsMax;
      }
      if (value.prQueueCapMode !== next.prQueueCapMode || value.prQueueCapMax !== next.prQueueCapMax) {
        update.limits = { ...engine.limits, max_open_prs: next.prQueueCapMode === "unlimited" ? null : next.prQueueCapMax };
      }
      update.tailscale_enabled = next.tailscaleEnabled;
      if (next.tailscaleHosts.map(h => h.hostname).join() !== value.tailscaleHosts.map(h => h.hostname).join()) {
        if (hosts.length !== value.tailscaleHosts.length) throw new Error("Unrecognized hosts");
        update.tailscale_hosts = next.tailscaleHosts.map(h => h.hostname).join(",");
      }
      return hardwareSetting(await patchEngine(state, update), tail);
    },
  };
}
export async function loadHardware() {
  const [state, tail] = await Promise.all([toggles(), apiJson("GET", TAILSCALE).catch(() => ({}))]);
  return hardwareSetting(state, tail);
}

function routingSetting(state: Json): Setting<ProRoutingConfig> {
  const engine = engineSettings(state);
  if (!Array.isArray(state.auto_routing_rules)) throw new Error("Missing routing rules");
  const stored: StoredRule[] = state.auto_routing_rules;
  const pro = stored.filter(isProRule);
  const rules = stored.filter((rule): rule is RoutingRule => !isProRule(rule));
  if (!rules.every(r => r && text(r.id) && text(r.label) && text(r.model) && typeof r.enabled === "boolean" &&
    taskTiers.includes(r.tier) && text(r.effort) && Array.isArray(r.match_keywords) && r.match_keywords.every(text))) {
    throw new Error("Invalid routing rules");
  }
  const value: ProRoutingConfig = {
    rules: rules.map((rule, index) => ({
      id: rule.id, name: rule.label, enabled: rule.enabled, builtIn: taskTiers.some(t => t === rule.id),
      priority: (index + 1) * RULE_PRIORITY_STEP, taskMatch: rule.match_keywords.join(", ") || "*",
      primaryProvider: rule.model, fallbackChain: [], offloadTarget: "auto",
    })),
    limits: {
      ...DEFAULT_FLEET_LIMITS, maxOpenPrs: engine.limits.max_open_prs,
      maxConcurrentAgents: engine.limits.max_concurrent_agents, maxBacklogItems: engine.limits.max_backlog_items,
    },
  };
  return {
    value,
    async save({ rules: edited, limits }) {
      if (limits.maxQueueDepth !== null || limits.maxHourlyDelegates !== null) throw new Error("Unsupported limits");
      const updated = sortRulesByPriority(edited).map((rule): RoutingRule => {
        if (rule.offloadTarget !== "auto" || rule.fallbackChain.length) throw new Error("Unsupported routing options");
        const old = rules.find(row => row.id === rule.id);
        const match = rule.taskMatch === "*" ? [] : rule.taskMatch.split(",").map(s => s.trim());
        return {
          id: rule.id, label: rule.name, enabled: rule.enabled, model: rule.primaryProvider,
          tier: old?.tier ?? "standard", effort: old?.effort ?? "medium",
          match_keywords: old && (old.match_keywords.join(", ") || "*") === rule.taskMatch ? old.match_keywords : match,
        };
      });
      return routingSetting(await patchEngine(state, { ...engine, limits: {
        max_open_prs: limits.maxOpenPrs, max_concurrent_agents: limits.maxConcurrentAgents,
        max_backlog_items: limits.maxBacklogItems,
      } }, [...updated, ...pro]));
    },
  };
}
export const loadRouting = async () => routingSetting(await toggles());

type PacingRegistry = Awaited<ReturnType<typeof api.providersPacing>>;
const pacingAliases: Record<string, readonly string[]> = {
  claude: ["claude", "anthropic"],
  codex: ["codex", "openai"],
  gemini: ["gemini", "antigravity", "agy"],
};

export const loadPacing = () => readPacing(null);

async function readPacing(previous: PacingRegistry | null): Promise<Setting<ProviderPacingConfig>> {
  const [state, registry] = await Promise.all([toggles(), api.providersPacing().catch(() => null)]);
  // A failed registry refresh must not make a known independent hold disappear.
  return pacingSetting(state, registry ?? (previous && { ...previous, effective_verified: false }));
}

function pacingSetting(state: Json, registry: PacingRegistry | null): Setting<ProviderPacingConfig> {
  const pacing = object(state.provider_pacing);
  if (state.provider_pacing !== pacing) throw new Error("Invalid provider pacing");
  const value = createDefaultProviderPacing();
  const ids = new Map<string, string>();
  for (const id of providerIds) {
    const aliases = pacingAliases[id] ?? [id];
    const rows = registry?.pacing.filter(p => aliases.includes(p.provider_id)) ?? [];
    const row = rows.find(p => p.provider_id === id) ?? rows[0];
    const key = row?.provider_id ?? aliases.find(alias => pacing[alias] != null) ?? id;
    ids.set(id, key);
    const saved = object(pacing[key] ?? pacing[id]);
    const held = rows.some(p => p.mode === "hold") ||
      aliases.some(alias => object(pacing[alias]).mode === "hold");
    const mode = held ? "hold" : saved.mode ?? row?.mode ?? "auto";
    if (mode !== "normal" && (typeof mode !== "string" || !Object.prototype.hasOwnProperty.call(paceModes, mode))) {
      throw new Error("Unsupported provider mode");
    }
    const config = value[id];
    config.mode = mode === "normal" ? "auto" : mode as keyof typeof paceModes;
    config.reserve5hPct = typeof saved.reserve_5h_pct === "number" ? saved.reserve_5h_pct : config.reserve5hPct;
    config.hardCapPct = typeof saved.hard_cap_pct === "number" ? saved.hard_cap_pct : config.hardCapPct;
    config.maxParallelStreams = count(saved.max_streams);
  }
  return {
    value,
    note: !registry || registry.effective_verified === false
      ? "Effective pacing could not be verified. Separate holds may still apply." : undefined,
    async save(next) {
      const changes: Json = {};
      for (const id of providerIds) {
        const key = ids.get(id) ?? id;
        const before = value[id], after = next[id];
        const patch: Json = {};
        if (before.reserve5hPct !== after.reserve5hPct) patch.reserve_5h_pct = after.reserve5hPct;
        if (before.hardCapPct !== after.hardCapPct) patch.hard_cap_pct = after.hardCapPct;
        if (before.maxParallelStreams !== after.maxParallelStreams) patch.max_streams = after.maxParallelStreams;
        if (before.mode !== after.mode) patch.mode = after.mode === "auto" ? "normal" : after.mode;
        if (Object.keys(patch).length) changes[key] = patch;
      }
      // ToggleStore validates and commits the entire map in one revision. A separate
      // pacing-mode POST would also overwrite independent config.json holds.
      let committed: Json;
      try {
        committed = await toggles({ provider_pacing: changes });
      } catch (error) {
        // A lost response can follow a successful commit. Never replay the write.
        const current = await readPacing(registry);
        if (!isProviderPacingDirty(value, current.value)) throw error;
        return { ...current, note: ["Save unconfirmed. Showing reloaded pacing settings.", current.note].join(" ").trim() };
      }
      let current: Setting<ProviderPacingConfig>;
      try {
        current = await readPacing(registry);
      } catch {
        return { ...pacingSetting(committed, registry),
          note: "Pacing settings saved. Refresh failed. Showing saved limits and last known modes. Check holds before resuming work." };
      }
      const notes = current.note ? [`Pacing settings saved. ${current.note}`] : [];
      for (const id of providerIds) {
        const patch = object(changes[ids.get(id) ?? id]);
        const actual = current.value[id];
        if (patch.mode && actual.mode !== (patch.mode === "normal" ? "auto" : patch.mode)) {
          const status = current.note ? "was last seen in" : "is still in";
          notes.push(`${id} ${status} ${paceModes[actual.mode]} mode. Check separate provider holds.`);
        }
        if (("hard_cap_pct" in patch && actual.hardCapPct !== patch.hard_cap_pct) ||
            ("reserve_5h_pct" in patch && actual.reserve5hPct !== patch.reserve_5h_pct) ||
            ("max_streams" in patch && actual.maxParallelStreams !== patch.max_streams)) {
          notes.push(`${id} limits differ from the request. Showing reloaded values.`);
        }
      }
      return { ...current, note: notes.join(" ") };
    },
  };
}

const RAG_POLICY = V1_ROUTES.getRagPolicy;
const RAG_ENGINES: Partial<Record<RagEngineId, string>> = {
  symbol_ast: "symbol_ast", docs_specs: "doc_thread", hybrid_embeddings: "hybrid", federated_peer: "federated",
};
type Engines = DynamicRagConfig["engines"];

function engineMap(engine: unknown, custom = false) {
  const map = createDefaultEngineMap();
  for (const id of Object.keys(map) as RagEngineId[]) map[id] = RAG_ENGINES[id] === engine && !!engine;
  map.custom_sources = custom;
  return map;
}

function selectedEngine(next: Engines, before: Engines, fallback: unknown) {
  for (const id of Object.keys(RAG_ENGINES) as RagEngineId[]) {
    if (next[id] && !before[id]) return RAG_ENGINES[id];
  }
  return Object.keys(RAG_ENGINES).some(key => before[key as RagEngineId] && !next[key as RagEngineId]) ? "none" : fallback;
}

export function mapRagPolicy(reply: Json): Setting<DynamicRagConfig> {
  const policy = object(reply.policy);
  const profiles = object(policy.mode_defaults);
  const profile = object(profiles.default);
  const projects = object(policy.project_overrides);
  const bytes = count(policy.max_inject_bytes), timeout = count(policy.stage_timeout_ms);
  if (!bytes || !timeout || typeof policy.rag_auto_inject !== "boolean" || !Array.isArray(policy.custom_sources) ||
      typeof profile.auto_select !== "boolean" || typeof profile.default_engine !== "string" ||
      typeof profile.allow_custom_sources !== "boolean" || policy.project_overrides !== projects) {
    throw new Error("Invalid RAG policy");
  }
  const sources = policy.custom_sources.map(object);
  if (Object.values(projects).some(p => object(p) !== p)) throw new Error("Invalid project overrides");
  const active = profile.auto_select ? "auto" : "mix";
  const value: DynamicRagConfig = {
    mode: policy.rag_auto_inject ? active : "off", lastActiveMode: active,
    engines: engineMap(profile.default_engine, profile.allow_custom_sources), maxInjectBytes: bytes, stageTimeoutMs: timeout,
    customSources: sources.map(s => {
      if (typeof s.id !== "string" || typeof s.label !== "string" || typeof s.enabled !== "boolean") {
        throw new Error("Invalid RAG source");
      }
      return { id: s.id, name: s.label, enabled: s.enabled, kind: s.endpoint_url ? "endpoint" : "folder",
        target: text(s.endpoint_url) ?? text(s.collection) ?? "" };
    }),
    projectOverrides: Object.entries(projects).map(([id, raw]) => {
      const p = object(raw);
      return { id, projectName: id, engines: engineMap(p.forced_engine),
        mode: p.enabled === false ? "off" : p.forced_engine ? "mix" : p.enabled ? "auto" : "inherit" };
    }),
  };
  return {
    value,
    async save(next) {
      const project_overrides = Object.fromEntries(next.projectOverrides.map(p => {
        const old = object(projects[p.id]);
        const previous = value.projectOverrides.find(o => o.id === p.id);
        if (previous === p) return [p.projectName, old];
        return [p.projectName, { ...old, enabled: p.mode === "inherit" ? undefined : p.mode !== "off",
          forced_engine: p.mode === "mix"
            ? selectedEngine(p.engines, previous?.engines ?? engineMap(null), old.forced_engine ?? profile.default_engine)
            : undefined }];
      }));
      const custom_sources = next.customSources.map(s => {
        const old = sources.find(o => o.id === s.id);
        const before = value.customSources.find(o => o.id === s.id);
        const source = { engine: "hybrid", ...old, id: s.id, label: s.name, enabled: s.enabled };
        if (s.target === before?.target && s.kind === before.kind) return source;
        return { ...source, collection: s.kind === "endpoint" ? undefined : s.target,
          endpoint_url: s.kind === "endpoint" ? s.target : undefined };
      });
      // Omit personal search paths and server-owned timestamps on replacement.
      return mapRagPolicy(await apiJson("PUT", RAG_POLICY, {
        rag_auto_inject: next.mode !== "off", device_tier: policy.device_tier,
        federated_peer_available: policy.federated_peer_available, max_inject_bytes: next.maxInjectBytes,
        stage_timeout_ms: next.stageTimeoutMs, project_overrides, custom_sources,
        mode_defaults: { ...profiles, default: { ...profile, auto_select: next.lastActiveMode === "auto",
          allow_custom_sources: next.engines.custom_sources,
          default_engine: selectedEngine(next.engines, value.engines, profile.default_engine) } },
      }));
    },
  };
}
export const loadRagPolicy = async () => mapRagPolicy(await apiJson("GET", RAG_POLICY));

// Approval decisions are bound to the revision shown and the controller's unique attempt.
export async function loadApprovals() {
  const reply = await apiJson("GET", V1_ROUTES.getApprovals);
  if (reply.ok !== true || !Array.isArray(reply.pending)) throw new Error("Approval inbox unavailable");
  return reply.pending;
}

export const decideApproval: SubmitDecisionHandler = async (id, decision, { revision, attemptId }) => {
  if (!/^apr-[a-zA-Z0-9_.-]{1,60}$/.test(id) || !revision) throw new Error("Invalid approval");
  const body = { decision, revision, attemptId, actor: "desktop" } satisfies V1Requests["postApprovalsIdDecide"];
  const result = await V1_CLIENT.postApprovalsIdDecide((method, path) => apiJson(method, path, body), id);
  if (result.id !== id || result.ok !== true) throw new Error("Unconfirmed decision");
  return result;
};

export const reconcileApproval: ReconcileDecisionHandler = async (id, { attemptId, revision, decision }) => {
  const unknown = { status: "unconfirmed", attemptId, revision };
  if (!revision) return unknown;
  const pending = await loadApprovals();
  const item = pending.find((entry: Record<string, unknown>) => entry?.id === id);
  if (item) {
    if (typeof item.revision !== "string" || !item.revision.trim()) return unknown;
    return item.revision === revision
      ? { status: "pending", attemptId, revision }
      : { status: "stale", attemptId, revision, currentRevision: item.revision };
  }
  // The list omits every resolved request. Replay only the original attempt.
  // A competing decision, pruned receipt or lost reply cannot prove rejection.
  try {
    const receipt = object(await decideApproval(id, decision, { attemptId, revision }));
    return receipt.status === "confirmed" && receipt.decision === decision &&
      receipt.attemptId === attemptId && receipt.revision === revision ? receipt : unknown;
  } catch {
    return unknown;
  }
};

export async function loadQueue() {
  const [items, reply] = await Promise.all([loadBacklog(), apiJson("GET", V1_ROUTES.getBacklogBookmarks)]);
  return { items, bookmarks: bookmarkList(reply) };
}

export async function saveBookmarks(bookmarks: BookmarkItemView[]) {
  return bookmarkList(await apiJson("PUT", V1_ROUTES.putBacklogBookmarks, { bookmarks }));
}

export async function loadRagSnapshot(): Promise<RagServerSnapshot> {
  const [{ snapshot }, stats] = await Promise.all([loadRagFeed(), apiJson("GET", V1_ROUTES.getRagTelemetry)]);
  const rate = stats.hit_rate;
  return {
    ...snapshot, lastQueryMs: count(stats.last_query_ms),
    hitRate: typeof rate === "number" && rate >= 0 && rate <= 1 ? rate : null,
    recentQueries: Array.isArray(stats.recent_queries) ? stats.recent_queries.flatMap((row) => {
      const topic = object(row);
      return typeof topic.tag === "string" ? [{ tag: topic.tag, count: count(topic.count) }] : [];
    }) : null,
  };
}

export async function loadTeam() {
  const reply = await apiJson("GET", V1_ROUTES.getTeamRoster);
  if (!Array.isArray(reply.roster)) throw new Error("Roster unavailable");
  return { initialState: { ...defaultTeamCloudState(), roster: reply.roster.map(teammate) },
    initialHostAuthReceipt: receipt(reply) };
}

export async function inviteTeammate({ name, handle, role }: InviteDraft) {
  const result = await apiJson("POST", V1_ROUTES.postTeamInvite, { name, handle, role });
  return { ok: result.ok === true, receipt: receipt(result), teammate: teammate(result.teammate) };
}

export async function updateRole(id: string, role: TeamRole) {
  const result = await apiJson("POST", V1_ROUTES.postTeamRole, { id, role });
  return { ok: result.ok === true && result.role === role, role, receipt: receipt(result) };
}

export async function loadHud(): Promise<XrealHudTelemetry> {
  const hud = await apiJson("GET", V1_ROUTES.getGlassesHud);
  if (!Array.isArray(hud.providers)) throw new Error("HUD unavailable");
  const percent = (v: unknown) => typeof v === "number" && v >= 0 && v <= 100 ? v : null;
  return {
    activeStreams: count(hud.activeStreams),
    providers: hud.providers.map((entry) => {
      const p = object(entry);
      const provider = p.provider;
      if (provider !== "Claude" && provider !== "Codex" && provider !== "Gemini") throw new Error("Invalid HUD provider");
      return { provider, verified: p.verified === true, usedPct: percent(p.usedPct), statusLabel: text(p.statusLabel) ?? "Unknown" };
    }),
    ramHeadroomPct: percent(hud.ramHeadroomPct), ramVerified: hud.ramVerified === true,
    diskHeadroomGb: typeof hud.diskHeadroomGb === "number" && hud.diskHeadroomGb >= 0 ? hud.diskHeadroomGb : null,
    diskVerified: hud.diskVerified === true, approvalsVerified: hud.approvalsVerified === true,
    nextApprovalAlert: text(hud.nextApprovalAlert),
  };
}
