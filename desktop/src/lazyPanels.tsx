import { lazy, type ComponentType } from "react";
import type { View } from "./App";

// Lazy-loaded desktop panels. Kept out of App.tsx so the shell only owns routing, not module wiring.
export function lazyPanel<T extends ComponentType<any>>(load: () => Promise<{ default: T }>) {
  let pending: ReturnType<typeof load> | undefined;
  const loadOnce = () => pending ??= load().catch((error: unknown) => {
    // A failed speculative load should still allow the first render to try again.
    pending = undefined;
    throw error;
  });
  return {
    Panel: lazy(loadOnce),
    preload: () => { void loadOnce().catch(() => undefined); },
  };
}

export const { Panel: TimelinePanel, preload: preloadTimeline } = lazyPanel(
  () => import("./components/timeline/TimelinePanel").then((module) => ({ default: module.TimelinePanel })),
);
export const { Panel: FleetGraphPanel, preload: preloadGraph } = lazyPanel(
  () => import("./FleetGraphPanel").then((module) => ({ default: module.FleetGraphPanel })),
);
export const { Panel: ScheduledTasksPanel, preload: preloadSchedules } = lazyPanel(
  () => import("./components/scheduled-tasks/SchedulesView").then((module) => ({ default: module.SchedulesView })),
);
export const { Panel: ImprovementLoops, preload: preloadLoops } = lazyPanel(
  () => import("./components/scheduled-tasks/ImprovementLoops").then((module) => ({ default: module.ImprovementLoops })),
);
export const { Panel: OrbisFlowchartView, preload: preloadFlowchart } = lazyPanel(
  () => import("./components/orbis-flowchart/OrbisFlowchartView").then((module) => ({ default: module.OrbisFlowchartView })),
);
export const { Panel: LicenseDiagnosticsPanel, preload: preloadDiagnostics } = lazyPanel(
  () => import("./LicenseDiagnosticsPanel").then((module) => ({ default: module.LicenseDiagnosticsPanel })),
);
export const { Panel: UpdatesPanel, preload: preloadUpdates } = lazyPanel(
  () => import("./UpdatesPanel").then((module) => ({ default: module.UpdatesPanel })),
);
export const { Panel: ThemeStudioPanel, preload: preloadThemeStudio } = lazyPanel(
  () => import("./components/theme-studio/ThemeStudioPanel").then((module) => ({ default: module.ThemeStudioPanel })),
);
export const { Panel: ThreadsWorkspaceDrawer, preload: preloadThreads } = lazyPanel(
  () => import("./ThreadsWorkspace").then((module) => ({ default: module.ThreadsWorkspaceDrawer })),
);
export const { Panel: OrchestratorPage, preload: preloadPrompter } = lazyPanel(
  () => import("./components/orchestrator-page/OrchestratorPage").then((module) => ({ default: module.OrchestratorPage })),
);
export const { Panel: OnboardingModal, preload: preloadOnboarding } = lazyPanel(
  () => import("./OnboardingModal").then((module) => ({ default: module.OnboardingModal })),
);
export const { Panel: SubagentInspectorDrawer, preload: preloadSubagents } = lazyPanel(
  () => import("./components/SubagentInspectorDrawer").then((module) => ({ default: module.SubagentInspectorDrawer })),
);
export const { Panel: T3ThreadTranscript } = lazyPanel(
  () => import("./components/T3ThreadTranscript").then((module) => ({ default: module.T3ThreadTranscript })),
);
export const { Panel: PanelWorkbench, preload: preloadWorkbench } = lazyPanel(
  () => import("./panelWorkbench/PanelWorkbench").then((module) => ({ default: module.PanelWorkbench })),
);

const viewPreloaders: Partial<Record<View, () => void>> = {
  providers: preloadTimeline,
  graph: preloadGraph,
  flowchart: preloadFlowchart,
  diagnostics: preloadDiagnostics,
  updates: () => { preloadUpdates(); preloadThemeStudio(); },
  schedules: () => { preloadSchedules(); preloadLoops(); },
  panels: preloadWorkbench,
};

export function preloadView(view: View) {
  viewPreloaders[view]?.();
}

/** Every view chunk, fetched once the shell is idle. */
export const IDLE_PRELOADS: readonly (() => void)[] = Object.values(viewPreloaders);
