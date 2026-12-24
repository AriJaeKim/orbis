import { useEffect, useRef, useState } from "react";
import type { SendPromptHandler } from "./orchestratorPageModel";

type SaveEffort = (id: string, effort: string | null) => Promise<void>;
type Thread = { id: string; provider: string; model: string; effort?: string };
type Catalog = Record<string, Record<string, string[]>>;

const CATALOG_PROVIDERS: Record<string, string> = {
  claude: "claudeAgent", codex: "codex", agy: "antigravity", gemini: "antigravity",
};
/** Levels every prompt route accepts by name. The daemon resolves the rest from the saved thread. */
const PROMPT_LEVELS = ["low", "medium", "high", "xhigh", "max"];

export async function loadEffortCatalog(): Promise<Catalog> {
  const { apiJson } = await import("../../panelWorkbench/panelFeeds");
  const { V1_ROUTES } = await import("../../generated/v1-client");
  const { providers } = await apiJson("GET", V1_ROUTES.getModelsCatalog);
  const catalog: Catalog = {};
  for (const provider of Array.isArray(providers) ? providers : []) {
    if (typeof provider?.provider !== "string" || !Array.isArray(provider.models)) continue;
    const models: Record<string, string[]> = catalog[provider.provider] = {};
    for (const model of provider.models) {
      if (typeof model?.id === "string" && Array.isArray(model.supported_effort_levels)) {
        models[model.id] = model.supported_effort_levels.filter((level: unknown) => typeof level === "string" && level !== "auto");
      }
    }
  }
  return catalog;
}

/** One thread's saved reasoning level: shown at once, saved in order, restored if a save fails. */
export function useThreadEffort(thread: Thread | undefined, typedModel: string | undefined, save: SaveEffort | undefined) {
  // Choices still being saved. "" is the default level.
  const [picks, setPicks] = useState<Record<string, string>>({});
  const [failure, setFailure] = useState<{ id: string; text: string }>();
  const [catalog, setCatalog] = useState<Catalog>();
  const saving = useRef(new Map<string, { want: string; done: Promise<void> }>());
  const id = thread?.id;
  const wanted = !!save && !!id && !catalog;

  // eslint-disable-next-line no-restricted-syntax -- reads the daemon's catalog, an external source
  useEffect(() => {
    if (!wanted) return;
    let active = true;
    // Without a catalog the common levels stay available. Opening another thread tries again.
    loadEffortCatalog().then(loaded => { if (active) setCatalog(loaded); }, () => undefined);
    return () => { active = false; };
  }, [wanted, id]);

  const model = typedModel?.trim() || thread?.model || "";
  const levels = thread && catalog?.[CATALOG_PROVIDERS[thread.provider] ?? ""]?.[model];
  const shown = id === undefined ? "" : picks[id] ?? thread?.effort ?? "";

  function pick(level: string) {
    if (!id || !save) return;
    setPicks(prev => ({ ...prev, [id]: level }));
    setFailure(undefined);
    const running = saving.current.get(id);
    if (running) {
      running.want = level;
      return;
    }
    const entry = { want: level, done: Promise.resolve() };
    saving.current.set(id, entry);
    entry.done = (async () => {
      let error: unknown;
      for (let next: string | undefined; next !== entry.want;) {
        next = entry.want;
        error = undefined;
        try {
          await save(id, next || null);
        } catch (reason) {
          error = reason ?? new Error();
        }
      }
      saving.current.delete(id);
      // The thread record now holds the last confirmed level.
      setPicks(prev => Object.fromEntries(Object.entries(prev).filter(([key]) => key !== id)));
      if (error) {
        setFailure({ id, text: "Could not save effort. " + (error instanceof Error ? error.message : "Try again.") });
      }
    })();
  }

  return {
    saves: !!save && !!id,
    shown,
    levels,
    pick,
    error: failure && failure.id === id ? failure.text : undefined,
    /** Pins a queued prompt to the level shown now. Otherwise the daemon applies the saved level. */
    toSend(local?: string): { effort?: string } {
      const level = save ? (levels?.includes(shown) && PROMPT_LEVELS.includes(shown) ? shown : undefined) : local;
      return level ? { effort: level } : {};
    },
    /** A prompt waits for its own thread's save, so the daemon never applies the previous level. */
    afterSave(handler: SendPromptHandler | undefined): SendPromptHandler | undefined {
      return handler && (request => {
        const pending = saving.current.get(request.targetThreadId ?? "")?.done;
        return pending ? pending.then(() => handler(request)) : handler(request);
      });
    },
  };
}
