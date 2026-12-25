import type { DaemonThreadRecord } from "./daemonThreads";
import type { RouteChoice } from "./components/orchestrator-page/ThreadRouteFields";

export async function providerDefaults(id: string) {
  const { toggles } = await import("./panelWorkbench/panelFeeds");
  const { object } = await import("./panelWorkbench/panelFeedModels");
  const row = object(object((await toggles()).provider_granularity)[id]);
  return { model: typeof row.model === "string" ? row.model : undefined,
    effort: typeof row.effort === "string" ? row.effort : undefined };
}

export async function resolveThreadRoute(thread: DaemonThreadRecord, request: RouteChoice,
  load?: (id: string) => Promise<RouteChoice>, model?: string, overrideEffort?: string) {
  const automatic = thread.provider === "auto" || thread.role === "project_feed";
  let defaults: RouteChoice | undefined;
  if (!automatic && ["claude", "codex", "agy", "gemini", "bonsai"].includes(thread.provider)) {
    try {
      defaults = await load?.(thread.provider === "agy" ? "gemini" : thread.provider);
    } catch {
      // Saved defaults are optional. Keep the thread and request choices available offline.
    }
  }
  const explicit = (value?: string) => value && value.toLowerCase() !== "auto" ? value : undefined;
  const selected = thread.role === "project_feed" ? undefined : explicit(thread.model)
    ?? explicit(request.model) ?? explicit(model) ?? explicit(defaults?.model);
  // The daemon applies a saved level and drops one the model lacks. Defaults must not override it.
  const saved = !explicit(request.effort) && !!explicit(thread.effort);
  const effort = saved ? undefined
    : explicit(request.effort) ?? explicit(overrideEffort) ?? explicit(defaults?.effort);
  return { automatic, selected, effort, saved };
}
