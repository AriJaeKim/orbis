import { apiJson } from "../../panelWorkbench/panelFeeds";

/// Client for the daemon's 24/7 loops (`/v1/loops/*`): improvement and autopilot loops the scheduler runs on a
/// cron cadence. Replies are validated; a malformed catalog throws instead of rendering guessed rows.

export interface LoopEntry {
  id: string;
  category: string;
  name: string;
  description: string;
  enabled: boolean;
  effectiveActive: boolean;
  inactiveReason: string | null;
  cadence: string;
  defaultCadence: string;
  provider: string;
  defaultProvider: string;
  hasOverride: boolean;
}

export interface LoopScheduler {
  mode: string;
  executes: boolean;
  degraded: boolean;
  reason: string | null;
}

export interface LoopCatalog { loops: LoopEntry[]; scheduler: LoopScheduler | null }

/// `null` resets cadence or provider to the loop default.
export interface LoopChange { enabled?: boolean; cadence?: string | null; provider?: string | null }

type Json = Record<string, unknown>;
const object = (v: unknown): Json => (typeof v === "object" && v !== null && !Array.isArray(v) ? v as Json : {});
const str = (v: unknown) => (typeof v === "string" ? v : null);

function readLoop(value: unknown): LoopEntry | null {
  const raw = object(value);
  const id = str(raw.id);
  const name = str(raw.name);
  const cadence = str(raw.cadence);
  if (!id || !name || cadence === null || typeof raw.enabled !== "boolean") return null;
  return {
    id,
    name,
    cadence,
    category: str(raw.category) ?? "",
    description: str(raw.description) ?? "",
    enabled: raw.enabled,
    effectiveActive: raw.effective_active === true,
    inactiveReason: str(raw.inactive_reason),
    defaultCadence: str(raw.default_cadence) ?? "",
    provider: str(raw.provider) ?? "",
    defaultProvider: str(raw.default_provider) ?? "",
    hasOverride: raw.has_override === true,
  };
}

export function readScheduler(value: unknown): LoopScheduler | null {
  const raw = object(value);
  const mode = str(raw.mode);
  if (!mode) return null;
  return { mode, executes: raw.executes === true, degraded: raw.degraded === true, reason: str(raw.reason) };
}

export function parseLoopCatalog(reply: unknown): LoopCatalog {
  const raw = object(reply);
  if (!Array.isArray(raw.loops)) throw new Error("Invalid loop catalog");
  const loops = raw.loops.map(readLoop).filter((loop): loop is LoopEntry => loop !== null);
  return { loops, scheduler: readScheduler(raw.scheduler) };
}

export const loopsClient = {
  list: async (): Promise<LoopCatalog> => parseLoopCatalog(await apiJson("GET", "/v1/loops/catalog")),
  async update(id: string, change: LoopChange): Promise<LoopEntry> {
    const reply = await apiJson("POST", "/v1/loops/toggle", { id, ...change });
    const loop = readLoop(object(reply).loop);
    if (object(reply).ok !== true || !loop) throw new Error("Loop update was not confirmed");
    return loop;
  },
};
export type LoopsClient = typeof loopsClient;
