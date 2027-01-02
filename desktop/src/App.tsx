import { memo, Suspense, useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { isLiveTauri, type ReleasePanelsInput } from "./api";
import { BottomNav } from "./app/BottomNav";
import { ChatHost } from "./app/ChatHost";
import { buildCommandPaletteActions } from "./app/commandPaletteActions";
import { FleetEnvelopeCard, SafetyEnvelopeCard } from "./app/envelopeCards";
import { Overview } from "./app/Overview";
import { ShellDialogs } from "./app/ShellDialogs";
import { ShellHeader } from "./app/ShellHeader";
import { SubagentHost } from "./app/SubagentHost";
import { buildThreadView } from "./app/threadView";
import { UsageView } from "./app/UsageView";
import { useDaemonConnection } from "./app/useDaemonConnection";
import { useDaemonEventStream } from "./app/useDaemonEventStream";
import { useDeepLinks } from "./app/useDeepLinks";
import { useDelegates } from "./app/useDelegates";
import { useReleasePanels } from "./app/useReleasePanels";
import { useShellModals } from "./app/useShellModals";
import { useShellPreferences } from "./app/useShellPreferences";
import { useThreadActions, type ComposerState } from "./app/useThreadActions";
import { useThreadPages } from "./app/useThreadPages";
import { useThreadsDrawer } from "./app/useThreadsDrawer";
import { useWorkspaceHistory } from "./app/useWorkspaceHistory";
import { WorkView } from "./app/WorkView";
import { ShellReportsLoads } from "./Banners";
import { isBrowserDaemonActive } from "./browserDaemonTransport";
import { interactionStore } from "./components/approval-inbox/useInteractions";
import { DaemonRecoveryCard } from "./components/DaemonRecoveryCard";
import {
  loadHomeCockpitSignals,
  type HomeCardActionTarget,
  type HomeCockpitSignals,
} from "./components/home";
import { WorkbenchChatContext } from "./components/live-chat/WorkbenchChatContext";
import { firstProjectPayload } from "./components/onboarding/readinessModel";
import type { SendPromptHandler, StreamEntry } from "./components/orchestrator-page/orchestratorPageModel";
import { PanelErrorBoundary } from "./components/PanelErrorBoundary";
import type { CreatedProjectPayload } from "./components/project-create";
import { scheduleClient } from "./components/scheduled-tasks/scheduleClient";
import { refreshLocalEstop } from "./components/settings-shell/LocalEstop";
import { startDaemonEventChannelStream } from "./daemonEventChannel";
import { KeepAlive } from "./KeepAlive";
import {
  FleetGraphPanel,
  FleetSettingsView,
  ImprovementLoops,
  OrbisFlowchartView,
  PanelWorkbench,
  SafetySettingsView,
  ScheduledTasksPanel,
} from "./lazyPanels";
import { panelId, tabId } from "./NavTabs";
import { useOnboardingDaemonSync } from "./onboardingSync";
import {
  closePrompter,
  createStreamSelector,
  openPrompter,
  PROMPTER_CLOSED,
  prompterLive,
  prompterSendHandler,
  selectViewClosingPrompter,
  togglePrompter,
} from "./prompterShell";
import { formatOrchestratorLabel, formatPriorityLabel } from "./releaseUx";
import {
  destinationOf,
  DESTINATIONS,
  HomeActivity,
  rememberRoute,
  restoreRoute,
  SectionLinks,
  sectionOf,
  WorkPanel,
  type Route,
  type Section,
} from "./routeRegistry";
import type { FleetSettingsSectionId } from "./settings/FleetSettingsView";
import { MODE_LABELS } from "./shellState";
import { startVisibleInterval, usePageHidden } from "./useIdlePreload";
import { usePersistedDaemonLists } from "./usePersistedDaemonLists";

export type View = Route;

export { refreshLoadedThreadPage, type ThreadPageWindowState, type CompletionPageRefresh } from "./workspaceSnapshots";
export const VIEWS = DESTINATIONS;
export { importedLicenseSnapshot, type ReleasePanelsInput, type TokenEconomicsPayload } from "./api";
export { LicenseCard, Providers } from "./app/providerCards";
export { ProjectThreads } from "./app/ProjectThreads";
export { applyLoadResult, loadResource, type LoadState } from "./app/loadState";
export {
  CachedSnapshotStatusPill, ConnectionBadge, NOT_LIVE_SNAPSHOT_TEXT, NOT_LIVE_SOURCE_LABEL, SourceBadge, UnavailableState,
} from "./app/statusBadges";
export { FleetEnvelopeCard, Overview, SafetyEnvelopeCard };

/// How often the countdowns re-render.
const TICK_MS = 30_000;
const HOME_COCKPIT_AUX_TTL_MS = 15_000;

const StableFleetGraph = memo(FleetGraphPanel);

export function App(
  { onSendPrompt, promptEntries = [], initialView, releasePanels = {} }: {
    onSendPrompt?: SendPromptHandler;
    promptEntries?: readonly StreamEntry[];
    initialView?: View;
    releasePanels?: ReleasePanelsInput;
  } = {},
) {
  const [start] = useState(() => initialView ?? restoreRoute());
  const [view, setView] = useState<Section>(() => sectionOf(start));
  const [projectId, setProjectId] = useState("");
  const homeRequest = useRef<Promise<HomeCockpitSignals> | null>(null);
  const [homeSignals, setHomeSignals] = useState<HomeCockpitSignals | null>(null);
  const [panelNav, setPanelNav] = useState<{ panelId?: string; seq: number }>({ seq: 0 });
  const [workbenchChatVisible, setWorkbenchChatVisible] = useState(false);
  const [fleetSectionNav, setFleetSectionNav] = useState<{ section: FleetSettingsSectionId; seq: number }>({ section: "all", seq: 0 });
  const [prompter, setPrompter] = useState(() => start === "chats" ? openPrompter() : PROMPTER_CLOSED);
  const destination = prompter.open ? "chats" : destinationOf(view);
  // eslint-disable-next-line no-restricted-syntax -- persist navigation from tabs, native links and chat actions.
  useEffect(() => { rememberRoute(prompter.open ? "chats" : view); }, [prompter.open, view]);
  const [subagentsOpen, setSubagentsOpen] = useState(false);
  const [selectedSubagentId, setSelectedSubagentId] = useState<string | null>(null);
  const closeAgents = () => {
    setSubagentsOpen(false);
    setSelectedSubagentId(null);
  };
  const inspectSubagent = (id: string) => { setSelectedSubagentId(id); setSubagentsOpen(true); };
  const model = useWorkspaceHistory(selectedSubagentId);
  const prefs = useShellPreferences();
  const {
    mode, onboarding, setOnboarding, onboardingOpen, setOnboardingOpen, minimized, setMinimized,
    guideRequested, guideDismissed, themeState, setThemeState, themeCssVars,
    handleCompleteOnboarding, handleToggleMinimize, handleRestoreGuide,
  } = prefs;
  const modals = useShellModals(onboardingOpen);
  const { setAddProviderOpen, setNewProjectOpen, shellBgRef, shellInert, onViewIntent, onNewProjectIntent } = modals;

  const describeCreatedProject = useCallback((project: CreatedProjectPayload) =>
    `Created project "${project.name}" (${formatPriorityLabel(project.priority, mode)} · Orchestrator: ${formatOrchestratorLabel(project.orchestrator)}).`,
  [mode]);
  // Saves go to fw-daemon (/v1/projects, /v1/providers/custom) and are rehydrated from it, so they survive a restart.
  const browserDaemonSeen = useRef(false);
  const {
    createdProjects, projectNotice, setProjectNotice, savedProviders, savedProviderNotice, setSavedProviderNotice,
    rehydrate: rehydrateSavedLists, createProject: handleCreateProject, saveProvider: handleSaveProvider,
  } = usePersistedDaemonLists(describeCreatedProject, browserDaemonSeen);

  const daemon = useDaemonConnection(browserDaemonSeen);
  const {
    mounted, snap, source, liveStatus, initialCycleSettled, providers, pacing,
    busy, now, setNow, cachedSnapshotAtMs, connStatus, refresh,
  } = daemon;
  // eslint-disable-next-line no-restricted-syntax -- visible-page clock that re-renders countdowns.
  useEffect(() => startVisibleInterval(() => setNow(Date.now()), TICK_MS), []);
  const { livePanels, licenseSnapshot, importLicense } = useReleasePanels(
    releasePanels,
    now,
    liveStatus,
    initialCycleSettled,
  );

  const live = prompterLive(source, connStatus);
  const pageHidden = usePageHidden();
  const wasLiveRef = useRef(false);
  // eslint-disable-next-line no-restricted-syntax -- syncs owner interaction store across daemon offline/online and tray-hide transitions.
  useEffect(() => {
    if (isLiveTauri() && pageHidden) {
      interactionStore.clearSession("owner_session_required");
    }
    if (wasLiveRef.current && !live) {
      interactionStore.syncOnline(false);
    } else if (!wasLiveRef.current && live) {
      interactionStore.syncOnline(true);
    }
    wasLiveRef.current = live;
  }, [live, pageHidden]);
  useOnboardingDaemonSync(live, onboardingOpen, setOnboarding);
  // eslint-disable-next-line no-restricted-syntax -- reads Home signals from the daemon on the shell clock.
  useEffect(() => { // Refresh read-only Home cockpit signals on the shell's visible clock when Home is active.
    if (!live || view !== "overview" || prompter.open || pageHidden) {
      if (!live) {
        homeRequest.current = null;
        setHomeSignals(null);
      }
      return undefined;
    }
    if (homeSignals?.fetchedAtMs != null && now - homeSignals.fetchedAtMs < HOME_COCKPIT_AUX_TTL_MS) return;
    // A poll can rerun this effect before the previous request settles.
    if (homeRequest.current) return;
    const request = loadHomeCockpitSignals({
      live,
      isTauri: isLiveTauri(),
      isBrowserDaemon: isBrowserDaemonActive(),
    });
    homeRequest.current = request;
    void request.then((next) => {
      if (mounted.current && homeRequest.current === request) setHomeSignals(next);
    }).finally(() => {
      if (homeRequest.current === request) homeRequest.current = null;
    });
  }, [live, view, prompter.open, pageHidden, now, homeSignals]);
  // Lazily mount each composer once, then retain its drafts, files and pending
  // receipts across navigation. Closing during preparation cancels that send.
  const visited = useRef({ prompter: false, workbench: false, subagents: false });
  const composer = useRef<ComposerState>({ live, open: prompter.open, generation: 0 });
  useLayoutEffect(() => {
    visited.current.subagents ||= subagentsOpen;
    visited.current.prompter ||= prompter.open;
    visited.current.workbench ||= view === "panels";
    const previous = composer.current;
    const stale = previous.live !== live || (previous.open && !prompter.open);
    composer.current = { live, open: prompter.open, generation: previous.generation + Number(stale) };
  }, [live, prompter.open, view, subagentsOpen]);
  const canSetPacing = isLiveTauri() || live || Boolean(pacing?.offline);
  // eslint-disable-next-line no-restricted-syntax -- reloads the daemon-saved lists when the connection comes up.
  useEffect(() => { if (live) void rehydrateSavedLists(); }, [live, rehydrateSavedLists]);

  const chatSurfaceVisible = prompter.open || (view === "panels" && workbenchChatVisible);
  const pages = useThreadPages(model, live, chatSurfaceVisible);
  const stream = useDaemonEventStream(
    model,
    pages,
    live,
    (handlers) => startDaemonEventChannelStream({
      lastEventId: model.lastEventIdRef.current,
      ...handlers,
    }),
    () => {
      refreshLocalEstop();
      void refresh();
    },
  );
  const { streamPaused, delegateError, delegatesReady } = stream;
  const actions = useThreadActions({
    model, pages, live, mounted, composer, openChat: () => setPrompter(openPrompter()), inspectSubagent,
  });

  // Onboarding "Pick a project folder & start": the normal project save, then straight into its live thread.
  const handleStartFirstProject = useCallback(async (workspace: string): Promise<string | null> => {
    const id = `proj-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
    const outcome = handleCreateProject(firstProjectPayload(workspace, id), (saved) => {
      handleCompleteOnboarding(mode, onboarding.proEnvelope);
      if (saved.orchestratorThreadId) actions.handleSelectThread(saved.orchestratorThreadId);
    });
    if (outcome === undefined) return "Orbis is not connected, so the project was not saved.";
    return outcome;
  }, [handleCreateProject, handleCompleteOnboarding, actions.handleSelectThread, mode, onboarding.proEnvelope]);

  const delegates = useDelegates(model, live);
  const threadView = buildThreadView(model.workspace, live);
  const { activeThread } = threadView;
  const [selectStream] = useState(createStreamSelector);
  const activeEntries = promptEntries.length > 0 ? promptEntries : selectStream(
    activeThread, threadView.delegateList, activeThread ? model.workspace.streamingMessages[activeThread.id] : undefined,
  );
  const effectiveSendHandler = prompterSendHandler(
    onSendPrompt ?? (live ? actions.handleDaemonSendPrompt : undefined),
    live,
  );
  const drawer = useThreadsDrawer({
    live, now, savedProviders, view: threadView, actions, delegates,
    errorText: model.workspace.error ?? pages.pageError ?? delegateError,
  });

  const selectView = (id: View) => {
    model.navigationIntentRef.current++;
    if (id === "chats") { setPrompter(openPrompter()); return; }
    const next = selectViewClosingPrompter(prompter, sectionOf(id));
    setPrompter(next.prompter);
    setView(next.view);
  };
  const handleHomeNavigate = (target: HomeCardActionTarget) => {
    if (target === "subagents") { setSubagentsOpen(true); return; }
    if (target === "chats") { selectView("chats"); return; }
    if (target === "fleet") { setFleetSectionNav((prev) => ({ section: "all", seq: prev.seq + 1 })); selectView("updates"); return; }
    if (target === "peers") { setFleetSectionNav((prev) => ({ section: "fleet", seq: prev.seq + 1 })); selectView("updates"); return; }
    if (target === "usage") { selectView("providers"); return; }
    if (target === "backlog") { setPanelNav((prev) => ({ panelId: "queue-bookmarks", seq: prev.seq + 1 })); selectView("panels"); return; }
    if (target === "approvals") { selectView("approvals"); return; }
    if (target === "schedules") { selectView("schedules"); return; }
    if (target === "settings") { selectView("panels"); return; }
    if (target === "doctor") { selectView("diagnostics"); return; }
    if (target === "flowchart") { selectView("flowchart"); return; }
    selectView("work");
  };
  useDeepLinks(selectView, onViewIntent, () => setPanelNav((prev) => ({ panelId: "estop", seq: prev.seq + 1 })));

  const showGuide = !guideDismissed && (guideRequested || Boolean(snap?.data?.advice?.trim()));
  const commandPaletteActions = buildCommandPaletteActions({
    busy, chatOpen: prompter.open, threadsOpen: drawer.threadsOpen, subagentsOpen, selectView, refresh, setMinimized,
    toggleChat: () => setPrompter(togglePrompter), setThreadsOpen: drawer.setThreadsOpen,
    openSubagents: () => setSubagentsOpen(true), closeSubagents: closeAgents,
    openNewProject: () => setNewProjectOpen(true), openOnboarding: () => setOnboardingOpen(true),
  });

  return (
    <ShellReportsLoads.Provider value>
    <div className="shell" data-mode={mode} style={themeCssVars}>
      <div className="shell-main" ref={shellBgRef} aria-hidden={shellInert || undefined}>
        <ShellHeader destination={destination} selectView={selectView} prefs={prefs} modals={modals}
          status={{
            connected: connStatus?.live === true,
            loads: view === "providers" && !prompter.open
              ? [["snapshot", snap], ["provider configuration", providers], ["provider registry", pacing]]
              : [["snapshot", snap]],
          }}
          guideSnapshot={view === "overview" && !prompter.open && showGuide ? snap?.data ?? null : undefined} />
        {(prompter.open || visited.current.prompter) && (
          <ChatHost open={prompter.open} live={live} mode={mode} shellInert={shellInert} snapshot={snap?.data ?? null}
            entries={activeEntries} onSendPrompt={effectiveSendHandler} model={model} view={threadView}
            actions={actions} stream={stream} drawer={drawer} subagentsOpen={subagentsOpen}
            onOpenSubagents={() => setSubagentsOpen(true)} onCloseSubagents={closeAgents}
            onBack={() => setPrompter(closePrompter())} />
        )}
        <main className="content" id={panelId(destinationOf(view))} hidden={prompter.open} role="tabpanel" aria-labelledby={tabId(destinationOf(view))} tabIndex={0}>
          {isLiveTauri() && connStatus !== null && connStatus.transport !== "connected" && (
            <DaemonRecoveryCard onStarted={() => void refresh()} />
          )}
          <SectionLinks section={view} select={selectView} />
          {view === "approvals" && (
            <PanelErrorBoundary name="Approvals">
              <Suspense fallback={<p role="status">Loading approvals…</p>}><WorkPanel id="approval-inbox" /></Suspense>
            </PanelErrorBoundary>
          )}
          {view === "overview" && (
            <PanelErrorBoundary name="Home"><Overview
              activity={<HomeActivity live={live && !prompter.open && !streamPaused} now={now}
                running={delegatesReady && !delegateError ? threadView.workingSubagentsCount : null}
                onProject={id => { setProjectId(id); selectView("work"); }} />}
              snap={snap}
              providers={providers?.data ?? null}
              now={now}
              busy={busy}
              onRefresh={refresh}
              source={source}
              connection={connStatus}
              mode={mode}
              minimized={minimized}
              onToggleMinimize={handleToggleMinimize}
              onRestoreGuide={showGuide ? undefined : handleRestoreGuide}
              tokenEconomics={releasePanels.tokenEconomics ?? livePanels.tokenEconomics ?? null}
              cachedSnapshotAtMs={cachedSnapshotAtMs}
              projectNotice={projectNotice}
              onDismissProjectNotice={() => setProjectNotice(null)}
              live={live}
              homeSignals={live ? homeSignals : null}
              runningWorkers={delegatesReady && !delegateError ? threadView.workingSubagentsCount : null}
              totalDelegates={delegatesReady && !delegateError ? threadView.delegateList.length : null}
              orbisSnapshot={releasePanels.orbisSnapshot ?? livePanels.orbisSnapshot ?? null}
              onHomeNavigate={handleHomeNavigate}
            /></PanelErrorBoundary>
          )}
          {view === "work" && (
            <PanelErrorBoundary name="Work">
              <WorkView projects={createdProjects} projectId={projectId} onProjectChange={setProjectId}
                projectNotice={projectNotice} mode={mode} live={live && !prompter.open && !streamPaused}
                threads={Object.values(model.workspace.threads)} onOpenThread={actions.handleSelectThread}
                onNewProject={() => setNewProjectOpen(true)} onNewProjectIntent={onNewProjectIntent} />
            </PanelErrorBoundary>
          )}
          <KeepAlive active={view === "providers" && !prompter.open}>
            <PanelErrorBoundary name="Usage">
              <UsageView daemon={daemon} delegateList={threadView.delegateList} minimized={minimized}
                onToggleMinimize={handleToggleMinimize} canSetPacing={canSetPacing}
                savedProvidersCount={savedProviders.length} savedProviderNotice={savedProviderNotice}
                onAddProvider={() => setAddProviderOpen(true)} onDismissProviderNotice={() => setSavedProviderNotice(null)} />
            </PanelErrorBoundary>
          </KeepAlive>
          {view === "graph" && (
            <PanelErrorBoundary name="Orbit">
              <Suspense fallback={null}>
                <StableFleetGraph snap={snap} source={source} />
              </Suspense>
            </PanelErrorBoundary>
          )}
          <KeepAlive active={view === "schedules" && !prompter.open} deps={[]}>
            <PanelErrorBoundary name="Schedules">
              <Suspense fallback={null}>
                <ScheduledTasksPanel client={scheduleClient} />
                <ImprovementLoops />
              </Suspense>
            </PanelErrorBoundary>
          </KeepAlive>
          {(view === "panels" || visited.current.workbench) && (
            <PanelErrorBoundary name="Panels">
              <Suspense fallback={null}>
                <WorkbenchChatContext.Provider value={{ thread: threadView.activeThread, live }}>
                  <PanelWorkbench sourceKind={source?.kind ?? null} live={connStatus?.live === true}
                    visible={view === "panels" && !prompter.open}
                    requestedPanel={{ id: panelNav.panelId, seq: panelNav.seq }}
                    onChatVisibleChange={setWorkbenchChatVisible} />
                </WorkbenchChatContext.Provider>
              </Suspense>
            </PanelErrorBoundary>
          )}
          {view === "flowchart" && (
            <PanelErrorBoundary name="Flowchart">
              <Suspense fallback={null}>
                <OrbisFlowchartView
                  snapshot={releasePanels.orbisSnapshot ?? livePanels.orbisSnapshot ?? null}
                  isDemo={Boolean(releasePanels.orbisSnapshot) && source?.kind === "demo"}
                  dependencyNodes={releasePanels.orbisDependencies}
                />
              </Suspense>
            </PanelErrorBoundary>
          )}
          <KeepAlive active={view === "diagnostics" && !prompter.open}
            deps={[licenseSnapshot, Math.floor(now / 60_000), onboarding.proEnvelope, minimized]}>
            <PanelErrorBoundary name="Safety">
              <Suspense fallback={null}>
                <SafetySettingsView
                  licenseSnapshot={licenseSnapshot}
                  nowUnixSecs={Math.floor(now / 1000)}
                  onImportLicense={importLicense}
                  safetyEnvelopeCard={
                    <SafetyEnvelopeCard
                      envelope={onboarding.proEnvelope}
                      minimized={Boolean(minimized["safety-envelope"])}
                      onToggleMinimize={handleToggleMinimize}
                    />
                  }
                  onOpenOnboarding={() => setOnboardingOpen(true)}
                />
              </Suspense>
            </PanelErrorBoundary>
          </KeepAlive>
          <KeepAlive active={view === "updates" && !prompter.open} deps={[onboarding.proEnvelope, minimized, themeState, mode, fleetSectionNav.seq]}>
            <PanelErrorBoundary name="Fleet">
              <Suspense fallback={null}>
                <FleetSettingsView
                  requestedSection={{ section: fleetSectionNav.section, seq: fleetSectionNav.seq }}
                  envelope={onboarding.proEnvelope}
                  minimized={minimized}
                  onToggleMinimize={handleToggleMinimize}
                  themeState={themeState}
                  onThemeChange={setThemeState}
                  modeLabel={MODE_LABELS[mode]}
                  onOpenOnboarding={() => setOnboardingOpen(true)}
                  fleetEnvelopeCard={
                    <FleetEnvelopeCard
                      envelope={onboarding.proEnvelope}
                      minimized={Boolean(minimized["fleet-envelope"])}
                      onToggleMinimize={handleToggleMinimize}
                    />
                  }
                />
              </Suspense>
            </PanelErrorBoundary>
          </KeepAlive>
        </main>
        <BottomNav destination={destination} selectView={selectView} onViewIntent={onViewIntent} />
        {/* Keep the Stop controller mounted after first use, even while the drawer returns null. */}
        {(subagentsOpen || visited.current.subagents) && (
          <SubagentHost open={subagentsOpen} live={live} shellInert={shellInert} root={threadView.subagentTreeRoot}
            selectedId={selectedSubagentId} onSelect={setSelectedSubagentId}
            onCancelDelegate={delegates.handleCancelDelegate} onClose={closeAgents} />
        )}
      </div>
      <ShellDialogs prefs={prefs} modals={modals} commandPaletteActions={commandPaletteActions}
        onStartProject={handleStartFirstProject} onSaveProvider={handleSaveProvider} onCreateProject={handleCreateProject} />
    </div>
    </ShellReportsLoads.Provider>
  );
}
