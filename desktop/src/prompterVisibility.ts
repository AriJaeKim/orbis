import type { OrchestratorState, SendPromptHandler } from "./components/orchestrator-page/orchestratorPageModel";
import type { DashboardSnapshot } from "./types";

export const PROMPTER_LABEL = "Prompter";
export const PROMPTER_MODEL_UNKNOWN = "n/a";
export const DEFAULT_THREAD_PROVIDER = "auto";
export const DEFAULT_THREAD_MODEL = "auto";

export interface PrompterShellState {
  open: boolean;
}

export const PROMPTER_CLOSED: PrompterShellState = { open: false };

export const openPrompter = (): PrompterShellState => ({ open: true });
export const closePrompter = (): PrompterShellState => ({ open: false });
export const togglePrompter = (s: PrompterShellState): PrompterShellState => ({ open: !s.open });

/**
 * Orchestrator state from the dashboard snapshot. The snapshot carries no model or context data, so both stay
 * unknown ("n/a" / undefined) rather than invented or shown as 0.
 */
export function prompterStateFromSnapshot(snap: DashboardSnapshot | null, live: boolean): OrchestratorState {
  // Never claim "running" unless the data is live and fresh right now.
  const status = snap === null || !live ? "idle" : snap.level === "HOLD" ? "blocked" : "running";
  return { status, model: PROMPTER_MODEL_UNKNOWN };
}

/** Actual live transport: a live source AND a connection runtime that currently counts the data as live. */
export function prompterLive(source: { kind: string } | null | undefined, conn: { live: boolean } | null | undefined): boolean {
  return source?.kind === "live" && conn?.live === true;
}

/** Selecting any shell nav item leaves the Prompter and shows that view. */
export function selectViewClosingPrompter<V>(_prompter: PrompterShellState, id: V): { prompter: PrompterShellState; view: V } {
  return { prompter: closePrompter(), view: id };
}

/** Fail closed: only a real host handler on a live connection enables send; otherwise the page is read-only. */
export function prompterSendHandler(
  onSendPrompt: SendPromptHandler | undefined,
  connected: boolean,
): SendPromptHandler | undefined {
  return connected && typeof onSendPrompt === "function" ? onSendPrompt : undefined;
}
