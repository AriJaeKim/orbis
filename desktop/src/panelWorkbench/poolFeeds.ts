import { V1_CLIENT } from "../generated/v1-client";
import type { ProjectPoolsResponse } from "../generated/v1-contract";
import type { PoolSettings } from "../components/refill-hook/projectPoolsModel";
import { apiJson, engineSettings, toggles, type Setting } from "./panelFeeds";

/// Feeds for the Multi-Project Elastic Pools section.

type Json = Record<string, unknown>;

function poolSettings(state: Json): PoolSettings {
  const { project_pools: pools = [], host_guards: guards = [] } = engineSettings(state).slot_refill;
  if (!Array.isArray(pools) || !Array.isArray(guards)) throw new Error("Invalid pool settings");
  return { pools, guards };
}
function poolSetting(state: Json): Setting<PoolSettings> {
  const value = poolSettings(state);
  return {
    value,
    async save(next) {
      // Other engine settings may have changed since the load. Send their current values.
      const current = await toggles();
      if (JSON.stringify(poolSettings(current)) !== JSON.stringify(value)) {
        throw new Error("Pools changed elsewhere. Refresh before saving.");
      }
      const engine = engineSettings(current);
      const slot = current.engine_settings === undefined
        ? { ...engine.slot_refill, enabled: (await loadPools()).refill_enabled } : engine.slot_refill;
      return poolSetting(await toggles({ engine_settings: {
        ...engine, slot_refill: { ...slot, project_pools: next.pools, host_guards: next.guards },
      } }));
    },
  };
}
export const loadPoolSettings = async () => poolSetting(await toggles());

export async function loadPools(): Promise<ProjectPoolsResponse> {
  const reply = await V1_CLIENT.getSlotRefillPools(apiJson) as unknown as ProjectPoolsResponse;
  if (!Array.isArray(reply.projects) || !Array.isArray(reply.hosts)) throw new Error("Invalid pool status");
  return reply;
}
