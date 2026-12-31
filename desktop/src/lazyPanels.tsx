import { lazy, useState, type ComponentProps, type ComponentType } from "react";
import type { View } from "./App";

// Lazy-loaded desktop panels. Kept out of App.tsx so the shell only owns routing, not module wiring.
const failedResets: (() => void)[] = [];

/// React.lazy keeps a rejected import forever, so an error boundary calls this before it renders again.
export function retryFailedPanels() {
  failedResets.forEach((reset) => reset());
}

export function lazyPanel<T extends ComponentType<any>>(load: () => Promise<{ default: T }>) {
  let pending: ReturnType<typeof load> | undefined;
  let loaded: T | undefined;
  let failed = false;
  const loadOnce = () => pending ??= load().then(
    (module) => {
      loaded = module.default;
      return module;
    },
    (error: unknown) => {
      // A failed speculative load should still allow the first render to try again.
      pending = undefined;
      failed = true;
      throw error;
    },
  );
  let deferred = lazy(loadOnce);
  failedResets.push(() => {
    if (!failed) return;
    failed = false;
    deferred = lazy(loadOnce);
  });
  // A chunk that is already here renders at once. The choice is made once per mount, so a chunk that
  // arrives later never swaps the component type and drops panel state.
  function Panel(props: ComponentProps<T>) {
    const [Component] = useState<ComponentType<any>>(() => loaded ?? deferred);
    return <Component {...props} />;
  }
  return {
    Panel,
    ready: () => loadOnce().then(() => undefined),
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

// Modals, settings views and cards that the Overview never needs.
export const { Panel: AddProviderModal, preload: preloadAddProvider, ready: addProviderReady } = lazyPanel(
  () => import("./components/add-provider/AddProviderModal").then((module) => ({ default: module.AddProviderModal })),
);
export const { Panel: NewProjectModal, preload: preloadNewProject, ready: newProjectReady } = lazyPanel(
  () => import("./components/project-create/NewProjectModal").then((module) => ({ default: module.NewProjectModal })),
);
export const { Panel: BurnModeModelsCard, preload: preloadBurnModeModels, ready: burnModeModelsReady } = lazyPanel(
  () => import("./components/burn-mode-models/BurnModeModelsCard").then((module) => ({ default: module.BurnModeModelsCard })),
);
export const { Panel: ColabControlsCard, preload: preloadColabControls, ready: colabControlsReady } = lazyPanel(
  () => import("./components/colab-controls/ColabControlsCard").then((module) => ({ default: module.ColabControlsCard })),
);
export const { Panel: ProvidersPacing, preload: preloadProvidersPacing, ready: providersPacingReady } = lazyPanel(
  () => import("./ProvidersPacingPanel").then((module) => ({ default: module.ProvidersPacing })),
);
export const { Panel: FleetSettingsView, preload: preloadFleetSettings, ready: fleetSettingsReady } = lazyPanel(
  () => import("./settings/FleetSettingsView").then((module) => ({ default: module.FleetSettingsView })),
);
export const { Panel: SafetySettingsView, preload: preloadSafetySettings, ready: safetySettingsReady } = lazyPanel(
  () => import("./settings/SafetySettingsView").then((module) => ({ default: module.SafetySettingsView })),
);

/// Resolves once every deferred modal, settings view and card is loaded (used by the test setup).
export async function preloadDeferred(): Promise<void> {
  await Promise.allSettled([
    addProviderReady, newProjectReady, burnModeModelsReady, colabControlsReady,
    providersPacingReady, fleetSettingsReady, safetySettingsReady,
  ].map((ready) => ready()));
}

const viewPreloaders: Partial<Record<View, () => void>> = {
  providers: () => {
    preloadTimeline();
    preloadProvidersPacing();
    preloadBurnModeModels();
    preloadColabControls();
    preloadAddProvider();
    preloadNewProject();
  },
  graph: preloadGraph,
  flowchart: preloadFlowchart,
  diagnostics: () => { preloadSafetySettings(); preloadDiagnostics(); },
  updates: () => { preloadFleetSettings(); preloadUpdates(); preloadThemeStudio(); },
  schedules: () => { preloadSchedules(); preloadLoops(); },
  panels: preloadWorkbench,
};

export function preloadView(view: View) {
  viewPreloaders[view]?.();
}
