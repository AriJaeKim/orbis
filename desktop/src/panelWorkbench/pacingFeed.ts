import { pacingAliases } from "../pacingPersistence";
import { api } from "../api";
import { count, object } from "./panelFeedModels";
import { toggles, type Setting } from "./panelFeeds";
import {
  createDefaultProviderPacing, isProviderPacingDirty, providerIds, paceModes, type ProviderPacingConfig,
} from "../components/provider-pacing/providerPacingModel";

type Json = Record<string, unknown>;
type PacingRegistry = Awaited<ReturnType<typeof api.providersPacing>>;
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
  const ids = new Map<string, Record<string, string>>();
  for (const id of providerIds) {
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
    const held = rows.some(p => p.mode === "hold") ||
      aliases.some(alias => object(pacing[alias]).mode === "hold");
    // Holds apply across aliases. Burn authority belongs to the exact provider.
    const mode = held ? "hold" : row?.mode ?? object(pacing[owners.mode]).mode ?? "auto";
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
      const edits = new Map<string, Json>();
      for (const id of providerIds) {
        const owners = ids.get(id)!;
        const before = value[id], after = next[id];
        const patch: Json = {};
        if (before.reserve5hPct !== after.reserve5hPct) patch.reserve_5h_pct = after.reserve5hPct;
        if (before.hardCapPct !== after.hardCapPct) patch.hard_cap_pct = after.hardCapPct;
        if (before.maxParallelStreams !== after.maxParallelStreams) patch.max_streams = after.maxParallelStreams;
        if (before.mode !== after.mode) patch.mode = after.mode === "auto" ? "normal" : after.mode;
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
      let current: Setting<ProviderPacingConfig>;
      try {
        current = await readPacing(registry);
      } catch {
        return { ...pacingSetting(committed, registry),
          note: "Pacing settings saved. Refresh failed. Showing saved limits and last known modes. Check holds before resuming work." };
      }
      const notes = current.note ? [`Pacing settings saved. ${current.note}`] : [];
      for (const id of providerIds) {
        const patch = edits.get(id)!;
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
