import { pacingAliases } from "../registry";
import { api } from "../api";
import { count, object } from "./panelFeedModels";
import { toggles, type Setting } from "./panelFeeds";
import {
  createDefaultProviderPacing, createDefaultProviderPacingEntry, isProviderPacingDirty, providerIds, paceModes,
  type ProviderPacingConfig,
} from "../components/provider-pacing/providerPacingModel";

type Json = Record<string, unknown>;
type PacingRegistry = Awaited<ReturnType<typeof api.providersPacing>>;
type PacingSetting = Setting<ProviderPacingConfig> & { unverified: boolean };
export const loadPacing = () => readPacing(null);

async function readPacing(previous: PacingRegistry | null): Promise<PacingSetting> {
  const [state, registry] = await Promise.all([toggles(), api.providersPacing().catch(() => null)]);
  // A failed registry refresh must not make a known independent hold disappear.
  return pacingSetting(state, registry ?? (previous && { ...previous, effective_verified: false }));
}

function pacingSetting(state: Json, registry: PacingRegistry | null): PacingSetting {
  const pacing = object(state.provider_pacing);
  if (state.provider_pacing !== pacing) throw new Error("Invalid provider pacing");
  const providers = object(state.providers);
  const value = createDefaultProviderPacing();
  const unverified = !registry || registry.effective_verified === false;
  const warnings = unverified ? ["Effective pacing could not be verified. Separate holds may still apply."] : [];
  const ids = new Map<string, Record<string, string>>();
  const claimedKeys = new Set<string>(providerIds.flatMap(pacingAliases));
  const allIds: string[] = [...providerIds];
  const claim = (raw: unknown) => {
    if (typeof raw !== "string") return;
    const pid = raw.trim();
    if (!pid || claimedKeys.has(pid)) return;
    claimedKeys.add(pid);
    allIds.push(pid);
  };
  for (const row of registry?.pacing ?? []) claim(row?.provider_id);
  for (const key of Object.keys(object(registry?.registry?.providers))) claim(key);
  for (const key of Object.keys(pacing)) claim(key);
  for (const id of allIds) {
    const aliases = pacingAliases(id);
    const rows = registry?.pacing.filter(p => aliases.includes(p.provider_id)) ?? [];
    const row = rows.find(p => p.provider_id === id) ?? rows[0];
    // Preserve field ownership when registry and toggle IDs differ. Refill uses
    // the tightest cap and largest reserve across all aliases.
    const owners: Record<string, string> = { mode: row?.provider_id ?? id };
    const saved: Json = {};
    for (const field of ["hard_cap_pct", "reserve_5h_pct", "max_streams"]) {
      owners[field] = row?.provider_id ?? id;
      for (const alias of aliases) {
        const candidate = object(pacing[alias])[field];
        const prior = saved[field];
        if (candidate == null) continue;
        if (prior != null && !(typeof prior === "number" && typeof candidate === "number" &&
          (field === "reserve_5h_pct" ? candidate > prior : candidate < prior))) continue;
        owners[field] = alias;
        saved[field] = candidate;
      }
    }
    ids.set(id, owners);
    const held = rows.some(p => p.mode === "hold") || aliases.some(alias =>
      object(pacing[alias]).mode === "hold" || registry?.persisted_modes?.[alias] === "hold");
    // The status snapshot can lag a committed toggle. Only holds override an exact edit.
    const mode = held ? "hold" : object(pacing[owners.mode]).mode ??
      registry?.persisted_modes?.[owners.mode] ?? row?.mode ?? "auto";
    // A pacing edit does not change the independent provider switch used by refill.
    const refillBurn = aliases.find(alias => (alias === id || alias === owners.mode) &&
      object(providers[alias]).burn_mode === true);
    if (refillBurn && mode !== "burn") {
      warnings.push(`${refillBurn} has a separate Burn switch enabled. Refill can still use Burn capacity.`);
    }
    const burnAlias = aliases.find(alias => alias !== owners.mode && alias !== refillBurn && (
      object(pacing[alias]).mode === "burn" || registry?.persisted_modes?.[alias] === "burn" ||
      rows.some(p => p.provider_id === alias && p.mode === "burn") ||
      object(providers[alias]).burn_mode === true));
    if (burnAlias && mode !== "burn") {
      warnings.push(`${burnAlias} Burn can still prioritize ${id} in cloud routing. Refill uses its own provider mode.`);
    }
    if (typeof mode !== "string" || !Object.prototype.hasOwnProperty.call(paceModes, mode)) {
      throw new Error("Unsupported provider mode");
    }
    const config = value[id] ?? (value[id] = createDefaultProviderPacingEntry());
    config.mode = mode as keyof typeof paceModes;
    config.reserve5hPct = typeof saved.reserve_5h_pct === "number" ? saved.reserve_5h_pct : config.reserve5hPct;
    config.hardCapPct = typeof saved.hard_cap_pct === "number" ? saved.hard_cap_pct : config.hardCapPct;
    config.maxParallelStreams = count(saved.max_streams);
  }
  return {
    value, unverified,
    note: warnings.join(" ") || undefined,
    async save(next) {
      const changes: Json = {};
      const edits = new Map<string, Json>();
      for (const id of allIds) {
        const owners = ids.get(id)!;
        const before = value[id], after = next[id];
        if (!before || !after) continue;
        const patch: Json = {};
        if (before.reserve5hPct !== after.reserve5hPct) patch.reserve_5h_pct = after.reserve5hPct;
        if (before.hardCapPct !== after.hardCapPct) patch.hard_cap_pct = after.hardCapPct;
        if (before.maxParallelStreams !== after.maxParallelStreams) patch.max_streams = after.maxParallelStreams;
        if (before.mode !== after.mode) patch.mode = after.mode;
        edits.set(id, patch);
        for (const [field, setting] of Object.entries(patch)) {
          const key = owners[field];
          changes[key] = { ...object(changes[key]), [field]: setting };
        }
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
      let current: PacingSetting;
      try {
        current = await readPacing(registry);
      } catch {
        const fallback = pacingSetting(committed, registry && { ...registry, effective_verified: false });
        return { ...fallback, note: `Pacing settings saved. Refresh failed. ${fallback.note}` };
      }
      const notes = current.note ? [`Pacing settings saved. ${current.note}`] : [];
      for (const id of allIds) {
        const patch = edits.get(id);
        const actual = current.value[id];
        if (!patch || !actual) continue;
        if (patch.mode && actual.mode !== patch.mode) {
          const status = current.unverified ? "was last seen in" : "is still in";
          notes.push(`${id} ${status} ${paceModes[actual.mode]} mode. Check separate provider holds.`);
        }
        if (("hard_cap_pct" in patch && actual.hardCapPct !== patch.hard_cap_pct) ||
            ("reserve_5h_pct" in patch && actual.reserve5hPct !== patch.reserve_5h_pct) ||
            ("max_streams" in patch && actual.maxParallelStreams !== patch.max_streams)) {
          notes.push(`${id} limits differ from the request. Showing reloaded values.`);
        }
      }
      return { ...current, note: notes.join(" ") || undefined };
    },
  };
}
