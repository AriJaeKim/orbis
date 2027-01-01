import { shareSnapshot } from "./pollSnapshot";
import { memo, Suspense, useCallback, useEffect, useLayoutEffect, useRef, useState, type CSSProperties } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  api, OFFLINE, importAndReloadLicense, importedLicenseSnapshot, isLiveTauri, isOfflineError, keepSamePanels, loadReleasePanels,
  type LiveReleasePanels, type ReleasePanelsInput, type TokenEconomicsPayload,
} from "./api";
import { isBrowserDaemonActive, isBrowserHostedOrigin, probeBrowserDaemon } from "./browserDaemonTransport";
import { LoadNotice, ShellReportsLoads, ShellStatus, StatusSlot } from "./Banners";
import {
  CACHED_SNAPSHOT_REASON, computeSnapshotAgeLabel, describeCatchingUpStatus, loadCachedSnapshot, saveCachedSnapshot,
} from "./cachedSnapshot";
import { CollapsibleCard, GUIDE_CARD_ID } from "./CollapsibleCard";
import { DaemonRecoveryCard } from "./components/DaemonRecoveryCard";
import { PanelErrorBoundary } from "./components/PanelErrorBoundary";
import { HomeCockpit, loadHomeCockpitSignals, type HomeCardActionTarget, type HomeCockpitSignals } from "./components/home";
import type { OrbisFlowSnapshot } from "./components/orbis-flowchart/orbisFlowchartState";
import type { FleetSettingsSectionId } from "./settings/FleetSettingsView";
import { restoreModalFocus } from "./modalFocus";
import type { CreatedProjectPayload } from "./components/project-create";
import { firstProjectPayload } from "./components/onboarding/readinessModel";
import {
  PUBLIC_BRAND_TITLE,
  formatOrchestratorLabel,
  formatPriorityLabel,
  isDefaultUiMode,
} from "./releaseUx";
import { BURN_MODE_MODELS_CARD_ID } from "./components/burn-mode-models/burnModeModelsModel";
import { COLAB_CONTROLS_CARD_ID } from "./components/colab-controls/colabControlsApi";
import { CommandPalette, useCommandPaletteShortcut, type CommandPaletteAction } from "./components/CommandPalette";
import { DYNAMIC_RAG_CARD_ID } from "./components/dynamic-rag/dynamicRagModel";
import {
  applyThemeVarsToElement, loadThemeStudioState, themeTokensToCssVars, type ThemeStudioState,
} from "./components/theme-studio/themeStudioState";
import { KeepAlive } from "./KeepAlive";
import { persistEnvelopeToDaemon, useOnboardingDaemonSync } from "./onboardingSync";
import { intentProps, isPageHidden, startVisibleInterval, usePageHidden } from "./useIdlePreload";
import { scheduleClient } from "./components/scheduled-tasks/scheduleClient";
import {
  FRESHNESS_LABEL, TRANSPORT_LABEL, connectionStatus, connectionStatusText, createConnectionRuntime,
  type ConnectionSnapshot, type ConnectionStatus, type WakeTrigger,
} from "./connectionRuntime";
import { delegateTargets, delegateFields, type DelegateTarget } from "./delegateTargets";
import { createDelegateDetailCoalescer } from "./delegateDetailCoalescer";
import {
  LIVE_METERS_UNAVAILABLE_TEXT, LIVE_SNAPSHOT_TEXT, SOURCE_LABEL, cancelDaemonDelegate, changeDaemonThread, connectionOutcome,
  createDaemonDelegate, createDaemonThread, fetchSourcedDashboard, getDaemonDelegate, getDaemonThreadPage,
  listDaemonDelegates, liveSourceText, metersUnavailable, sourceFromResult,
  type DaemonDelegateRun, type DaemonThreadPage, type DataSource, type ParsedSseEvent, type ThreadChange,
} from "./daemonApi";
import { DEMO_PROVIDERS, DEMO_PROVIDERS_PACING, demoSnapshot } from "./demo";
import {
  AUTH_LABEL, BURN_LABEL, HEALTH_LABEL, LICENSE_LABEL, PACE_LABEL,
  UNAVAILABLE, UNKNOWN, barWidth, countdown, errorCode, errorText, millions, paceOf, pct, reasonText,
} from "./format";
import { ModeSwitcher } from "./ModeSwitcher";
import { NavTabs, panelId, tabId } from "./NavTabs";
import { type LicenseSnapshot } from "./components/license";
import { TokenEconomicsCard } from "./components/token-economics";
import type { SendPromptHandler, StreamEntry } from "./components/orchestrator-page/orchestratorPageModel";
import {
  DEFAULT_THREAD_MODEL, DEFAULT_THREAD_PROVIDER, INITIAL_DAEMON_WORKSPACE, PROMPTER_CLOSED, PROMPTER_LABEL,
  applyPromptThreadUpdate, applyThreadChange, updateLocalPromptCount, DEFAULT_DAEMON_DEPS,
  promptUpdateMaySelectThread,
  applyAuthoritativeDelegate, applyDaemonLiveEvent, closePrompter, formatDaemonError, triageDaemonError,
  hydrateDaemonDelegatesSnapshot, openPrompter, prompterLive, prompterSendHandler, reconcileThreadsSnapshot,
  prompterStateFromThread, selectViewClosingPrompter, sendPromptToDaemonThread, createStreamSelector,
  togglePrompter, upsertDaemonDelegate, type DaemonWorkspaceState,
} from "./prompterShell";
import {
  AUTOMATIC_OVERLAP_MESSAGES, applyHistoryAppend, applyHistoryPage, applyWorkspaceEvent,
  coalesceSnapshots, expiredCursor, extendHistory, readWorkspaceSummaries,
  type WorkspaceHistory,
} from "./workspaceSnapshots";
import { createDeltaBatcher, SkipWhileHidden } from "./chatViewport";
import { DaemonEventStreamClosed } from "./daemonEvents";
import { startDaemonEventChannelStream } from "./daemonEventChannel";
import { ThreadsToggleButton } from "./ThreadsToggleButton";
import { buildDelegateSwimlanes } from "./timeline/swimlanes";
import {
  compareThreadsDesc,
  threadPinRank,
  fromDaemonThreads,
  type ThreadFilter,
} from "./threadsWorkspaceModel";
import { buildSubagentInspectorTree, countWorkingSubagents } from "./components/subagentTreeAdapter";
import { isChildLinkId } from "./threadChildLinks";
import { mapThreadRunStateToSideChatStatus, type SideChatItem } from "./components/orchestrator-page/SideChatsStrip";
import { usePersistedDaemonLists } from "./usePersistedDaemonLists";
import { useFullDelegate } from "./useFullDelegate";
import { changePacing } from "./providersPacing";
import {
  countActiveHooks, getBrowserStorage, loadGuideDismissed, loadMinimizedMap, loadMode, loadOnboardingState,
  MODE_LABELS, PRO_HOOK_DEFS, saveGuideDismissed, saveMinimizedMap, saveMode, saveOnboardingState,
  shouldShowOnboarding, toggleMinimizedId, type ExperienceMode, type OnboardingState, type ProOperatorEnvelope,
} from "./shellState";
import type {
  BurnPolicy, DashboardSnapshot, LicenseStatus, MeterRow, PacingMode, ProviderConfig, ProvidersPacingView,
} from "./types";

import {
  TimelinePanel, 
  FleetGraphPanel, 
  ScheduledTasksPanel, 
  ImprovementLoops, 
  OrbisFlowchartView, 
  ThreadsWorkspaceDrawer, preloadThreads,
  OrchestratorPage, preloadPrompter,
  OnboardingModal, preloadOnboarding,
  SubagentInspectorDrawer, preloadSubagents, T3ThreadTranscript,
  PanelWorkbench, preloadView,
  AddProviderModal, NewProjectModal, preloadNewProject, BurnModeModelsCard, ColabControlsCard, ProvidersPacing,
  FleetSettingsView, SafetySettingsView,
} from "./lazyPanels";
import { LinkHost } from "./components/LinkHost";
import { WorkbenchChatContext } from "./components/live-chat/WorkbenchChatContext";
import { ProvidersSettingsSection } from "./settings/ProvidersSettingsSection";
import { useCustomThreadLayout, useThreadDensity } from "./threadDensity";

import {
  DESTINATIONS, SECTIONS, ROUTE_KEYWORDS, HomeActivity, ProjectScope, ScopedProject, SectionLinks, WorkInbox, WorkPanel, destinationOf,
  rememberRoute, resolveRoute, restoreRoute, sectionOf, type Route, type Section,
} from "./routeRegistry";
export type View = Route;

export { refreshLoadedThreadPage, type ThreadPageWindowState, type CompletionPageRefresh } from "./workspaceSnapshots";
export const VIEWS = DESTINATIONS;
export { importedLicenseSnapshot, type ReleasePanelsInput, type TokenEconomicsPayload } from "./api";
/// How often the countdowns re-render.
const TICK_MS = 30_000;
const HOME_COCKPIT_AUX_TTL_MS = 15_000;
/// The polite live region that carries the data-source reason.
const SOURCE_REASON_ID = "data-source-reason";
/// Source badge text when the source was live but the connection runtime says the data is not fresh now.
export const NOT_LIVE_SOURCE_LABEL = "Not live";
/// Overview subtitle in place of LIVE_SNAPSHOT_TEXT when the connection runtime says the data is not live.
export const NOT_LIVE_SNAPSHOT_TEXT = "Daemon data";
/// Window events that wake the connection runtime (it probes a connected link instead of reconnecting blindly).
const WAKE_EVENTS: readonly ("focus" | "online")[] = ["focus", "online"];
/// Raised by the Tauri shell after it stores an allowlisted `orbis://view/<name>` link.
const DEEP_LINK_EVENT = "orbis:deep-link";

/// Live command state: demo fallback is populated ONLY when truly offline (!isTauri()).
/// Live Tauri errors preserve previously loaded live data without clobbering it with demo metrics.
export interface LoadState<T> {
  data: T | null;
  offline: string | null;
  error: string | null;
  errorCode: string | null;
}

export function applyLoadResult<T>(
  result: PromiseSettledResult<T>,
  previous: LoadState<T> | null,
  fallback: () => T,
  offlineEnv: boolean,
): LoadState<T> {
  if (result.status === "fulfilled") {
    return shareSnapshot(previous, { data: result.value, offline: null, error: null, errorCode: null })!;
  }
  const err = result.reason;
  if (offlineEnv && isOfflineError(err)) {
    return { data: fallback(), offline: errorText(err), error: null, errorCode: null };
  }
  const preservedLive = previous !== null && previous.offline === null && previous.data !== null ? previous.data : null;
  return shareSnapshot(previous, { data: preservedLive, offline: null, error: errorText(err), errorCode: errorCode(err) })!;
}

export async function loadResource<T>(
  fetch: () => Promise<T>,
  fallback: () => T,
  previous: LoadState<T> | null = null,
  offlineEnv: boolean = !isLiveTauri() && !isBrowserDaemonActive(),
): Promise<LoadState<T>> {
  const [settled] = await Promise.allSettled([fetch()]);
  return applyLoadResult(settled, previous, fallback, offlineEnv);
}

/// Use useLayoutEffect in browser/WebView2 (so the shell captures focus before modal effects run)
/// while avoiding React SSR warnings in renderToStaticMarkup unit tests.
const useIsomorphicLayoutEffect = typeof window !== "undefined" ? useLayoutEffect : useEffect;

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
  const [delegatesReady, setDelegatesReady] = useState(false);
  // Panels the host leaves out come from the daemon. A pasted license shows as unverified until the daemon has
  // persisted it and been re-read; the host's snapshot wins when given.
  const [importedLicense, setImportedLicense] = useState<LicenseSnapshot | null>(null);
  const [livePanels, setLivePanels] = useState<LiveReleasePanels>({});
  const homeRequest = useRef<Promise<HomeCockpitSignals> | null>(null);
  const [homeSignals, setHomeSignals] = useState<HomeCockpitSignals | null>(null);
  const [panelNav, setPanelNav] = useState<{ panelId?: string; seq: number }>({ seq: 0 });
  const [fleetSectionNav, setFleetSectionNav] = useState<{ section: FleetSettingsSectionId; seq: number }>({ section: "all", seq: 0 });
  const licenseSnapshot = releasePanels.license ?? importedLicense ?? livePanels.license ?? null;
  const [prompter, setPrompter] = useState(() => start === "chats" ? openPrompter() : PROMPTER_CLOSED);
  const destination = prompter.open ? "chats" : destinationOf(view);
  // eslint-disable-next-line no-restricted-syntax -- persist navigation from tabs, native links and chat actions.
  useEffect(() => { rememberRoute(prompter.open ? "chats" : view); }, [prompter.open, view]);
  const [threadsOpen, setThreadsOpen] = useState(false);
  const [subagentsOpen, setSubagentsOpen] = useState(false);
  const [selectedSubagentId, setSelectedSubagentId] = useState<string | null>(null);
  const closeAgents = () => {
    setSubagentsOpen(false);
    setSelectedSubagentId(null);
  };
  const [cmdkOpen, setCmdkOpen] = useState(false);
  const [addProviderOpen, setAddProviderOpen] = useState(false);
  const [newProjectOpen, setNewProjectOpen] = useState(false);
  const [threadFilter, setThreadFilter] = useState<ThreadFilter>("all");
  const [threadSearch, setThreadSearch] = useState("");
  const [delegateDrafts, setDelegateDrafts] = useState<Record<string, { text: string; revision: number }>>({});
  const delegateDraftsRef = useRef(delegateDrafts);
  delegateDraftsRef.current = delegateDrafts;
  const delegateDraftRevRef = useRef(0);
  const [delegateBusyByThread, setDelegateBusyByThread] = useState<Record<string, number>>({});
  const [history, setHistory] = useState<WorkspaceHistory>({
    workspace: INITIAL_DAEMON_WORKSPACE, pages: {}, recent: [],
  });
  const { workspace, pages: threadPageById } = history;
  const setWorkspace = useCallback((update: (state: DaemonWorkspaceState) => DaemonWorkspaceState) => {
    setHistory(prev => ({ ...prev, workspace: update(prev.workspace) }));
  }, []);
  const [deltas] = useState(() => createDeltaBatcher(batch =>
    setHistory(prev => ({ ...prev, workspace: batch.reduce(applyWorkspaceEvent, prev.workspace) }))));
  const setThreadPageById = useCallback((update: (pages: WorkspaceHistory["pages"]) => WorkspaceHistory["pages"]) => {
    setHistory(prev => {
      const pages = update(prev.pages);
      return pages === prev.pages ? prev : { ...prev, pages };
    });
  }, []);
  const workspaceRef = useRef(workspace);
  workspaceRef.current = workspace;
  const navigationIntentRef = useRef(0);
  const threadPageGenerationRef = useRef<Record<string, number>>({});
  const nextThreadPageGeneration = useCallback((threadId: string) => {
    const generation = (threadPageGenerationRef.current[threadId] ?? 0) + 1;
    threadPageGenerationRef.current[threadId] = generation;
    return generation;
  }, []);
  const clearPageLoading = useCallback((threadId: string, generation: number) => {
    if (threadPageGenerationRef.current[threadId] !== generation) return;
    setThreadPageById((prev) => {
      const state = prev[threadId];
      return state?.loading ? { ...prev, [threadId]: { ...state, loading: false } } : prev;
    });
  }, []);
  const lastEventIdRef = useRef<string | null>(null);
  const delegateSeqRef = useRef(0);
  useFullDelegate(selectedSubagentId, workspace, setWorkspace, delegateSeqRef);
  const [mode, setMode] = useState<ExperienceMode>(() => loadMode());
  const [onboarding, setOnboarding] = useState<OnboardingState>(() => loadOnboardingState());
  const [onboardingOpen, setOnboardingOpen] = useState(() =>
    shouldShowOnboarding(loadOnboardingState(), getBrowserStorage() !== null),
  );
  const [minimized, setMinimized] = useState<Record<string, boolean>>(() => loadMinimizedMap());
  const [guideRequested, setGuideRequested] = useState(false);
  const [guideDismissed, setGuideDismissed] = useState<boolean>(() => loadGuideDismissed());
  const [themeState, setThemeState] = useState<ThemeStudioState>(() => loadThemeStudioState());
  const initialCachedRef = useRef(isLiveTauri() ? loadCachedSnapshot(getBrowserStorage()) : null);
  const [cachedSnapshotAtMs, setCachedSnapshotAtMs] = useState<number | null>(
    () => initialCachedRef.current?.cachedAtMs ?? null,
  );
  const [snap, setSnap] = useState<LoadState<DashboardSnapshot> | null>(() =>
    initialCachedRef.current
      ? { data: initialCachedRef.current.snapshot, offline: null, error: null, errorCode: null }
      : null,
  );
  const [providers, setProviders] = useState<LoadState<ProviderConfig> | null>(null);
  const [pacing, setPacing] = useState<LoadState<ProvidersPacingView> | null>(null);
  const [pendingId, setPendingId] = useState<string | null>(null);
  const [pacingError, setPacingError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [now, setNow] = useState(Date.now());
  const themeCssVars = themeTokensToCssVars(themeState) as CSSProperties;

  useIsomorphicLayoutEffect(() => {
    if (typeof document !== "undefined") {
      applyThemeVarsToElement(themeState, document.documentElement);
    }
  }, [themeState]);

  const modeSwitcherBtnRef = useRef<HTMLButtonElement | null>(null);
  const shellBgRef = useRef<HTMLDivElement | null>(null);
  const modalOpener = useRef<HTMLElement | null>(null);

  const handleSelectMode = useCallback((nextMode: ExperienceMode) => { setMode(nextMode); saveMode(nextMode); }, []);

  const handleCompleteOnboarding = useCallback((chosenMode: ExperienceMode, proEnvelope: ProOperatorEnvelope) => {
    const nextState: OnboardingState = { completed: true, skipped: false, mode: chosenMode, proEnvelope };
    setMode(chosenMode); saveMode(chosenMode);
    setOnboarding(nextState); saveOnboardingState(nextState);
    setOnboardingOpen(false);
    if (chosenMode === "pro") void persistEnvelopeToDaemon(proEnvelope, { setOnboarding });
  }, []);

  const handleSkipOnboarding = useCallback(() => {
    const nextState: OnboardingState = {
      completed: true,
      skipped: true,
      mode: "vibe",
      proEnvelope: onboarding.proEnvelope,
    };
    setMode("vibe");
    saveMode("vibe");
    setOnboarding(nextState);
    saveOnboardingState(nextState);
    setOnboardingOpen(false);
  }, [onboarding.proEnvelope]);

  const handleCancelOnboarding = useCallback(() => {
    setOnboardingOpen(false);
  }, []);

  const modalOpen = onboardingOpen || addProviderOpen || newProjectOpen;
  const shellInert = modalOpen || cmdkOpen;
  useIsomorphicLayoutEffect(() => {
    const shell = shellBgRef.current;
    if (!shell) return;
    if (shellInert) {
      const opener = document.activeElement;
      // The Mode menu item disappears when selected. Its trigger remains in the shell.
      modalOpener.current = opener instanceof HTMLElement && shell.contains(opener) ? opener : modeSwitcherBtnRef.current;
    }
    shell.inert = shellInert;
    if (!shellInert && modalOpener.current) {
      restoreModalFocus(modalOpener.current, modeSwitcherBtnRef.current);
      modalOpener.current = null;
    }
  }, [shellInert]);

  // Returning from a palette command also fires onFocus on the original tab or menu item.
  const onViewIntent = (id: View) => {
    if (modalOpener.current) return;
    if (id === "chats") preloadPrompter();
    else if (id === "work") preloadNewProject();
    else {
      preloadView(sectionOf(id));
      if (id === "fleet" || id === "system") preloadView("graph");
      if (id === "system") preloadView("providers");
    }
  };
  const onNewProjectIntent = useCallback(() => {
    if (!modalOpener.current) preloadNewProject();
  }, []);

  const toggleCommandPalette = useCallback(() => {
    if (modalOpen) return;
    setCmdkOpen((open) => !open);
  }, [modalOpen]);
  useCommandPaletteShortcut(toggleCommandPalette);

  const describeCreatedProject = useCallback((project: CreatedProjectPayload) =>
    `Created project "${project.name}" (${formatPriorityLabel(project.priority, mode)} · Orchestrator: ${formatOrchestratorLabel(project.orchestrator)}).`,
  [mode]);
  // Saves go to fw-daemon (/v1/projects, /v1/providers/custom) and are rehydrated from it, so they survive a restart.
  const browserDaemonSeen = useRef(false);
  const {
    createdProjects, projectNotice, setProjectNotice, savedProviders, savedProviderNotice, setSavedProviderNotice,
    rehydrate: rehydrateSavedLists, createProject: handleCreateProject, saveProvider: handleSaveProvider,
  } = usePersistedDaemonLists(describeCreatedProject, browserDaemonSeen);

  const handleToggleMinimize = useCallback((id: string) => {
    setMinimized((prev) => {
      const next = toggleMinimizedId(prev, id);
      saveMinimizedMap(next);
      return next;
    });
  }, []);

  const handleDismissGuide = useCallback(() => {
    setGuideDismissed(true);
    saveGuideDismissed(true);
  }, []);

  const handleRestoreGuide = useCallback(() => {
    setGuideRequested(true);
    setGuideDismissed(false);
    saveGuideDismissed(false);
  }, []);

  const [source, setSource] = useState<DataSource | null>(() =>
    initialCachedRef.current ? { kind: "snapshot", reason: CACHED_SNAPSHOT_REASON } : null,
  );
  const inFlight = useRef(false);
  const mounted = useRef(false);
  const earlyWakeUsed = useRef(false);
  const pacingRevision = useRef(0);
  // Step 13: the single owner of daemon retry state, and its one pending retry timer.
  const connection = useRef(createConnectionRuntime());
  const retryTimer = useRef<number | null>(null);
  const [conn, setConn] = useState<ConnectionSnapshot | null>(null);

  const runCycle = useCallback(async (trigger: WakeTrigger) => {
    if (inFlight.current) return;
    const tauri = isLiveTauri();
    const browser = !tauri && isBrowserHostedOrigin();
    const tracked = tauri || browser;
    if (tracked) {
      // Give a resumed browser one immediate probe without letting focus storms bypass backoff.
      const resume = browser && (trigger === "online" || trigger === "focus");
      const early = resume && !earlyWakeUsed.current && connection.current.retryDelayMs() !== null;
      if (connection.current.wake(early ? "manual" : trigger) === "wait") {
        rearmRetry();
        return;
      }
      earlyWakeUsed.current = early;
    } else if (trigger !== "manual") {
      return;
    }
    inFlight.current = true;
    setBusy(true);
    // A suspended tab may have missed the clock tick that made its last snapshot stale.
    if (browser) setNow(Date.now());
    // Revalidate even a cached positive or negative probe. Provider calls require an active browser transport.
    const reachable = !browser || await probeBrowserDaemon({ force: true });
    if (!mounted.current) return;
    if (browser && reachable) browserDaemonSeen.current = true;
    const offlineEnv = !tracked || (browser && !browserDaemonSeen.current);
    const unavailable: PromiseRejectedResult = {
      status: "rejected",
      reason: offlineEnv ? OFFLINE : { code: "unreachable", message: "The daemon health check failed." },
    };
    const readRevision = pacingRevision.current;
    const [sourcedRes, provRes, pacingRes] = reachable ? await Promise.allSettled([
      fetchSourcedDashboard(api.liveView, api.dashboard).then((result) => ({
        ...result,
        receivedAtMs: result.source.kind === "live" ? (result.receivedAtMs ?? Date.now()) : result.receivedAtMs,
      })),
      api.providers(), api.providersPacing(),
    ]) : [unavailable, unavailable, unavailable] as const;
    if (!mounted.current) return;
    const dashRes: PromiseSettledResult<DashboardSnapshot> =
      sourcedRes.status === "fulfilled" ? { status: "fulfilled", value: sourcedRes.value.snapshot } : sourcedRes;
    if (tracked) {
      const outcome = connectionOutcome(sourcedRes, Date.now());
      if (outcome === null && browser) connection.current.fail("transient");
      else if (outcome === null) connection.current.cancel();
      else if (outcome.ok) connection.current.deliver(outcome.dataAsOfMs);
      else connection.current.fail(outcome.kind);
      const nextConnection = connection.current.snapshot();
      setConn(prev => shareSnapshot(prev, nextConnection));
      rearmRetry();
    }
    const completedAtMs = Date.now();
    // Only a live poll advances the cached receipt time or overwrites the saved snapshot.
    if (sourcedRes.status === "fulfilled") {
      const { snapshot, source, receivedAtMs } = sourcedRes.value;
      if (snapshot.demo) {
        setCachedSnapshotAtMs(null);
      } else if (source.kind === "live" && typeof receivedAtMs === "number") {
        setCachedSnapshotAtMs(receivedAtMs);
        saveCachedSnapshot(snapshot, receivedAtMs, getBrowserStorage());
      }
    }
    setSnap((prev) => applyLoadResult(dashRes, prev, () => demoSnapshot(), offlineEnv));
    setSource((prev) => shareSnapshot(prev, sourceFromResult(sourcedRes, prev, offlineEnv)));
    setProviders((prev) => applyLoadResult(provRes, prev, () => DEMO_PROVIDERS, offlineEnv));
    if (readRevision === pacingRevision.current) {
      setPacing((prev) => offlineEnv && prev?.offline
        ? prev
        : applyLoadResult(pacingRes, prev, () => DEMO_PROVIDERS_PACING, offlineEnv));
      setPacingError(null);
    }
    setNow(completedAtMs);
    setBusy(false);
    inFlight.current = false;
  }, []);

  /// Keep exactly one retry timer, armed from the runtime's pending retry (if any). Touches refs only.
  function rearmRetry() {
    if (retryTimer.current !== null) window.clearTimeout(retryTimer.current);
    // No retry is armed while hidden; showing the window runs a cycle that arms it again.
    const delay = isPageHidden() ? null : connection.current.retryDelayMs();
    retryTimer.current = delay === null ? null : window.setTimeout(() => void runCycle("retry_timer"), delay);
  }

  const refresh = useCallback(() => runCycle("manual"), [runCycle]);

  const setPacingMode = useCallback(async (providerId: string, mode: PacingMode) => {
    setPendingId(providerId);
    setPacingError(null);
    const change = await changePacing(pacing, providerId, mode, !isLiveTauri() && !isBrowserDaemonActive());
    // A refresh started before the save settled may still carry the old mode.
    pacingRevision.current++;
    if (!change.actionError) setPacing(change.state);
    setPacingError(change.actionError);
    setPendingId(null);
  }, [pacing]);

  useEffect(() => {
    mounted.current = true;
    void refresh();
    return () => { mounted.current = false; };
  }, [refresh]);
  useEffect(() => {
    if (!isLiveTauri() && !isBrowserHostedOrigin()) return undefined;
    // The visibility handler below already refreshes on return, so the interval does not tick on resume.
    const stopRefreshTimer = startVisibleInterval(
      () => void runCycle("periodic"), connection.current.config.staleThresholdMs / 2, false,
    );
    const handlers = WAKE_EVENTS.map((name) => [name, () => { if (!isPageHidden()) void runCycle(name); }] as const);
    handlers.forEach(([name, h]) => window.addEventListener(name, h));
    const onVisibility = () => {
      if (isPageHidden()) {
        if (retryTimer.current !== null) window.clearTimeout(retryTimer.current);
        retryTimer.current = null;
        return;
      }
      if (document.visibilityState === "visible") void runCycle("focus");
    };
    document.addEventListener("visibilitychange", onVisibility);
    return () => {
      stopRefreshTimer();
      document.removeEventListener("visibilitychange", onVisibility);
      handlers.forEach(([name, h]) => window.removeEventListener(name, h));
      if (retryTimer.current !== null) window.clearTimeout(retryTimer.current);
      retryTimer.current = null;
    };
  }, [runCycle]);
  const connStatus = conn === null ? null : connectionStatus(conn, now, connection.current.config);
  useEffect(() => startVisibleInterval(() => setNow(Date.now()), TICK_MS), []);
  useEffect(() => { // Re-read the daemon-fed release panels on every tick; the commands are Tauri-only.
    if (!isLiveTauri()) return undefined;
    let current = true;
    void loadReleasePanels(releasePanels).then((next) => { if (current) setLivePanels((prev) => keepSamePanels(prev, next)); });
    return () => { current = false; };
  }, [now, releasePanels.tokenEconomics, releasePanels.license, releasePanels.orbisSnapshot]);

  const live = prompterLive(source, connStatus);
  useOnboardingDaemonSync(live, onboardingOpen, setOnboarding);
  useEffect(() => { // Refresh read-only Home cockpit signals on the shell's visible clock when Home is active.
    if (!live || view !== "overview" || prompter.open) {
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
  }, [live, view, prompter.open, now, homeSignals]);
  // Lazily mount each composer once, then retain its drafts, files and pending
  // receipts across navigation. Closing during preparation cancels that send.
  const visited = useRef({ prompter: false, workbench: false, subagents: false });
  const composer = useRef({ live, open: prompter.open, generation: 0 });
  useLayoutEffect(() => {
    visited.current.subagents ||= subagentsOpen;
    visited.current.prompter ||= prompter.open;
    visited.current.workbench ||= view === "panels";
    const previous = composer.current;
    const stale = previous.live !== live || (previous.open && !prompter.open);
    composer.current = { live, open: prompter.open, generation: previous.generation + Number(stale) };
  }, [live, prompter.open, view, subagentsOpen]);
  const canSetPacing = isLiveTauri() || live || Boolean(pacing?.offline);
  useEffect(() => { if (live) void rehydrateSavedLists(); }, [live, rehydrateSavedLists]);
  const defaultProvider = DEFAULT_THREAD_PROVIDER;
  const defaultModel = DEFAULT_THREAD_MODEL;

  const editsDuringScan = useRef<Set<string> | null>(null);
  const requestLatest = useRef<(() => Promise<void>) | null>(null);
  const [snapshotRevision, setSnapshotRevision] = useState(0);
  const [pageError, setPageError] = useState<string | null>(null);
  const retrySummaries = useRef<(() => Promise<void>) | null>(null);
  const [summaryError, setSummaryError] = useState<string | null>(null);
  const [delegateError, setDelegateError] = useState<string | null>(null);
  const refreshSelectedPage = useCallback(async (id: string, replace = false) => {
    const generation = nextThreadPageGeneration(id);
    const current = () => threadPageGenerationRef.current[id] === generation
      && workspaceRef.current.selectedThreadId === id;
    try {
      const page = await getDaemonThreadPage(id);
      if (!current()) return;
      if (page.thread.id !== id) throw new Error("Received a page for a different thread.");
      setPageError(null);
      // Invalidate any older request still using the previous cursor.
      nextThreadPageGeneration(id);
      deltas.flush();
      setHistory(prev => prev.workspace.selectedThreadId === id ? applyHistoryPage(prev, page, replace) : prev);
    } catch (err) {
      if (!current()) return;
      setThreadPageById(prev => ({ ...prev, [id]: {
        ...(prev[id] ?? { cursor: null, hasMore: false }), loading: false, refreshNeeded: true,
      } }));
      setPageError(formatDaemonError(err, "Failed to load thread."));
    }
  }, [nextThreadPageGeneration, setThreadPageById]);

  // Scope queued completions to this selection. Leaving and returning to the same
  // thread must not revive a request from the previous visit.
  useLayoutEffect(() => {
    const id = workspace.selectedThreadId;
    setPageError(null);
    if (!id || !live || (!isLiveTauri() && !isBrowserDaemonActive())) return;
    let active = true;
    requestLatest.current = coalesceSnapshots(() => refreshSelectedPage(id), () => active);
    return () => {
      active = false;
      requestLatest.current = null;
      clearPageLoading(id, nextThreadPageGeneration(id));
    };
  }, [workspace.selectedThreadId, live, refreshSelectedPage, nextThreadPageGeneration, clearPageLoading]);

  // Cold start, explicit selection, archive/delete fallback and replay recovery.
  useEffect(() => {
    void requestLatest.current?.();
  }, [live, workspace.selectedThreadId, snapshotRevision]);

  // A hidden page holds no event stream; the stream resumes from the last event id when it is shown. It stays
  // open while a reply is still arriving: a local send in flight (follow-ups queue only behind one) or the
  // selected thread streaming.
  const replying = Boolean(workspace.localPromptCount
    || (workspace.selectedThreadId && workspace.streamingMessages[workspace.selectedThreadId]));
  const streamPaused = usePageHidden() && !replying;
  useEffect(() => {
    if ((!isLiveTauri() && !isBrowserDaemonActive()) || !live || streamPaused) return undefined;
    let disposed = false;
    const active = () => !disposed;
    const refreshThreads = coalesceSnapshots(async () => {
      const changed = new Set<string>();
      editsDuringScan.current = changed;
      const intent = navigationIntentRef.current;
      const { rows, error } = await readWorkspaceSummaries(active);
      if (disposed) return;
      editsDuringScan.current = null;
      const selected = workspaceRef.current.selectedThreadId;
      if (selected && intent !== navigationIntentRef.current && !rows.some(row => row.id === selected)) {
        changed.add(selected);
      }
      setWorkspace(prev => reconcileThreadsSnapshot(prev, rows, error === null, changed));
      setSummaryError(error);
      setSnapshotRevision(revision => revision + 1);
    }, active);
    const refreshDelegates = coalesceSnapshots(async () => {
      const seq = delegateSeqRef.current;
      try {
        const delegates = await listDaemonDelegates();
        if (disposed) return;
        setWorkspace(prev => hydrateDaemonDelegatesSnapshot(prev, delegates, seq));
        setDelegateError(null);
        setDelegatesReady(true);
      } catch (err) {
        if (!disposed) setDelegateError(formatDaemonError(err, "Unable to load delegates."));
      }
    }, active);
    const refreshDaemonWorkspace = () => {
      void refreshThreads();
      void refreshDelegates();
    };
    retrySummaries.current = refreshThreads;
    refreshDaemonWorkspace();
    if (!isLiveTauri()) return () => { disposed = true; retrySummaries.current = null; };
    const delegateDetails = createDelegateDetailCoalescer({
      fetchDelegate: getDaemonDelegate,
      onDelegate: (d, atSeq) => setWorkspace((prev) => applyAuthoritativeDelegate(prev, d, atSeq)),
    });
    const handle = startDaemonEventChannelStream({
      lastEventId: lastEventIdRef.current,
      onEvent: (parsed: ParsedSseEvent) => {
        if (parsed.event.type === "thread_message_delta" && !parsed.event.done) {
          deltas.push(parsed);
          return;
        }
        deltas.flush();
        if (parsed.event.type === "delegate_state_changed") {
          const eventSeq = ++delegateSeqRef.current;
          setWorkspace((prev) => applyDaemonLiveEvent(prev, parsed.event, parsed.id, eventSeq));
          delegateDetails.request(parsed.event.task_id, eventSeq);
          if (parsed.id) lastEventIdRef.current = parsed.id;
          return;
        }
        setWorkspace((prev) => applyWorkspaceEvent(prev, parsed));
        if (parsed.id || parsed.event.type === "stream_reset" || parsed.event.type === "lagged") {
          lastEventIdRef.current = parsed.id;
        }
        if (parsed.event.type === "thread_message_delta" && parsed.event.done) {
          const threadId = parsed.event.thread_id;
          if (workspaceRef.current.selectedThreadId === threadId) void requestLatest.current?.();
          else if (!workspaceRef.current.threads[threadId]) void refreshThreads();
        }
      },
      onResnapshot: () => { deltas.flush(); refreshDaemonWorkspace(); },
      onError: (err) => {
        const recovery = err instanceof DaemonEventStreamClosed ? err.recovery : null;
        if (recovery) lastEventIdRef.current = recovery.id;
        deltas.flush();
        void refreshDaemonWorkspace();
        setWorkspace((prev) => ({
          ...(recovery ? applyDaemonLiveEvent(prev, recovery.event, recovery.id) : prev),
          sseStatus: "fallback",
        }));
      },
    });
    return () => {
      disposed = true;
      retrySummaries.current = null;
      lastEventIdRef.current = handle.lastEventId();
      handle.stop();
      deltas.flush();
      delegateDetails.dispose();
    };
  }, [live, streamPaused]);

  const handleSelectThread = useCallback((threadId: string) => {
    const { threads, delegates } = workspaceRef.current;
    if (isChildLinkId(threadId) || (!threads[threadId] && delegates[threadId])) {
      setSelectedSubagentId(threadId);
      setSubagentsOpen(true);
      return;
    }
    navigationIntentRef.current += 1;
    setWorkspace((prev) => ({ ...prev, selectedThreadId: threadId, error: null }));
    setPrompter(openPrompter());
    if (live && workspaceRef.current.selectedThreadId === threadId) {
      const state = threadPageById[threadId];
      if (state?.loading || state?.refreshNeeded) void requestLatest.current?.();
    }
  }, [live, threadPageById]);

  // Onboarding "Pick a project folder & start": the normal project save, then straight into its live thread.
  const handleStartFirstProject = useCallback(async (workspace: string): Promise<string | null> => {
    const id = `proj-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
    const outcome = handleCreateProject(firstProjectPayload(workspace, id), (saved) => {
      handleCompleteOnboarding(mode, onboarding.proEnvelope);
      if (saved.orchestratorThreadId) handleSelectThread(saved.orchestratorThreadId);
    });
    if (outcome === undefined) return "Orbis is not connected, so the project was not saved.";
    return outcome;
  }, [handleCreateProject, handleCompleteOnboarding, handleSelectThread, mode, onboarding.proEnvelope]);

  const handleLoadOlderMessages = useCallback(async (fillGap = false) => {
    const threadId = workspace.selectedThreadId;
    const pageState = threadId ? threadPageById[threadId] : undefined;
    const cursor = fillGap ? pageState?.gapCursor : pageState?.hasMore && pageState.cursor;
    if (!live || !threadId || !pageState || !cursor || pageState.loading) return;
    const generation = threadPageGenerationRef.current[threadId] ?? 0;
    setThreadPageById((prev) => ({ ...prev, [threadId]: { ...pageState, loading: true } }));
    try {
      const page = await getDaemonThreadPage(threadId, cursor);
      if (page.thread.id !== threadId) throw new Error("Received a page for a different thread.");
      if (threadPageGenerationRef.current[threadId] !== generation) return;
      setHistory(prev => extendHistory(prev, page, fillGap));
    } catch (err) {
      if (threadPageGenerationRef.current[threadId] !== generation) return;
      if (expiredCursor(err)) {
        await refreshSelectedPage(threadId, true);
        return;
      }
      setThreadPageById((prev) => ({ ...prev, [threadId]: { ...pageState, loading: false } }));
      setWorkspace((prev) => ({ ...prev, error: formatDaemonError(err, "Failed to load older messages.") }));
    }
  }, [live, threadPageById, workspace.selectedThreadId, refreshSelectedPage]);

  const handleRefreshThreadHistory = useCallback(async () => {
    const threadId = workspace.selectedThreadId;
    if (!live || !threadId) return;
    setThreadPageById(prev => ({ ...prev, [threadId]: { ...(prev[threadId] ?? { cursor: null, hasMore: false }), loading: true } }));
    await refreshSelectedPage(threadId, true);
  }, [live, workspace.selectedThreadId, refreshSelectedPage]);

  const handleChangeThread = async (id: string, change: ThreadChange) => {
    if (change.type === "delete" && workspaceRef.current.promptInFlight) {
      throw new Error("Wait for the current prompt to finish before deleting a thread.");
    }
    const updated = await changeDaemonThread(id, change).catch((error) => {
      throw new Error(formatDaemonError(error, "Unable to update this thread."));
    });
    editsDuringScan.current?.add(id);
    if (!updated || updated.archived) nextThreadPageGeneration(id);
    setThreadPageById((previous) => {
      const page = previous[id];
      if (!page) return previous;
      const next = { ...previous };
      if (updated) next[id] = updated.archived ? { ...page, loading: false } : page;
      else delete next[id];
      return next;
    });
    // A prompt waiting for this save reads the ref before React renders again.
    workspaceRef.current = applyThreadChange(workspaceRef.current, id, updated);
    setWorkspace((previous) => applyThreadChange(previous, id, updated));
  };

  const handleCreateThread = useCallback(async () => {
    if (!live) {
      setWorkspace((prev) => ({ ...prev, error: "Live daemon is not connected." }));
      return;
    }
    const intent = ++navigationIntentRef.current;
    try {
      const created = await createDaemonThread({
        title: "New Thread",
        provider: defaultProvider,
        model: defaultModel,
      });
      editsDuringScan.current?.add(created.id);
      setWorkspace((prev) => ({
        ...prev,
        threads: { ...prev.threads, [created.id]: created },
        selectedThreadId: intent === navigationIntentRef.current ? created.id : prev.selectedThreadId,
        error: null,
      }));
      if (intent === navigationIntentRef.current) setPrompter(openPrompter());
    } catch (err) {
      setWorkspace((prev) => ({ ...prev, error: formatDaemonError(err, "Failed to create thread.") }));
    }
  }, [defaultModel, defaultProvider, live]);

  const handleDaemonSendPrompt: SendPromptHandler = useCallback(async (request) => {
    const id = request.targetThreadId ?? workspaceRef.current.selectedThreadId;
    const active = id ? workspaceRef.current.threads[id] : null;
    if (id && (!active || active.id !== id || active.archived)) {
      return { accepted: false, error: "Original thread unavailable. Check the thread before retrying." };
    }
    const navigationIntent = navigationIntentRef.current;
    const generation = composer.current.generation;
    const isCurrent = () => {
      if (!mounted.current || !composer.current.live || composer.current.generation !== generation) return false;
      if (!id) return navigationIntentRef.current === navigationIntent;
      const current = workspaceRef.current.threads[id];
      return !!current && !current.archived && current.created_at === active?.created_at;
    };
    setWorkspace((prev) => ({ ...updateLocalPromptCount(prev, 1), error: null }));
    try {
      // The shell returns just a thread. Keep this send's page envelope alongside
      // it so the callback can commit messages and the corresponding cursor once.
      let recordedPage: DaemonThreadPage | undefined;
      const res = await sendPromptToDaemonThread({
        isCurrent,
        thread: active,
        request,
        provider: defaultProvider,
        model: defaultModel,
        onThreadUpdated: (updated, stage) => {
          editsDuringScan.current?.add(updated.id);
          if (stage === "created") {
            const select = promptUpdateMaySelectThread(stage, navigationIntent, navigationIntentRef.current);
            setWorkspace(prev => applyPromptThreadUpdate(prev, updated, select));
            return;
          }
          const page = recordedPage?.thread === updated ? recordedPage : undefined;
          if (!page && updated.messages.length > AUTOMATIC_OVERLAP_MESSAGES) {
            // Large appends carry no page boundary. Reuse the bounded reader.
            if (workspaceRef.current.selectedThreadId === updated.id) void requestLatest.current?.();
            return;
          }
          nextThreadPageGeneration(updated.id);
          deltas.flush();
          setHistory(prev => page ? applyHistoryPage(prev, page) : applyHistoryAppend(prev, updated));
        },
      }, {
        ...DEFAULT_DAEMON_DEPS,
        getThread: async id => {
          recordedPage = await getDaemonThreadPage(id);
          if (recordedPage.thread.id !== id) throw new Error("Received a page for a different thread.");
          return recordedPage.thread;
        },
      });
      setWorkspace(prev => updateLocalPromptCount(prev, -1));
      return { accepted: res.accepted };
    } catch (err) {
      const triage = triageDaemonError(err, "Prompt failed; check daemon connection.");
      setWorkspace((prev) => ({
        ...updateLocalPromptCount(prev, -1),
        error: triage.guidance,
      }));
      return { accepted: false, error: triage.guidance };
    }
  }, [nextThreadPageGeneration, defaultModel, defaultProvider]);

  const handleDelegateDraftChange = useCallback((parentThreadId: string, text: string) => {
    const nextRevision = ++delegateDraftRevRef.current;
    setDelegateDrafts((prev) => {
      const next = {
        ...prev,
        [parentThreadId]: { text, revision: nextRevision },
      };
      delegateDraftsRef.current = next;
      return next;
    });
  }, []);

  const [delegateTarget, setDelegateTarget] = useState<DelegateTarget>();
  const handleLaunchDelegate = useCallback(async (parentThreadId: string, prompt: string) => {
    if (!live) return;
    const parent = workspace.threads[parentThreadId];
    const submittedRevision = delegateDraftsRef.current[parentThreadId]?.revision ?? 0;
    setDelegateBusyByThread((prev) => ({
      ...prev,
      [parentThreadId]: (prev[parentThreadId] ?? 0) + 1,
    }));
    try {
      const res = await createDaemonDelegate({
        parent_thread_id: parentThreadId,
        ...delegateFields(delegateTarget ?? { provider: parent?.provider || defaultProvider,
          model: parent?.model || defaultModel, label: "Parent" }),
        prompt,
      });
      const seq = ++delegateSeqRef.current;
      setWorkspace((prev) => upsertDaemonDelegate(prev, res.delegate, seq));
      setDelegateDrafts((prev) => {
        const current = prev[parentThreadId];
        if (!current || current.revision !== submittedRevision) {
          return prev;
        }
        const next = { ...prev };
        delete next[parentThreadId];
        delegateDraftsRef.current = next;
        return next;
      });
    } catch (err) {
      setWorkspace((prev) => ({ ...prev, error: formatDaemonError(err, "Failed to launch delegate.") }));
    } finally {
      setDelegateBusyByThread((prev) => {
        const count = (prev[parentThreadId] ?? 1) - 1;
        if (count <= 0) {
          const next = { ...prev };
          delete next[parentThreadId];
          return next;
        }
        return { ...prev, [parentThreadId]: count };
      });
    }
  }, [defaultModel, defaultProvider, delegateTarget, live, workspace.threads]);

  const handleCancelDelegate = useCallback(async (delegateId: string, reportToCaller = false) => {
    if (!live) return;
    try {
      const cancelled = await cancelDaemonDelegate(delegateId);
      const seq = ++delegateSeqRef.current;
      setWorkspace((prev) => upsertDaemonDelegate(prev, cancelled, seq));
    } catch (err) {
      if (reportToCaller) throw err;
      setWorkspace((prev) => ({ ...prev, error: formatDaemonError(err, "Failed to cancel delegate.") }));
    }
  }, [live]);

  const threadList = [...Object.values(workspace.threads), ...(workspace.childLinks ?? [])];
  const delegateList: DaemonDelegateRun[] = Object.values(workspace.delegates);
  const threadSummaries = fromDaemonThreads(threadList, delegateList);
  const activeThread = workspace.selectedThreadId ? (workspace.threads[workspace.selectedThreadId] ?? null) : null;
  const workingSubagentsCount = countWorkingSubagents(delegateList);
  const subagentTreeRoot = buildSubagentInspectorTree(
    activeThread,
    workspace.threads,
    delegateList,
    workspace.promptInFlight,
    workspace.childLinks,
  );
  const delegateIdSet = new Set(delegateList.map((d) => d.id));
  const sortedSummaries = threadSummaries.filter((thread) => !thread.archived).sort((a, b) =>
    threadPinRank(b) - threadPinRank(a) || compareThreadsDesc(a, b),
  );
  const sideChatItems: SideChatItem[] = sortedSummaries.length > 1 || delegateList.length > 0
    ? sortedSummaries.map((summary) => {
        const isThread = Boolean(workspace.threads[summary.id]);
        const delegate = workspace.delegates[summary.id];
        return {
          id: summary.id,
          title: summary.orchestratorProject ? "Orchestrator · " + summary.title : isThread || isChildLinkId(summary.id) ? summary.title : undefined,
          subtitle: !isThread ? (delegate?.summary ?? null) : null,
          kind: delegateIdSet.has(summary.id) || summary.parentThreadId !== null ? "subagent" : "thread",
          status: mapThreadRunStateToSideChatStatus(summary.runState),
          model: summary.model, hostName: summary.hostName,
          unreadCount: summary.unreadCount,
        };
      })
    : [];
  const handleSelectSideChat = useCallback((id: string, item: SideChatItem) => {
    if (workspaceRef.current.threads[id]) {
      handleSelectThread(id);
      return;
    }
    if (item.kind === "subagent") {
      setSelectedSubagentId(id);
      setSubagentsOpen(true);
    }
  }, [handleSelectThread]);
  const [selectStream] = useState(createStreamSelector);
  const activeEntries = promptEntries.length > 0 ? promptEntries : selectStream(
    activeThread, delegateList, activeThread ? workspace.streamingMessages[activeThread.id] : undefined,
  );
  const effectiveSendHandler = prompterSendHandler(
    onSendPrompt ?? (live ? handleDaemonSendPrompt : undefined),
    live,
  );
  const sseStatusText = !live
    ? "Daemon offline (read-only)"
    : workspace.sseStatus === "connected"
      ? "Live SSE connected"
      : workspace.sseStatus === "fallback"
        ? "Live SSE unavailable; using fallback"
        : null;

  const selectedThreadId = workspace.selectedThreadId;
  const activeThreadDelegates = activeThread
    ? delegateList.filter((d) => d.parent_thread_id === activeThread.id)
    : [];
  const activeExecutionStage = activeThreadDelegates.length > 0
    ? {
        title: "Execution Stage",
        phase: workspace.promptInFlight ? "Running" : undefined,
        items: activeThreadDelegates.map((d) => ({
          id: d.id,
          label: d.id,
          status: d.state,
          detail: d.summary && d.summary.trim().length > 0 ? d.summary : `${d.provider}/${d.model}`,
          isSubagent: true,
        })),
      }
    : null;
  const prompterThreadPills = sortedSummaries.map((t) => ({
    id: t.id,
    title: t.title,
    active: t.id === selectedThreadId,
    isSubagent: t.parentThreadId !== null,
    status: t.runState,
  }));
  const activeDelegateDraft = selectedThreadId ? (delegateDrafts[selectedThreadId]?.text ?? "") : "";
  const activeDelegateBusy = selectedThreadId ? (delegateBusyByThread[selectedThreadId] ?? 0) > 0 : false;
  const [threadDensity, setThreadDensity] = useThreadDensity();
  const [customThreadLayout, setCustomThreadLayout] = useCustomThreadLayout();
  const threadsDrawerProps = {
    delegateTargets: delegateTargets(savedProviders), delegateTarget, onTarget: setDelegateTarget,
    open: threadsOpen,
    threads: threadSummaries,
    selectedThreadId,
    nowEpochS: Math.floor(now / 1000),
    filter: threadFilter,
    onFilterChange: setThreadFilter,
    searchQuery: threadSearch,
    onSearchChange: setThreadSearch,
    onSelectThread: handleSelectThread,
    onCreateThread: () => void handleCreateThread(),
    onChangeThread: live ? handleChangeThread : undefined,
    onLaunchDelegate: live ? (id: string, prompt: string) => void handleLaunchDelegate(id, prompt) : undefined,
    onCancelDelegate: live ? (id: string) => void handleCancelDelegate(id) : undefined,
    delegateDraft: activeDelegateDraft,
    onDelegateDraftChange: selectedThreadId
      ? (text: string) => handleDelegateDraftChange(selectedThreadId, text)
      : undefined,
    delegateBusy: activeDelegateBusy,
    statusText: sseStatusText,
    errorText: workspace.error ?? pageError ?? delegateError,
    density: threadDensity, onDensityChange: setThreadDensity,
    customLayout: customThreadLayout, onCustomLayoutChange: setCustomThreadLayout,
  };

  const selectView = (id: View) => {
    navigationIntentRef.current++;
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
  const selectViewRef = useRef(selectView);
  selectViewRef.current = selectView;
  useEffect(() => {
    if (!isLiveTauri()) return undefined;
    const openLinkedView = async () => {
      try {
        // Rust only hands out names from its allowlist; an unknown one is still ignored here.
        const name = await invoke<string | null>("take_deep_link");
        if (name === "estop") setPanelNav(prev => ({ panelId: "estop", seq: prev.seq + 1 }));
        const target = resolveRoute(name === "estop" ? "panels" : name);
        if (!target) return;
        onViewIntent(target);
        selectViewRef.current(target);
      } catch {
        // An older shell has no deep-link command; the current view stays.
      }
    };
    const onLink = () => void openLinkedView();
    onLink();
    window.addEventListener(DEEP_LINK_EVENT, onLink);
    return () => window.removeEventListener(DEEP_LINK_EVENT, onLink);
  }, []);

  const showGuide = !guideDismissed && (guideRequested || Boolean(snap?.data?.advice?.trim()));
  const commandPaletteActions: CommandPaletteAction[] = [
    ...[...DESTINATIONS, ...SECTIONS].map(({ id, label }) => ({
      id: "view-" + id, category: "View" as const, label: "Switch to " + label,
      keywords: [id, ...(ROUTE_KEYWORDS[id] ?? [])],
      onSelect: () => selectView(id),
    })).filter(action => action.id !== "view-overview"),
    {
      id: "action-new-project",
      category: "Action",
      label: "Create New Project",
      keywords: ["new", "project", "create", "workspace"],
      onSelect: () => setNewProjectOpen(true),
    },
    {
      id: "action-refresh",
      category: "Action",
      label: "Refresh Status & Meters",
      keywords: ["refresh", "reload", "sync", "status"],
      disabled: busy,
      onSelect: () => { void refresh(); },
    },
    {
      id: "action-fleet-mesh",
      category: "Fleet",
      label: "Open Fleet Mesh Sharing",
      keywords: ["toggle", "fleet", "mesh", "sharing", "tailscale"],
      onSelect: () => {
        selectView("updates");
        setMinimized((prev) => {
          if (!prev["fleet-mesh-sharing"]) return prev;
          const next = { ...prev, "fleet-mesh-sharing": false };
          saveMinimizedMap(next);
          return next;
        });
      },
    },
    {
      id: "action-dynamic-rag",
      category: "Fleet",
      label: "Open Dynamic RAG Mode Settings",
      keywords: ["rag", "auto", "mix", "match", "embeddings", "symbol", "sources", "project"],
      onSelect: () => {
        selectView("updates");
        setMinimized((prev) => {
          if (!prev[DYNAMIC_RAG_CARD_ID]) return prev;
          const next = { ...prev, [DYNAMIC_RAG_CARD_ID]: false };
          saveMinimizedMap(next);
          return next;
        });
      },
    },
    {
      id: "action-theme-studio",
      category: "Settings",
      label: "Open Theme Studio",
      keywords: ["theme", "colors", "palette", "appearance", "dark", "light"],
      onSelect: () => {
        selectView("updates");
        setMinimized((prev) => {
          if (prev["fleet-theme-studio"] === false) return prev;
          const next = { ...prev, "fleet-theme-studio": false };
          saveMinimizedMap(next);
          return next;
        });
      },
    },
    {
      id: "action-diagnostics",
      category: "Safety",
      label: "Open Diagnostics",
      keywords: ["diagnostics", "license", "verification", "audit"],
      onSelect: () => selectView("diagnostics"),
    },
    {
      id: "action-prompter",
      category: "Tools",
      label: prompter.open ? `Close ${PROMPTER_LABEL}` : `Open ${PROMPTER_LABEL}`,
      keywords: ["orchestrator", "chat", "prompter"],
      onSelect: () => setPrompter(togglePrompter),
    },
    {
      id: "action-threads",
      category: "Tools",
      label: prompter.open && threadsOpen ? "Hide Threads Drawer" : "Show Threads Drawer",
      keywords: ["threads", "conversations", "drawer"],
      onSelect: () => {
        if (!prompter.open) selectView("chats");
        setThreadsOpen(!prompter.open || !threadsOpen);
      },
    },
    {
      id: "action-subagents",
      category: "Tools",
      label: subagentsOpen ? "Hide Subagent Inspector" : "Show Subagent Inspector",
      keywords: ["subagents", "delegates", "inspector", "tree", "logs"],
      onSelect: () => { if (subagentsOpen) closeAgents(); else setSubagentsOpen(true); },
    },
    {
      id: "action-settings",
      category: "Settings",
      label: "Open Settings & Onboarding",
      keywords: ["settings", "preferences", "mode", "onboarding"],
      onSelect: () => setOnboardingOpen(true),
    },
  ];

  return (
    <ShellReportsLoads.Provider value>
    <div className="shell" data-mode={mode} style={themeCssVars}>
      <div className="shell-main" ref={shellBgRef} aria-hidden={shellInert || undefined}>
        <div className="shell-header">
          <nav className="nav" aria-label={PUBLIC_BRAND_TITLE}>
            <div className="brand"><span className="mark" aria-hidden />{PUBLIC_BRAND_TITLE}</div>
            <NavTabs tabs={VIEWS} active={destination} onSelect={selectView} onIntent={onViewIntent} label="Sections" orientation="horizontal" />
            <div className="nav-actions">
              <button
                type="button"
                className="fw-cmdk-trigger"
                onClick={() => setCmdkOpen(true)}
                aria-label="Open command palette"
                title="Command palette (Ctrl+K / ⌘K)"
              >
                <span>Commands</span>
                <span className="fw-mono-meta">⌘K</span>
              </button>
              <ModeSwitcher
                mode={mode}
                onSelectMode={handleSelectMode}
                onOpenOnboarding={() => setOnboardingOpen(true)}
                onOnboardingIntent={() => { if (!modalOpener.current) preloadOnboarding(); }}
                triggerRef={modeSwitcherBtnRef}
              />
            </div>
          </nav>
          <ShellStatus connected={connStatus?.live === true} onOpenSettings={() => selectView("panels")}
            loads={view === "providers" && !prompter.open
              ? [["snapshot", snap], ["provider configuration", providers], ["provider registry", pacing]]
              : [["snapshot", snap]]}
            guide={view === "overview" && !prompter.open && showGuide ? {
              snap: snap?.data ?? null, mode, dismissed: guideDismissed, minimized: Boolean(minimized[GUIDE_CARD_ID]),
              onToggleMinimize: handleToggleMinimize, onDismiss: handleDismissGuide, onRestore: handleRestoreGuide,
            } : undefined}
          />
        </div>
        {(prompter.open || visited.current.prompter) && (
          <div className="content prompter-host" role="tabpanel" id={panelId("chats")} aria-labelledby={tabId("chats")}
            hidden={!prompter.open} style={prompter.open ? undefined : { display: "none" }}>
            {prompter.open && <div className="head-actions chat-actions" role="group" aria-label="Chat tools">
              <ThreadsToggleButton
                open={threadsOpen}
                threads={threadSummaries}
                onToggle={() => setThreadsOpen((o) => !o)}
                onIntent={preloadThreads}
              />
              <button
                type="button"
                className="btn subagents-toggle-btn"
                aria-expanded={subagentsOpen}
                aria-label={subagentsOpen ? "Hide subagent inspector" : "Show subagent inspector"}
                data-subagents-toggle="true"
                onMouseEnter={preloadSubagents}
                onFocus={preloadSubagents}
                onClick={() => { if (subagentsOpen) closeAgents(); else setSubagentsOpen(true); }}
              >
                <span>Subagents</span>
                {delegateList.length > 0 && (
                  <span className="chip subagents-count-badge" data-badge="subagents-total">
                    {delegateList.length}
                  </span>
                )}
                {workingSubagentsCount > 0 && (
                  <span className="badge subagents-working-badge" data-badge="subagents-working">
                    {workingSubagentsCount} live
                  </span>
                )}
              </button>
            </div>}
            {prompter.open && summaryError && (
              <div role="status">
                {summaryError} <button type="button" disabled={!live} onClick={() => void retrySummaries.current?.()}>Retry thread list</button>
              </div>
            )}
            <div style={{ display: "flex", gap: "12px", flex: 1, minHeight: 0 }}>
              {prompter.open && threadsOpen && (
                <PanelErrorBoundary name="Threads">
                  <Suspense fallback={null}>
                    <ThreadsWorkspaceDrawer {...threadsDrawerProps} />
                  </Suspense>
                </PanelErrorBoundary>
              )}
              <div style={{ flex: 1, minWidth: 0 }}>
                <PanelErrorBoundary name={PROMPTER_LABEL}><SkipWhileHidden active={prompter.open}><Suspense fallback={null}>
                  <OrchestratorPage
                    syncDelegation={live}
                    routeThread={live && activeThread?.role !== "project_feed" ? activeThread ?? undefined : undefined}
                    state={prompterStateFromThread(snap?.data ?? null, live, activeThread, workspace.promptInFlight)}
                    entries={activeEntries}
                    onSaveEffort={live ? (id, effort) => handleChangeThread(id, { type: "update", patch: { effort } }) : undefined}
                    onSendPrompt={effectiveSendHandler}
                    threadPills={threadsOpen ? undefined : prompterThreadPills}
                    onSelectThread={handleSelectThread}
                    executionStage={activeExecutionStage}
                    disableEscape={!prompter.open || shellInert || subagentsOpen}
                    onBack={() => setPrompter(closePrompter())}
                    sideChats={threadsOpen ? undefined : sideChatItems}
                    activeSideChatId={selectedThreadId}
                    onSelectSideChat={handleSelectSideChat}
                    onInspectSubagents={() => setSubagentsOpen(true)}
                    experienceMode={mode}
                  />
                  {/* Inside the boundary: a page requested before the lazy list mounts would land above its window. */}
                  {selectedThreadId && threadPageById[selectedThreadId]?.gapCursor && (
                    <button type="button" onClick={() => void handleLoadOlderMessages(true)} disabled={!live || threadPageById[selectedThreadId].loading}>
                      Load missing messages
                    </button>
                  )}
                  {selectedThreadId && threadPageById[selectedThreadId]?.hasMore && (
                    <button type="button" onClick={() => void handleLoadOlderMessages()} disabled={!live || threadPageById[selectedThreadId]?.loading}>
                      {threadPageById[selectedThreadId]?.loading ? "Loading older messages…" : "Load older messages"}
                    </button>
                  )}
                  {selectedThreadId && threadPageById[selectedThreadId]?.refreshNeeded && (
                    <button type="button" onClick={() => void handleRefreshThreadHistory()} disabled={!live || threadPageById[selectedThreadId]?.loading}>
                      {threadPageById[selectedThreadId]?.loading ? "Refreshing thread history…" : "Refresh thread history"}
                    </button>
                  )}
                </Suspense></SkipWhileHidden></PanelErrorBoundary>
              </div>
            </div>
          </div>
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
                running={delegatesReady && !delegateError ? workingSubagentsCount : null}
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
              runningWorkers={delegatesReady && !delegateError ? workingSubagentsCount : null}
              totalDelegates={delegatesReady && !delegateError ? delegateList.length : null}
              orbisSnapshot={releasePanels.orbisSnapshot ?? livePanels.orbisSnapshot ?? null}
              onHomeNavigate={handleHomeNavigate}
            /></PanelErrorBoundary>
          )}
          {view === "work" && (
            <PanelErrorBoundary name="Work"><div className="stack">
              <h1>Work</h1>
              <ProjectScope projects={createdProjects} value={projectId} onChange={setProjectId} />
              <div className="np-cta-row">
                <button
                  type="button"
                  className={`btn primary np-cta-btn${isDefaultUiMode(mode) ? " is-prominent" : ""}`}
                  data-testid="new-project-btn"
                  data-prominent={isDefaultUiMode(mode) ? "true" : "false"}
                  onClick={() => setNewProjectOpen(true)}
                  {...intentProps(onNewProjectIntent)}
                >
                  + New Project
                </button>
              </div>
              {projectNotice && <div role="status">{projectNotice}</div>}
              <ProjectThreads projects={createdProjects.filter(p => !projectId || p.id === projectId)}
                mode={mode} onOpen={handleSelectThread} showGoal />
              {projectId && createdProjects.some(p => p.id === projectId) && (
                <ScopedProject key={projectId} id={projectId} live={live && !prompter.open && !streamPaused}
                  threads={Object.values(workspace.threads)} onOpen={handleSelectThread} />
              )}
              {projectId && !createdProjects.some(p => p.id === projectId) && <p role="status">Project unavailable</p>}
              <Suspense fallback={<p role="status">Loading work…</p>}><WorkInbox /></Suspense>
            </div></PanelErrorBoundary>
          )}
          <KeepAlive active={view === "providers" && !prompter.open}>
            <PanelErrorBoundary name="Usage"><div className="stack">
              <Suspense fallback={null}>
                <TimelinePanel
                  snapshot={snap?.data}
                  maximizeUsage={{ connected: connStatus?.live === true }}
                  nowMs={now}
                  swimlanes={{ lanes: buildDelegateSwimlanes(delegateList, now) }}
                />
              </Suspense>
              <ProvidersSettingsSection
                pacingCard={
                  <Suspense fallback={null}>
                    <ProvidersPacing loaded={pacing} meters={snap?.data?.meters ?? null} busy={busy} pendingId={pendingId}
                                     actionError={pacingError} onSetMode={canSetPacing ? setPacingMode : undefined} onRefresh={refresh} />
                  </Suspense>
                }
                burnModeCard={
                  <Suspense fallback={null}>
                    <BurnModeModelsCard
                      minimized={Boolean(minimized[BURN_MODE_MODELS_CARD_ID])}
                      onToggleMinimize={handleToggleMinimize}
                    />
                  </Suspense>
                }
                detectedProvidersCard={<StableProviders loaded={providers} />}
                savedProvidersCount={savedProviders.length}
                savedProviderNotice={savedProviderNotice}
                onAddProvider={() => setAddProviderOpen(true)}
                onDismissProviderNotice={() => setSavedProviderNotice(null)}
                colabCard={
                  <Suspense fallback={null}>
                    <ColabControlsCard minimized={Boolean(minimized[COLAB_CONTROLS_CARD_ID])} onToggleMinimize={handleToggleMinimize} />
                  </Suspense>
                }
              />
            </div></PanelErrorBoundary>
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
                <WorkbenchChatContext.Provider value={{ thread: activeThread, live }}>
                  <PanelWorkbench sourceKind={source?.kind ?? null} live={connStatus?.live === true}
                    visible={view === "panels" && !prompter.open}
                    requestedPanel={{ id: panelNav.panelId, seq: panelNav.seq }} />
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
                  onImportLicense={(fields, raw) => {
                    setImportedLicense(importedLicenseSnapshot(fields));
                    // Settled either way: the pending preview goes, and the card shows a refusal or disconnection.
                    return importAndReloadLicense(raw)
                      .then((license) => setLivePanels((prev) => ({ ...prev, license })))
                      .finally(() => setImportedLicense(null));
                  }}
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
        <nav className="bottom-nav" aria-label="Mobile navigation">
          {VIEWS.map((t) => {
            const selected = t.id === destination;
            return (
              <button
                key={t.id}
                type="button"
                className={`bottom-tab${selected ? " active" : ""}`}
                aria-current={selected ? "page" : undefined}
                onClick={() => selectView(t.id)}
                {...intentProps(() => onViewIntent(t.id))}
              >
                {t.label}
              </button>
            );
          })}
        </nav>
        {/* Keep the Stop controller mounted after first use, even while the drawer returns null. */}
        {(subagentsOpen || visited.current.subagents) && (
          <div hidden={!subagentsOpen} className={subagentsOpen ? "subagent-drawer-host" : undefined}
            data-testid={subagentsOpen ? "subagent-drawer-host" : undefined}>
            <PanelErrorBoundary name="Subagents" onDismiss={closeAgents}>
              <Suspense fallback={null}>
                <SubagentInspectorDrawer
                  open={subagentsOpen}
                  root={subagentTreeRoot}
                  selectedId={selectedSubagentId}
                  onSelectNode={(nodeId) => setSelectedSubagentId(nodeId)}
                  onBack={() => setSelectedSubagentId(null)}
                  onStop={live ? (nodeId) => handleCancelDelegate(nodeId, true) : undefined}
                  renderDetail={(id) => live && id.startsWith("t3:")
                    ? <PanelErrorBoundary key={id} name="Transcript"><T3ThreadTranscript threadId={id} /></PanelErrorBoundary>
                    : null}
                  disableEscape={shellInert}
                  onClose={closeAgents}
                />
              </Suspense>
            </PanelErrorBoundary>
          </div>
        )}
      </div>
      {onboardingOpen && (
        <PanelErrorBoundary modal name="Settings" onDismiss={handleCancelOnboarding}>
          <Suspense fallback={null}>
            <OnboardingModal
              open={onboardingOpen}
              isReopen={onboarding.completed}
              initialMode={mode}
              initialEnvelope={onboarding.proEnvelope}
              onComplete={handleCompleteOnboarding}
              onSkip={handleSkipOnboarding}
              onCancel={handleCancelOnboarding}
              onStartProject={handleStartFirstProject}
            />
          </Suspense>
        </PanelErrorBoundary>
      )}
      <LinkHost />
      <CommandPalette
        open={cmdkOpen}
        onClose={() => setCmdkOpen(false)}
        actions={commandPaletteActions}
      />
      {addProviderOpen && (
        <PanelErrorBoundary modal name="Add provider" onDismiss={() => setAddProviderOpen(false)}>
          <Suspense fallback={null}>
            <AddProviderModal
              open={addProviderOpen}
              onClose={() => setAddProviderOpen(false)}
              onSave={handleSaveProvider}
            />
          </Suspense>
        </PanelErrorBoundary>
      )}
      {newProjectOpen && (
        <PanelErrorBoundary modal name="New project" onDismiss={() => setNewProjectOpen(false)}>
          <Suspense fallback={null}>
            <NewProjectModal
              open={newProjectOpen}
              mode={mode}
              onClose={() => setNewProjectOpen(false)}
              onCreate={handleCreateProject}
            />
          </Suspense>
        </PanelErrorBoundary>
      )}
    </div>
    </ShellReportsLoads.Provider>
  );
}

export function Overview(props: {
  activity?: React.ReactNode;
  snap: LoadState<DashboardSnapshot> | null;
  providers: ProviderConfig | null;
  now: number;
  busy: boolean;
  onRefresh: () => void;
  source?: DataSource | null;
  /// Step 13: transport + freshness from the connection runtime; when given, stale or cached data is never "Live".
  connection?: ConnectionStatus | null;
  mode?: ExperienceMode;
  minimized?: Record<string, boolean>;
  onToggleMinimize?: (id: string) => void;
  onRestoreGuide?: () => void;
  /// Live token-economics payload; absent or null renders the card's fail-closed Unknown state.
  tokenEconomics?: TokenEconomicsPayload;
  /// Epoch ms when a localStorage-cached live snapshot was saved (null when live or uncached).
  cachedSnapshotAtMs?: number | null;
  onNewProject?: () => void;
  onNewProjectIntent?: () => void;
  projectNotice?: string | null;
  onDismissProjectNotice?: () => void;
  createdProjects?: readonly CreatedProjectPayload[];
  onOpenProject?: (id: string) => void;
  live?: boolean;
  homeSignals?: HomeCockpitSignals | null;
  runningWorkers?: number | null;
  totalDelegates?: number | null;
  orbisSnapshot?: OrbisFlowSnapshot | null;
  onHomeNavigate?: (target: HomeCardActionTarget) => void;
}) {
  const {
    snap,
    providers,
    now,
    busy,
    onRefresh,
    source = null,
    connection = null,
    mode = "pro",
    minimized = {},
    onToggleMinimize = () => undefined,
    onRestoreGuide,
    tokenEconomics = null,
    cachedSnapshotAtMs = null,
    onNewProject,
    onNewProjectIntent = preloadNewProject,
    projectNotice = null,
    onDismissProjectNotice,
    createdProjects = [],
    onOpenProject,
    live = false,
    homeSignals = null,
    runningWorkers = null,
    totalDelegates = null,
    orbisSnapshot = null,
    onHomeNavigate,
  } = props;
  const s = snap?.data ?? null;
  const ageLabel = computeSnapshotAgeLabel(s, cachedSnapshotAtMs, now);
  const liveWithoutAge = s && source?.kind === "live" && ageLabel === null;
  // Step 13: once the connection runtime says the data is not live, the subtitle must never claim "Live daemon data".
  const notLive = connection !== null && !connection.live;
  const snapshotText = (fallback: string): string => {
    const text = s?.snapshot_text ?? fallback;
    return notLive && text === LIVE_SNAPSHOT_TEXT ? NOT_LIVE_SNAPSHOT_TEXT : text;
  };
  const subtitle = s
    ? liveWithoutAge
      ? notLive && connection
        ? `${snapshotText(LIVE_SNAPSHOT_TEXT)} · ${FRESHNESS_LABEL[connection.freshness]}`
        : snapshotText(LIVE_SNAPSHOT_TEXT)
      : `${snapshotText("Snapshot")} · updated ${ageLabel ?? UNKNOWN}`
    : snap?.error
      ? "Live data unavailable"
      : "Loading…";
  const burnFor = (row: MeterRow): BurnPolicy | null =>
    providers?.providers.find((p) => p.meter_source === row.source)?.burn_policy ?? null;
  const telemetrySummary = s ? `Weekly ${pct(s.weekly_pct)} · 5h ${pct(s.session_pct)}` : undefined;
  return (
    <section className="stack">
      <header className="head">
        <div>
          <h1>Now</h1>
          <p className="muted">{subtitle}</p>
        </div>
        <div className="head-actions">
          {onRestoreGuide && <button type="button" className="btn" onClick={onRestoreGuide}>Show GUIDE</button>}
          <ConnectionBadge status={connection} />
          <SourceBadge source={source} connection={connection} />
          {s && <span className={`badge health-${s.health}`}>{HEALTH_LABEL[s.health]}</span>}
          {onNewProject && (
            <button
              type="button"
              className={`btn primary np-cta-btn${isDefaultUiMode(mode) ? " is-prominent" : ""}`}
              data-testid="new-project-btn"
              data-prominent={isDefaultUiMode(mode) ? "true" : "false"}
              onClick={onNewProject}
              {...intentProps(onNewProjectIntent)}
            >
              + New Project
            </button>
          )}
          <button type="button" className="btn" onClick={onRefresh} disabled={busy} aria-busy={busy}
                  aria-label={busy ? "Refreshing usage data" : "Refresh usage data now"}>
            {busy ? "Refreshing…" : "Refresh"}
          </button>
        </div>
      </header>
      <CachedSnapshotStatusPill
        snapshot={s}
        source={source}
        connection={connection}
        busy={busy}
        cachedAtMs={cachedSnapshotAtMs}
        nowMs={now}
      />
      <LoadNotice subject="snapshot" reading={snap} />
      {projectNotice && (
        <div className="banner" role="status" data-testid="created-project-notice">
          <span>{projectNotice}</span>
          {onDismissProjectNotice && (
            <button
              type="button"
              className="btn"
              onClick={onDismissProjectNotice}
              aria-label="Dismiss project notice"
            >
              Dismiss
            </button>
          )}
        </div>
      )}
      <HomeCockpit
        snapshot={s}
        providers={providers}
        nowMs={now}
        live={live}
        signals={homeSignals}
        runningWorkers={runningWorkers}
        totalDelegates={totalDelegates}
        orbisSnapshot={orbisSnapshot}
        onNavigate={onHomeNavigate}
      />
      {props.activity}
      <ProjectThreads projects={createdProjects} mode={mode} onOpen={onOpenProject} />

      {!s && snap?.error && <UnavailableState subject="Usage" />}
      {s && (
        <>
          <CollapsibleCard
            id="overview-telemetry"
            title="Live Telemetry"
            summary={telemetrySummary}
            minimized={Boolean(minimized["overview-telemetry"])}
            onToggleMinimize={onToggleMinimize}
          >
            <div className="summary">
              <Stat
                label="Weekly used"
                value={pct(s.weekly_pct)}
                hint={mode === "pro" ? `Even pace ${pct(s.weekly_elapsed_pct)}` : `Resets ${s.reset ?? UNKNOWN}`}
              />
              {mode !== "new" && (
                <Stat label="Weekly left" value={millions(s.weekly_left_m)} hint={`Resets ${s.reset ?? UNKNOWN}`} />
              )}
              <Stat
                label="5h window"
                value={pct(s.session_pct)}
                hint={`${millions(s.session_left_m)} of ${millions(s.session_budget_m)} left`}
              />
              {mode === "pro" && (
                <Stat label="Pace" value={PACE_LABEL[paceOf(s.weekly_pct, s.weekly_elapsed_pct)]} hint={s.advice ?? ""} />
              )}
            </div>
          </CollapsibleCard>
          {s.error && <div className="banner warn">{s.error}</div>}
          <div className="grid">
            {s.meters.map((m) => (
              <StableMeterCard
                key={m.source}
                row={m}
                even={s.weekly_elapsed_pct}
                burn={burnFor(m)}
                resetIn={countdown(m.resets_at, now)}
                mode={mode}
                minimized={Boolean(minimized[`meter-${m.source}`])}
                onToggleMinimize={onToggleMinimize}
              />
            ))}
            {s.meters.length === 0 && (
              <p className="muted">{metersUnavailable(s) ? LIVE_METERS_UNAVAILABLE_TEXT : "No live meters are configured."}</p>
            )}
          </div>
        </>
      )}
      <TokenEconomicsCard payload={tokenEconomics} nowMs={now} />
    </section>
  );
}

/// Where the Overview numbers came from. The reason is fixed text from daemonApi (never a token, path or raw
/// error); it is a tooltip on the badge and is announced politely when the source changes.
export function SourceBadge({ source, connection = null }: { source: DataSource | null; connection?: ConnectionStatus | null }) {
  // A live source whose data the connection runtime no longer counts as fresh must not read "Live API".
  const notLive = source?.kind === "live" && connection !== null && !connection.live;
  const label = source ? (notLive ? NOT_LIVE_SOURCE_LABEL : SOURCE_LABEL[source.kind]) : null;
  const detail = source
    ? notLive && connection
      ? connectionStatusText(connection)
      : (source.reason ?? liveSourceText({ source: "live", fallback_reason: null }))
    : "";
  const kindClass = notLive ? "snapshot" : source?.kind;
  return (
    <>
      {source && label && (
        <span className={`badge source-${kindClass}`} title={detail} aria-describedby={SOURCE_REASON_ID}>
          {label}
        </span>
      )}
      <span id={SOURCE_REASON_ID} className="sr-only" role="status" aria-live="polite">
        {source && label ? `Data source: ${label}. ${detail}` : ""}
      </span>
    </>
  );
}

/// Transport state and data freshness, shown side by side and never merged: "Connected" alone does not mean fresh.
export function ConnectionBadge({ status }: { status: ConnectionStatus | null }) {
  if (status === null) return null;
  const text = status.live ? TRANSPORT_LABEL.connected : `${TRANSPORT_LABEL[status.transport]} · ${FRESHNESS_LABEL[status.freshness]}`;
  return (
    <span className={`badge conn-${status.transport} fresh-${status.freshness}`} title={connectionStatusText(status)}>
      {text}
    </span>
  );
}

/// Calm, honest indicator rendered when displaying a cached/stale snapshot while the daemon poll is catching up.
export function CachedSnapshotStatusPill({
  snapshot,
  source,
  connection,
  busy,
  cachedAtMs = null,
  nowMs,
}: {
  snapshot: DashboardSnapshot | null;
  source: DataSource | null;
  connection: ConnectionStatus | null;
  busy: boolean;
  cachedAtMs?: number | null;
  nowMs: number;
}) {
  const status = describeCatchingUpStatus({ snapshot, source, connection, busy, cachedAtMs, nowMs });
  if (!status.visible) return null;
  return (
    <div className="cached-pill-bar">
      <div
        className={`cached-snapshot-pill is-${status.variant}`}
        role="status"
        aria-live="polite"
        data-testid="cached-snapshot-pill"
        data-status-variant={status.variant}
      >
        <span className="cached-snapshot-dot" aria-hidden="true" />
        <span className="cached-snapshot-label">{status.label}</span>
        <span className="cached-snapshot-detail">{status.detail}</span>
      </div>
    </div>
  );
}

/// Neutral fail-closed placeholder for a panel with no data at all: every metric reads Unavailable, never 0.
export function UnavailableState({ subject }: { subject: string }) {
  return (
    <div className="empty" role="status" aria-live="polite">
      <strong>{subject} {UNAVAILABLE.toLowerCase()}.</strong> Values stay hidden until {PUBLIC_BRAND_TITLE} can read them again.
    </div>
  );
}

function Stat({ label, value, hint }: { label: string; value: string; hint: string }) {
  return (
    <div className="stat">
      <div className="stat-label">{label}</div>
      <div className="stat-value">{value}</div>
      <div className="stat-hint">{hint}</div>
    </div>
  );
}

function Bar({ label, value }: { label: string; value: number | null }) {
  const width = barWidth(value);
  return (
    <div className="bar-row">
      <div className="bar-label"><span>{label}</span><span>{pct(value)}</span></div>
      <div
        className={`bar${width === null ? " unknown" : ""}`}
        role="meter"
        aria-label={label}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={width ?? undefined}
        aria-valuetext={width === null ? UNAVAILABLE : pct(value)}
      >
        {width !== null && <div style={{ width: `${width}%` }} />}
      </div>
    </div>
  );
}

function MeterCard({
  row,
  even,
  burn,
  resetIn,
  mode,
  minimized,
  onToggleMinimize,
}: {
  row: MeterRow;
  even: number | null;
  burn: BurnPolicy | null;
  resetIn: string;
  mode: ExperienceMode;
  minimized: boolean;
  onToggleMinimize: (id: string) => void;
}) {
  const pace = paceOf(row.week, even);
  const chips = (
    <div className="chips">
      {burn && mode === "pro" && <span className={`chip burn-${burn}`}>{BURN_LABEL[burn]}</span>}
      {mode === "pro" && <span className={`chip pace-${pace}`}>{PACE_LABEL[pace]}</span>}
    </div>
  );
  return (
    <CollapsibleCard
      id={`meter-${row.source}`}
      title={row.name}
      summary={`Weekly ${pct(row.week)} · 5h ${pct(row.five_hour)}`}
      headerExtra={chips}
      minimized={minimized}
      onToggleMinimize={onToggleMinimize}
      className={row.live ? "" : "muted-card"}
    >
      <Bar label="Weekly" value={row.week} />
      <Bar label="5 hours" value={row.five_hour} />
      <div className="card-foot">
        <span>5h reset in {resetIn}</span>
        <span>{row.live ? (row.note ?? "Live") : (row.note ?? "Not live")}</span>
      </div>
    </CollapsibleCard>
  );
}

export function SafetyEnvelopeCard({
  envelope,
  minimized,
  onToggleMinimize,
}: {
  envelope: ProOperatorEnvelope;
  minimized: boolean;
  onToggleMinimize: (id: string) => void;
}) {
  const configuredCount = countActiveHooks(envelope.hooks);
  return (
    <CollapsibleCard
      id="safety-envelope"
      title="Safety Hooks & Resource Gates"
      summary={`${configuredCount}/${PRO_HOOK_DEFS.length} hooks · RAM ${envelope.ramGatePct}%`}
      headerExtra={<span className="chip ok mono">{configuredCount}/{PRO_HOOK_DEFS.length} Configured (local preferences)</span>}
      minimized={minimized}
      onToggleMinimize={onToggleMinimize}
    >
      <dl className="facts">
        <dt>RAM Gate</dt><dd className="mono">{envelope.ramGatePct}%</dd>
        <dt>CPU Gate</dt><dd className="mono">{envelope.cpuGatePct === "off" ? "Off" : `${envelope.cpuGatePct}%`}</dd>
        <dt>Storage Free Gate</dt><dd className="mono">{envelope.diskFreeGb === "auto" ? "Auto" : `${envelope.diskFreeGb} GB min`}</dd>
      </dl>
      <div className="ob-hook-list">
        {PRO_HOOK_DEFS.map((h) => (
          <div key={h.key} className="ob-hook-item">
            <div className="ob-hook-main">
              <div className="ob-option-name">{h.label}</div>
              <div className="ob-hook-involves">
                <span className="ob-hook-involves-lbl">Involves:</span> {h.involves}
              </div>
            </div>
            <span className={`chip mono${envelope.hooks[h.key] ? " ok" : ""}`}>
              {envelope.hooks[h.key] ? "Configured" : "Off"}
            </span>
          </div>
        ))}
      </div>
    </CollapsibleCard>
  );
}

export function FleetEnvelopeCard({
  envelope,
  minimized,
  onToggleMinimize,
}: {
  envelope: ProOperatorEnvelope;
  minimized: boolean;
  onToggleMinimize: (id: string) => void;
}) {
  return (
    <CollapsibleCard
      id="fleet-envelope"
      title="Fleet Parallel Caps & Tailscale Envs"
      summary={`Runs: ${envelope.maxParallelRuns} · PR Cap: ${envelope.openPrQueueCap}`}
      headerExtra={
        <span className={`chip mono${envelope.tailscaleEnabled ? " ok" : ""}`}>
          {envelope.tailscaleEnabled ? "Tailscale Configured (local preferences)" : "Tailscale Off"}
        </span>
      }
      minimized={minimized}
      onToggleMinimize={onToggleMinimize}
    >
      <dl className="facts">
        <dt>Max Parallel Test &amp; Build Runs</dt>
        <dd className="mono">{envelope.maxParallelRuns === "auto" ? "Auto" : `${envelope.maxParallelRuns} runs`}</dd>
        <dt>Open PR / Queue Cap</dt>
        <dd className="mono">{envelope.openPrQueueCap === "unlimited" ? "Unlimited" : `${envelope.openPrQueueCap} PRs`}</dd>
        <dt>Tailscale Mesh</dt>
        <dd className="mono">{envelope.tailscaleEnabled ? "Configured" : "Off"}</dd>
        <dt>Tailnet Hosts</dt>
        <dd className="mono wrap">{envelope.tailscaleHosts || "Not configured"}</dd>
        <dt>Private Phone HTTPS Bridge</dt>
        <dd className="mono">{envelope.tailscalePhoneBridge ? "Configured" : "Off"}</dd>
      </dl>
    </CollapsibleCard>
  );
}

export function Providers({
  loaded,
  busy = false,
  onRefresh,
}: {
  loaded: LoadState<ProviderConfig> | null;
  busy?: boolean;
  onRefresh?: () => void;
}) {
  const data = loaded?.data ?? null;
  const offline = loaded?.offline ?? null;
  return (
    <section>
      <header className="head">
        <div>
          <h2>Detected providers</h2>
          <p className="muted">Built-in meters and burn policy. Key values are never read into this window.</p>
        </div>
        {onRefresh && (
          <div className="head-actions">
            <button className="btn" onClick={onRefresh} disabled={busy}>{busy ? "Refreshing…" : "Refresh"}</button>
          </div>
        )}
      </header>
      {!loaded && <p className="muted">Loading…</p>}
      <LoadNotice subject="provider configuration" reading={loaded} />
      {data && !offline && !data.config_found && <div className="banner">No config.json yet; defaults are shown.</div>}
      {data && (
        <div className="table">
          <div className="tr th"><span>Provider</span><span>Auth</span><span>Meter</span><span>Burn policy</span></div>
          {data.providers.map((p) => {
            return (
              <div className="tr" key={p.id}>
                <span className="strong">{p.name}</span>
                <span>
                  <span className={`chip auth-${p.auth_mode}`}>{AUTH_LABEL[p.auth_mode]}</span>
                  {p.key_env_names.length > 0 && <span className="muted small"> {p.key_env_names.join(", ")}</span>}
                </span>
                <span>{p.metered ? "Live meter" : "—"}</span>
                <span>
                  {BURN_LABEL[p.burn_policy]}
                </span>
              </div>
            );
          })}
        </div>
      )}
    </section>
  );
}

export function LicenseCard({
  license,
  busy = false,
  onRefresh,
}: {
  license: LoadState<LicenseStatus> | null;
  busy?: boolean;
  onRefresh?: () => void;
}) {
  const data = license?.data ?? null;
  return (
    <article className="card">
      <div className="card-head">
        <h2>License</h2>
        <div className="head-actions">
          {data && <span className={`badge license-${data.mode}`}>{LICENSE_LABEL[data.mode]}</span>}
          {onRefresh && (
            <button className="btn" onClick={onRefresh} disabled={busy}>{busy ? "Checking…" : "Refresh"}</button>
          )}
        </div>
      </div>
      {!license && <p className="muted">Loading…</p>}
      <StatusSlot loads={[["license status", license]]} />
      {data && (
        <dl className="facts">
          <dt>Enforcement</dt><dd>{data.enforced ? "On" : "Off"}</dd>
          <dt>Reason</dt><dd>{reasonText(data.reason)}</dd>
        </dl>
      )}
    </article>
  );
}

export function ProjectThreads({ projects, mode, onOpen, showGoal }: {
  showGoal?: boolean;
  projects: readonly CreatedProjectPayload[];
  mode: ExperienceMode;
  onOpen?: (id: string) => void;
}) {
  if (!projects.length) return null;
  return (
    <div className="chips start" aria-label="Created projects" data-testid="created-projects-strip">
      {projects.map(({ id, name, goal, priority, orchestrator, orchestratorThreadId }) => (
        <span key={id} className="chip" data-project-priority={priority}>
          {name} · {formatPriorityLabel(priority, mode)} · {formatOrchestratorLabel(orchestrator)}
          {showGoal && goal && <span>{goal}</span>}
          {orchestratorThreadId && onOpen && (
            <button type="button" className="btn" aria-label={`Open Orchestrator for ${name}`}
              onClick={() => onOpen(orchestratorThreadId)}>Open Orchestrator</button>
          )}
        </span>
      ))}
    </div>
  );
}

const StableFleetGraph = memo(FleetGraphPanel);
const StableMeterCard = memo(MeterCard);
const StableProviders = memo(Providers);
