import { lazy, Suspense, useCallback, useEffect, useLayoutEffect, useRef, useState, type ComponentType, type CSSProperties } from "react";
import { api, isLiveTauri, isOfflineError } from "./api";
import { isBrowserDaemonActive, isBrowserHostedOrigin, probeBrowserDaemon } from "./browserDaemonTransport";
import { ErrorBanner, OfflineBanner } from "./Banners";
import {
  CACHED_SNAPSHOT_REASON, describeCatchingUpStatus, loadCachedSnapshot, saveCachedSnapshot,
} from "./cachedSnapshot";
import { CollapsibleCard, GUIDE_CARD_ID, GuideBanner } from "./CollapsibleCard";
import { SettingsGroup, SettingsPage } from "./SettingsPrimitives";
import { AddProviderModal, type SavedProviderPayload } from "./components/add-provider";
import { NewProjectModal, type CreatedProjectPayload } from "./components/project-create";
import {
  PUBLIC_BRAND_TITLE,
  formatOrchestratorLabel,
  formatPriorityLabel,
  isDefaultUiMode,
} from "./releaseUx";
import { AutoTaskRoutingSettings } from "./components/auto-task-routing/AutoTaskRoutingSettings";
import { BURN_MODE_MODELS_CARD_ID, BurnModeModelsCard } from "./components/burn-mode-models";
import { COLAB_CONTROLS_CARD_ID, ColabControlsCard } from "./components/colab-controls";
import { FleetMeshSharingCard } from "./components/FleetMeshSharingCard";
import { TAILSCALE_PAIRING_CARD_ID, TailscalePairingCard } from "./components/tailscale-qr";
import { CommandPalette, useCommandPaletteShortcut, type CommandPaletteAction } from "./components/CommandPalette";
import { DYNAMIC_RAG_CARD_ID, DynamicRagSettingsCard } from "./components/dynamic-rag";
import {
  applyThemeVarsToElement, loadThemeStudioState, themeTokensToCssVars, type ThemeStudioState,
} from "./components/theme-studio/themeStudioState";
import { scheduleClient } from "./components/scheduled-tasks/scheduleClient";
import {
  FRESHNESS_LABEL, TRANSPORT_LABEL, connectionStatus, connectionStatusText, createConnectionRuntime,
  type ConnectionSnapshot, type ConnectionStatus, type WakeTrigger,
} from "./connectionRuntime";
import { createDelegateDetailCoalescer } from "./delegateDetailCoalescer";
import {
  LIVE_METERS_UNAVAILABLE_TEXT, LIVE_SNAPSHOT_TEXT, SOURCE_LABEL, cancelDaemonDelegate, changeDaemonThread, connectionOutcome,
  createDaemonDelegate, createDaemonThread, fetchSourcedDashboard, getDaemonDelegate, getDaemonThreadPage,
  listDaemonDelegates, listDaemonThreads, liveSourceText, metersUnavailable, sourceFromResult, startDaemonEventStream,
  type DaemonDelegateRun, type DaemonThreadRecord, type DataSource, type ParsedSseEvent, type ThreadChange,
} from "./daemonApi";
import { DEMO_PROVIDERS, DEMO_PROVIDERS_PACING, demoSnapshot } from "./demo";
import {
  AUTH_LABEL, BURN_LABEL, BURN_POLICIES, HEALTH_LABEL, LICENSE_LABEL, PACE_LABEL,
  UNAVAILABLE, UNKNOWN, age, barWidth, countdown, errorCode, errorText, millions, paceOf, pct, reasonText,
} from "./format";
import { ModeSwitcher } from "./ModeSwitcher";
import { NavTabs, panelId, tabId } from "./NavTabs";
import { LicenseCard as EditionLicenseCard, type LicenseFields, type LicenseSnapshot } from "./components/license";
import type { OrbisDependencyNode, OrbisFlowSnapshot } from "./components/orbis-flowchart";
import { TokenEconomicsCard, type TokenEconomicsCardProps } from "./components/token-economics";
import type { SendPromptHandler, StreamEntry } from "./components/orchestrator-page/orchestratorPageModel";
import {
  DEFAULT_THREAD_MODEL, DEFAULT_THREAD_PROVIDER, INITIAL_DAEMON_WORKSPACE, PROMPTER_CLOSED, PROMPTER_LABEL,
  applyPromptThreadUpdate,
  promptUpdateMaySelectThread,
  applyAuthoritativeDelegate, applyDaemonLiveEvent, closePrompter, formatDaemonError, triageDaemonError,
  hydrateDaemonDelegatesSnapshot, openPrompter, prompterLive, prompterSendHandler, reconcileThreadsSnapshot,
  prompterStateFromThread, selectViewClosingPrompter, sendPromptToDaemonThread, threadMessagesToStreamEntries,
  togglePrompter, upsertDaemonDelegate, type DaemonWorkspaceState,
} from "./prompterShell";
import { ThreadsToggleButton } from "./ThreadsToggleButton";
import {
  compareThreadsDesc,
  fromDaemonThreads,
  type ThreadFilter,
  resolveSelectedThreadId,
} from "./threadsWorkspaceModel";
import { buildSubagentInspectorTree, countWorkingSubagents } from "./components/subagentTreeAdapter";
import { mapThreadRunStateToSideChatStatus, type SideChatItem } from "./components/orchestrator-page/SideChatsStrip";
import { ProvidersPacing } from "./ProvidersPacingPanel";
import { changePacing } from "./providersPacing";
import {
  countActiveHooks, getBrowserStorage, loadGuideDismissed, loadMinimizedMap, loadMode, loadOnboardingState,
  PRO_HOOK_DEFS, saveGuideDismissed, saveMinimizedMap, saveMode, saveOnboardingState, shouldShowOnboarding,
  toggleMinimizedId, type ExperienceMode, type OnboardingState, type ProOperatorEnvelope,
} from "./shellState";
import type {
  BurnPolicy, DashboardSnapshot, LicenseStatus, MeterRow, PacingMode, ProviderConfig, ProvidersPacingView,
} from "./types";

export type View = "overview" | "providers" | "graph" | "flowchart" | "diagnostics" | "updates" | "schedules";

function lazyPanel<T extends ComponentType<any>>(load: () => Promise<{ default: T }>) {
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

const { Panel: TimelinePanel, preload: preloadTimeline } = lazyPanel(
  () => import("./components/timeline/TimelinePanel").then((module) => ({ default: module.TimelinePanel })),
);
const { Panel: FleetGraphPanel, preload: preloadGraph } = lazyPanel(
  () => import("./FleetGraphPanel").then((module) => ({ default: module.FleetGraphPanel })),
);
const { Panel: ScheduledTasksPanel, preload: preloadSchedules } = lazyPanel(
  () => import("./components/scheduled-tasks/ScheduledTasksPanel").then((module) => ({ default: module.ScheduledTasksPanel })),
);
const { Panel: OrbisFlowchartView, preload: preloadFlowchart } = lazyPanel(
  () => import("./components/orbis-flowchart/OrbisFlowchartView").then((module) => ({ default: module.OrbisFlowchartView })),
);
const { Panel: LicenseDiagnosticsPanel, preload: preloadDiagnostics } = lazyPanel(
  () => import("./LicenseDiagnosticsPanel").then((module) => ({ default: module.LicenseDiagnosticsPanel })),
);
const { Panel: UpdatesPanel, preload: preloadUpdates } = lazyPanel(
  () => import("./UpdatesPanel").then((module) => ({ default: module.UpdatesPanel })),
);
const { Panel: ThemeStudioPanel, preload: preloadThemeStudio } = lazyPanel(
  () => import("./components/theme-studio/ThemeStudioPanel").then((module) => ({ default: module.ThemeStudioPanel })),
);
const { Panel: ThreadsWorkspaceDrawer, preload: preloadThreads } = lazyPanel(
  () => import("./ThreadsWorkspace").then((module) => ({ default: module.ThreadsWorkspaceDrawer })),
);
const { Panel: OrchestratorPage, preload: preloadPrompter } = lazyPanel(
  () => import("./components/orchestrator-page/OrchestratorPage").then((module) => ({ default: module.OrchestratorPage })),
);
const { Panel: OnboardingModal, preload: preloadOnboarding } = lazyPanel(
  () => import("./OnboardingModal").then((module) => ({ default: module.OnboardingModal })),
);
const { Panel: SubagentInspectorDrawer, preload: preloadSubagents } = lazyPanel(
  () => import("./components/SubagentInspectorDrawer").then((module) => ({ default: module.SubagentInspectorDrawer })),
);

const viewPreloaders: Partial<Record<View, () => void>> = {
  providers: preloadTimeline,
  graph: preloadGraph,
  flowchart: preloadFlowchart,
  diagnostics: preloadDiagnostics,
  updates: () => { preloadUpdates(); preloadThemeStudio(); },
  schedules: preloadSchedules,
};

function preloadView(view: View) {
  viewPreloaders[view]?.();
}

export interface ThreadPageWindowState {
  cursor: string | null;
  hasMore: boolean;
  loading: boolean;
}

export type CompletionPageRefresh =
  | { kind: "clear"; thread: DaemonThreadRecord; pageState: ThreadPageWindowState }
  | { kind: "merge"; thread: DaemonThreadRecord; pageState: ThreadPageWindowState }
  | { kind: "gap" };

function threadClearGeneration(thread: DaemonThreadRecord): string {
  const events = thread.clear_events ?? [];
  const latest = events[events.length - 1];
  return latest ? `${latest.handoff_message_id}:${latest.cleared_at}:${latest.cleared_count}` : "";
}

/** Keep a loaded window when a bounded completion page can be joined to it safely. */
export function refreshLoadedThreadPage(
  current: DaemonThreadRecord | undefined,
  currentPageState: ThreadPageWindowState | undefined,
  page: { thread: DaemonThreadRecord; older_cursor: string | null; has_more: boolean },
): CompletionPageRefresh {
  if (!current || threadClearGeneration(current) !== threadClearGeneration(page.thread)) {
    return {
      kind: "clear",
      thread: page.thread,
      pageState: { cursor: page.older_cursor, hasMore: page.has_more, loading: false },
    };
  }

  const loadedIds = new Set(current.messages.map((message) => message.id));
  if (!page.thread.messages.some((message) => loadedIds.has(message.id))) return { kind: "gap" };

  const latestById = new Map(page.thread.messages.map((message) => [message.id, message]));
  const merged: DaemonThreadRecord["messages"] = [];
  const mergedIds = new Set<string>();
  for (const message of current.messages) {
    if (mergedIds.has(message.id)) continue;
    merged.push(latestById.get(message.id) ?? message);
    mergedIds.add(message.id);
  }
  for (const message of page.thread.messages) {
    if (!mergedIds.has(message.id)) {
      merged.push(message);
      mergedIds.add(message.id);
    }
  }

  return {
    kind: "merge",
    thread: { ...page.thread, messages: merged },
    pageState: currentPageState
      ? { ...currentPageState, loading: false }
      : { cursor: page.older_cursor, hasMore: page.has_more, loading: false },
  };
}
export const VIEWS: { id: View; label: string }[] = [
  { id: "overview", label: "Overview" },
  { id: "providers", label: "Timeline" },
  { id: "graph", label: "Orbit" },
  { id: "flowchart", label: "Flowchart" },
  { id: "diagnostics", label: "Safety" },
  { id: "updates", label: "Fleet" },
  { id: "schedules", label: "Schedules" },
];
/// Live token-economics payload as the card accepts it; `null` until a live source feeds one (renders Unknown).
export type TokenEconomicsPayload = TokenEconomicsCardProps["payload"];

/// Host-fed data for the release panels. Every field is optional and fails closed when absent:
/// token economics reads Unknown (never 0), the license reads Perpetual Fallback (never Commercial),
/// and the flowchart reads "Snapshot unavailable".
export interface ReleasePanelsInput {
  tokenEconomics?: TokenEconomicsPayload;
  license?: LicenseSnapshot | null;
  orbisSnapshot?: OrbisFlowSnapshot | null;
  orbisDependencies?: readonly OrbisDependencyNode[];
}

/// A pasted license has passed only the local screen, not the Rust verifier: it stays "unverified",
/// so the card can never show Commercial Active from an import alone.
export function importedLicenseSnapshot(fields: LicenseFields): LicenseSnapshot {
  return { fields, verification: "unverified" };
}
/// How often the countdowns re-render.
const TICK_MS = 30_000;
/// The polite live region that carries the data-source reason.
const SOURCE_REASON_ID = "data-source-reason";
/// Source badge text when the source was live but the connection runtime says the data is not fresh now.
export const NOT_LIVE_SOURCE_LABEL = "Not live";
/// Overview subtitle in place of LIVE_SNAPSHOT_TEXT when the connection runtime says the data is not live.
export const NOT_LIVE_SNAPSHOT_TEXT = "Daemon data";
/// Window events that wake the connection runtime (it probes a connected link instead of reconnecting blindly).
const WAKE_EVENTS: readonly ("focus" | "online")[] = ["focus", "online"];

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
    return { data: result.value, offline: null, error: null, errorCode: null };
  }
  const err = result.reason;
  if (offlineEnv && isOfflineError(err)) {
    return { data: fallback(), offline: errorText(err), error: null, errorCode: null };
  }
  const preservedLive = previous !== null && previous.offline === null && previous.data !== null ? previous.data : null;
  return { data: preservedLive, offline: null, error: errorText(err), errorCode: errorCode(err) };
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

/// Use useLayoutEffect in browser/WebView2 (so `inert` clears before child useEffect restores focus)
/// while avoiding React SSR warnings in renderToStaticMarkup unit tests.
const useIsomorphicLayoutEffect = typeof window !== "undefined" ? useLayoutEffect : useEffect;

export function App(
  { onSendPrompt, promptEntries = [], initialView = "overview", releasePanels = {} }: {
    onSendPrompt?: SendPromptHandler;
    promptEntries?: readonly StreamEntry[];
    initialView?: View;
    releasePanels?: ReleasePanelsInput;
  } = {},
) {
  const [view, setView] = useState<View>(initialView);
  // A local import only ever records an unverified license; the host's verified snapshot wins when given.
  const [importedLicense, setImportedLicense] = useState<LicenseSnapshot | null>(null);
  const licenseSnapshot = releasePanels.license ?? importedLicense;
  const [prompter, setPrompter] = useState(PROMPTER_CLOSED);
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
  const [createdProjects, setCreatedProjects] = useState<CreatedProjectPayload[]>([]);
  const [projectNotice, setProjectNotice] = useState<string | null>(null);
  const [savedProviders, setSavedProviders] = useState<SavedProviderPayload[]>([]);
  const [savedProviderNotice, setSavedProviderNotice] = useState<string | null>(null);
  const [threadFilter, setThreadFilter] = useState<ThreadFilter>("all");
  const [threadSearch, setThreadSearch] = useState("");
  const [delegateDrafts, setDelegateDrafts] = useState<Record<string, { text: string; revision: number }>>({});
  const delegateDraftsRef = useRef(delegateDrafts);
  delegateDraftsRef.current = delegateDrafts;
  const delegateDraftRevRef = useRef(0);
  const [delegateBusyByThread, setDelegateBusyByThread] = useState<Record<string, number>>({});
  const [workspace, setWorkspace] = useState<DaemonWorkspaceState>(INITIAL_DAEMON_WORKSPACE);
  const workspaceRef = useRef(workspace);
  workspaceRef.current = workspace;
  const navigationIntentRef = useRef(0);
  const [threadPageById, setThreadPageById] = useState<Record<string, ThreadPageWindowState>>({});
  const threadPageByIdRef = useRef(threadPageById);
  threadPageByIdRef.current = threadPageById;
  const [threadRefreshNeeded, setThreadRefreshNeeded] = useState<Record<string, boolean>>({});
  const threadPageGenerationRef = useRef<Record<string, number>>({});
  const nextThreadPageGeneration = (threadId: string) => {
    const generation = (threadPageGenerationRef.current[threadId] ?? 0) + 1;
    threadPageGenerationRef.current[threadId] = generation;
    return generation;
  };
  const lastEventIdRef = useRef<string | null>(null);
  const delegateSeqRef = useRef(0);
  const [mode, setMode] = useState<ExperienceMode>(() => loadMode());
  const [onboarding, setOnboarding] = useState<OnboardingState>(() => loadOnboardingState());
  // Keep the modal mounted after its first open so it can restore focus on close.
  const [onboardingOpen, setOnboardingOpen] = useState<boolean | null>(() =>
    shouldShowOnboarding(loadOnboardingState(), getBrowserStorage() !== null) ? true : null,
  );
  const [minimized, setMinimized] = useState<Record<string, boolean>>(() => loadMinimizedMap());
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

  const handleSelectMode = useCallback((nextMode: ExperienceMode) => {
    setMode(nextMode);
    saveMode(nextMode);
  }, []);

  const handleCompleteOnboarding = useCallback((chosenMode: ExperienceMode, proEnvelope: ProOperatorEnvelope) => {
    const nextState: OnboardingState = { completed: true, skipped: false, mode: chosenMode, proEnvelope };
    setMode(chosenMode);
    saveMode(chosenMode);
    setOnboarding(nextState);
    saveOnboardingState(nextState);
    setOnboardingOpen(false);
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

  useIsomorphicLayoutEffect(() => {
    const el = shellBgRef.current as (HTMLDivElement & { inert?: boolean }) | null;
    if (el) {
      el.inert = Boolean(onboardingOpen) || cmdkOpen || addProviderOpen || newProjectOpen;
    }
  }, [onboardingOpen, cmdkOpen, addProviderOpen, newProjectOpen]);

  const toggleCommandPalette = useCallback(() => {
    if (addProviderOpen || newProjectOpen) return;
    setCmdkOpen((open) => !open);
  }, [addProviderOpen, newProjectOpen]);
  useCommandPaletteShortcut(toggleCommandPalette);

  const handleCreateProject = useCallback((project: CreatedProjectPayload) => {
    setCreatedProjects((prev) => [project, ...prev]);
    setProjectNotice(
      `Created project "${project.name}" (${formatPriorityLabel(project.priority, mode)} · Orchestrator: ${formatOrchestratorLabel(project.orchestrator)}).`,
    );
  }, [mode]);

  const handleSaveProvider = useCallback((payload: SavedProviderPayload) => {
    setSavedProviders((prev) => [
      ...prev.filter((p) => p.providerId !== payload.providerId),
      payload,
    ]);
    const authSummary = payload.apiKeyEnvRef
      ? `env ${payload.apiKeyEnvRef}`
      : payload.hasMaskedApiKey
        ? "masked key"
        : "no key";
    setSavedProviderNotice(
      `Saved provider "${payload.name}" (${payload.category}, ${payload.maxConcurrentSlots} slot${payload.maxConcurrentSlots === 1 ? "" : "s"}, ${authSummary}).`,
    );
  }, []);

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
    setGuideDismissed(false);
    saveGuideDismissed(false);
  }, []);

  const [source, setSource] = useState<DataSource | null>(() =>
    initialCachedRef.current ? { kind: "snapshot", reason: CACHED_SNAPSHOT_REASON } : null,
  );
  const inFlight = useRef(false);
  const browserDaemonSeen = useRef(false);
  // Step 13: the single owner of daemon retry state, and its one pending retry timer.
  const connection = useRef(createConnectionRuntime());
  const retryTimer = useRef<number | null>(null);
  const [conn, setConn] = useState<ConnectionSnapshot | null>(null);

  const runCycle = useCallback(async (trigger: WakeTrigger) => {
    if (inFlight.current) return;
    let liveHost = isLiveTauri() || isBrowserDaemonActive() || browserDaemonSeen.current;
    if (!liveHost && isBrowserHostedOrigin() && trigger === "manual") {
      inFlight.current = true;
      try {
        if (await probeBrowserDaemon()) {
          browserDaemonSeen.current = true;
          liveHost = true;
        }
      } finally {
        inFlight.current = false;
      }
    }
    const offlineEnv = !liveHost;
    if (!offlineEnv) {
      if (connection.current.wake(trigger) === "wait") {
        rearmRetry();
        return;
      }
    } else if (trigger !== "manual") {
      return;
    }
    inFlight.current = true;
    setBusy(true);
    const [sourcedRes, provRes, pacingRes] = await Promise.allSettled([
      fetchSourcedDashboard(api.liveView, api.dashboard), api.providers(), api.providersPacing(),
    ]);
    const dashRes: PromiseSettledResult<DashboardSnapshot> =
      sourcedRes.status === "fulfilled" ? { status: "fulfilled", value: sourcedRes.value.snapshot } : sourcedRes;
    if (!offlineEnv) {
      const outcome = connectionOutcome(sourcedRes, Date.now());
      if (outcome === null) connection.current.cancel();
      else if (outcome.ok) connection.current.deliver(outcome.dataAsOfMs);
      else connection.current.fail(outcome.kind);
      setConn(connection.current.snapshot());
      rearmRetry();
    }
    const completedAtMs = Date.now();
    if (
      sourcedRes.status === "fulfilled" &&
      sourcedRes.value.source.kind === "live" &&
      !sourcedRes.value.snapshot.demo
    ) {
      saveCachedSnapshot(sourcedRes.value.snapshot, completedAtMs, getBrowserStorage());
      setCachedSnapshotAtMs(null);
    }
    setSnap((prev) => applyLoadResult(dashRes, prev, () => demoSnapshot(), offlineEnv));
    setSource((prev) => sourceFromResult(sourcedRes, prev, offlineEnv));
    setProviders((prev) => applyLoadResult(provRes, prev, () => DEMO_PROVIDERS, offlineEnv));
    setPacing((prev) => applyLoadResult(pacingRes, prev, () => DEMO_PROVIDERS_PACING, offlineEnv));
    setPacingError(null);
    setNow(completedAtMs);
    setBusy(false);
    inFlight.current = false;
  }, []);

  /// Keep exactly one retry timer, armed from the runtime's pending retry (if any). Touches refs only.
  function rearmRetry() {
    if (retryTimer.current !== null) window.clearTimeout(retryTimer.current);
    const delay = connection.current.retryDelayMs();
    retryTimer.current = delay === null ? null : window.setTimeout(() => void runCycle("retry_timer"), delay);
  }

  const refresh = useCallback(() => runCycle("manual"), [runCycle]);

  const setPacingMode = useCallback(async (providerId: string, mode: PacingMode) => {
    setPendingId(providerId);
    setPacingError(null);
    const change = await changePacing(pacing, providerId, mode, !isLiveTauri() && !isBrowserDaemonActive());
    setPacing(change.state);
    setPacingError(change.actionError);
    setPendingId(null);
  }, [pacing]);

  useEffect(() => { void refresh(); }, [refresh]);
  useEffect(() => {
    if (!isLiveTauri() && !isBrowserHostedOrigin()) return undefined;
    const handlers = WAKE_EVENTS.map((name) => [name, () => void runCycle(name)] as const);
    handlers.forEach(([name, h]) => window.addEventListener(name, h));
    return () => {
      handlers.forEach(([name, h]) => window.removeEventListener(name, h));
      if (retryTimer.current !== null) window.clearTimeout(retryTimer.current);
      retryTimer.current = null;
    };
  }, [runCycle]);
  const connStatus = conn === null ? null : connectionStatus(conn, now, connection.current.config);
  useEffect(() => {
    const id = window.setInterval(() => setNow(Date.now()), TICK_MS);
    return () => window.clearInterval(id);
  }, []);

  const live = prompterLive(source, connStatus);
  const defaultProvider = providers?.data?.providers[0]?.meter_source || DEFAULT_THREAD_PROVIDER;
  const defaultModel = DEFAULT_THREAD_MODEL;

  const threadChangeEpoch = useRef(0);
  const refreshDaemonWorkspace = useCallback(async () => {
    if ((!isLiveTauri() && !isBrowserDaemonActive()) || !live) return;
    const snapshotStartSeq = delegateSeqRef.current;
    const threadSnapshotEpoch = threadChangeEpoch.current;
    try {
      const [threadsList, delegatesList] = await Promise.all([
        listDaemonThreads(),
        listDaemonDelegates(),
      ]);
      setWorkspace((prev) => {
        const reconciled = threadSnapshotEpoch === threadChangeEpoch.current
          ? reconcileThreadsSnapshot(prev, threadsList)
          : prev;
        return hydrateDaemonDelegatesSnapshot(
          { ...reconciled, error: null },
          delegatesList,
          snapshotStartSeq,
        );
      });
    } catch (err) {
      setWorkspace((prev) => ({
        ...prev,
        sseStatus: "fallback",
        error: formatDaemonError(err, "Unable to reach live daemon threads."),
      }));
    }
  }, [live]);

  useEffect(() => {
    if ((!isLiveTauri() && !isBrowserDaemonActive()) || !live) return undefined;
    void refreshDaemonWorkspace();
    if (!isLiveTauri()) return undefined;
    const delegateDetails = createDelegateDetailCoalescer({
      fetchDelegate: getDaemonDelegate,
      onDelegate: (d, atSeq) => setWorkspace((prev) => applyAuthoritativeDelegate(prev, d, atSeq)),
    });
    const handle = startDaemonEventStream({
      lastEventId: lastEventIdRef.current,
      onEvent: (parsed: ParsedSseEvent) => {
        if (parsed.id) lastEventIdRef.current = parsed.id;
        if (parsed.event.type === "delegate_state_changed") {
          const eventSeq = ++delegateSeqRef.current;
          setWorkspace((prev) => applyDaemonLiveEvent(prev, parsed.event, parsed.id, eventSeq));
          delegateDetails.request(parsed.event.task_id, eventSeq);
          return;
        }
        setWorkspace((prev) => applyDaemonLiveEvent(prev, parsed.event, parsed.id));
        if (parsed.event.type === "thread_message_delta" && parsed.event.done) {
          const threadId = parsed.event.thread_id;
          const generation = nextThreadPageGeneration(threadId);
          void getDaemonThreadPage(threadId)
            .then((page) => {
              if (threadPageGenerationRef.current[threadId] !== generation) return;
              // A user may start paging while this refresh is in flight. Invalidate that
              // request now that the refreshed window (and its cursor) is authoritative.
              nextThreadPageGeneration(threadId);
              const outcome = refreshLoadedThreadPage(
                workspaceRef.current.threads[page.thread.id],
                threadPageByIdRef.current[page.thread.id],
                page,
              );
              if (outcome.kind === "gap") {
                setThreadPageById((prev) => {
                  const state = prev[page.thread.id];
                  return state ? { ...prev, [page.thread.id]: { ...state, loading: false } } : prev;
                });
                setThreadRefreshNeeded((pending) => ({ ...pending, [page.thread.id]: true }));
                return;
              }
              setWorkspace((prev) => ({ ...prev, threads: { ...prev.threads, [page.thread.id]: outcome.thread } }));
              setThreadPageById((prev) => ({ ...prev, [page.thread.id]: outcome.pageState }));
              setThreadRefreshNeeded((pending) => ({ ...pending, [page.thread.id]: false }));
            })
            .catch(() => undefined);
        } else if (parsed.event.type === "stream_reset" || parsed.event.type === "lagged") {
          void refreshDaemonWorkspace();
        }
      },
      onError: () => {
        setWorkspace((prev) => ({ ...prev, sseStatus: "fallback" }));
      },
    });
    return () => {
      const id = handle.lastEventId();
      if (id) lastEventIdRef.current = id;
      handle.stop();
      delegateDetails.dispose();
    };
  }, [live, refreshDaemonWorkspace]);

  const handleSelectThread = useCallback((threadId: string) => {
    navigationIntentRef.current += 1;
    setWorkspace((prev) => ({ ...prev, selectedThreadId: threadId, error: null }));
    setPrompter(openPrompter());
    if ((isLiveTauri() || isBrowserDaemonActive()) && live) {
      const generation = nextThreadPageGeneration(threadId);
      void getDaemonThreadPage(threadId)
        .then((page) => {
          if (threadPageGenerationRef.current[threadId] !== generation) return;
          const t = page.thread;
          setWorkspace((prev) => ({ ...prev, threads: { ...prev.threads, [t.id]: t } }));
          setThreadPageById((prev) => ({ ...prev, [t.id]: { cursor: page.older_cursor, hasMore: page.has_more, loading: false } }));
        })
        .catch((err) => setWorkspace((prev) => ({ ...prev, error: formatDaemonError(err, "Failed to load thread.") })));
    }
  }, [live]);

  const handleLoadOlderMessages = useCallback(async () => {
    const threadId = workspace.selectedThreadId;
    const pageState = threadId ? threadPageById[threadId] : undefined;
    if (!threadId || !pageState?.hasMore || !pageState.cursor || pageState.loading) return;
    const generation = threadPageGenerationRef.current[threadId] ?? 0;
    const cursor = pageState.cursor;
    setThreadPageById((prev) => ({ ...prev, [threadId]: { ...pageState, loading: true } }));
    try {
      const page = await getDaemonThreadPage(threadId, cursor);
      if (threadPageGenerationRef.current[threadId] !== generation) return;
      setWorkspace((prev) => {
        const current = prev.threads[threadId];
        if (!current) return prev;
        const seen = new Set(current.messages.map((message) => message.id));
        const older = page.thread.messages.filter((message) => !seen.has(message.id));
        return { ...prev, threads: { ...prev.threads, [threadId]: { ...page.thread, messages: [...older, ...current.messages] } } };
      });
      setThreadPageById((prev) => ({ ...prev, [threadId]: { cursor: page.older_cursor, hasMore: page.has_more, loading: false } }));
    } catch (err) {
      if (threadPageGenerationRef.current[threadId] !== generation) return;
      const errorText = formatDaemonError(err, "Failed to load older messages.");
      const expiredCursor = errorText.includes("cursor_expired")
        || (typeof err === "object" && err !== null && "daemon_code" in err && (err as { daemon_code?: unknown }).daemon_code === "cursor_expired");
      if (expiredCursor) {
        const refreshGeneration = nextThreadPageGeneration(threadId);
        try {
          const page = await getDaemonThreadPage(threadId);
          if (threadPageGenerationRef.current[threadId] !== refreshGeneration) return;
          setWorkspace((prev) => ({ ...prev, threads: { ...prev.threads, [threadId]: page.thread } }));
          setThreadPageById((prev) => ({ ...prev, [threadId]: { cursor: page.older_cursor, hasMore: page.has_more, loading: false } }));
          setWorkspace((prev) => ({ ...prev, error: null }));
          return;
        } catch (refreshErr) {
          if (threadPageGenerationRef.current[threadId] !== refreshGeneration) return;
          setThreadPageById((prev) => ({ ...prev, [threadId]: { cursor: null, hasMore: false, loading: false } }));
          setWorkspace((prev) => ({ ...prev, error: formatDaemonError(refreshErr, "Failed to refresh thread.") }));
          return;
        }
      }
      setThreadPageById((prev) => ({ ...prev, [threadId]: { ...pageState, loading: false } }));
      setWorkspace((prev) => ({ ...prev, error: formatDaemonError(err, "Failed to load older messages.") }));
    }
  }, [threadPageById, workspace.selectedThreadId]);

  const handleRefreshThreadHistory = useCallback(async () => {
    const threadId = workspace.selectedThreadId;
    if (!threadId) return;
    const generation = nextThreadPageGeneration(threadId);
    setThreadPageById((prev) => ({ ...prev, [threadId]: { ...(prev[threadId] ?? { cursor: null, hasMore: false }), loading: true } }));
    try {
      const page = await getDaemonThreadPage(threadId);
      if (threadPageGenerationRef.current[threadId] !== generation) return;
      setWorkspace((prev) => ({ ...prev, threads: { ...prev.threads, [threadId]: page.thread } }));
      setThreadPageById((prev) => ({ ...prev, [threadId]: { cursor: page.older_cursor, hasMore: page.has_more, loading: false } }));
      setThreadRefreshNeeded((prev) => ({ ...prev, [threadId]: false }));
    } catch (err) {
      if (threadPageGenerationRef.current[threadId] !== generation) return;
      setThreadPageById((prev) => ({ ...prev, [threadId]: { ...(prev[threadId] ?? { cursor: null, hasMore: false }), loading: false } }));
      setWorkspace((prev) => ({ ...prev, error: formatDaemonError(err, "Failed to refresh thread.") }));
    }
  }, [workspace.selectedThreadId]);

  const handleChangeThread = async (id: string, change: ThreadChange) => {
    if (change.type === "delete" && workspaceRef.current.promptInFlight) {
      throw new Error("Wait for the current prompt to finish before deleting a thread.");
    }
    const updated = await changeDaemonThread(id, change).catch((error) => {
      throw new Error(formatDaemonError(error, "Unable to update this thread."));
    });
    threadChangeEpoch.current += 1;
    nextThreadPageGeneration(id);
    setThreadPageById((previous) => {
      const page = previous[id];
      if (!page) return previous;
      const next = { ...previous };
      if (updated) next[id] = { ...page, loading: false };
      else delete next[id];
      return next;
    });
    setWorkspace((previous) => {
      const threads = { ...previous.threads };
      if (updated && threads[id]) threads[id] = { ...threads[id], ...updated };
      if (!updated) delete threads[id];
      const selectedThreadId = previous.selectedThreadId === id && (!updated || updated.archived)
        ? resolveSelectedThreadId(null, Object.values(threads).filter((thread) => !thread.archived).map((thread) => thread.id))
        : previous.selectedThreadId;
      return { ...previous, threads, selectedThreadId };
    });
  };

  const handleCreateThread = useCallback(async () => {
    if (!live) {
      setWorkspace((prev) => ({ ...prev, error: "Live daemon is not connected." }));
      return;
    }
    navigationIntentRef.current += 1;
    try {
      const created = await createDaemonThread({
        title: "New Thread",
        provider: defaultProvider,
        model: defaultModel,
      });
      setWorkspace((prev) => ({
        ...prev,
        threads: { ...prev.threads, [created.id]: created },
        selectedThreadId: created.id,
        error: null,
      }));
      setPrompter(openPrompter());
    } catch (err) {
      setWorkspace((prev) => ({ ...prev, error: formatDaemonError(err, "Failed to create thread.") }));
    }
  }, [defaultModel, defaultProvider, live]);

  const handleDaemonSendPrompt: SendPromptHandler = useCallback(async (request) => {
    const active = workspace.selectedThreadId ? (workspace.threads[workspace.selectedThreadId] ?? null) : null;
    const navigationIntent = navigationIntentRef.current;
    setWorkspace((prev) => ({ ...prev, promptInFlight: true, error: null }));
    try {
      const res = await sendPromptToDaemonThread({
        thread: active,
        request,
        provider: defaultProvider,
        model: defaultModel,
        onThreadUpdated: (updated, stage) => {
          setWorkspace((prev) => applyPromptThreadUpdate(
            prev,
            updated,
            promptUpdateMaySelectThread(stage, navigationIntent, navigationIntentRef.current),
          ));
        },
      });
      setWorkspace((prev) => ({
        ...prev,
        promptInFlight: false,
        threads: { ...prev.threads, [res.thread.id]: res.thread },
      }));
      return { accepted: res.accepted };
    } catch (err) {
      const triage = triageDaemonError(err, "Prompt failed; check daemon connection.");
      setWorkspace((prev) => ({
        ...prev,
        promptInFlight: false,
        error: triage.guidance,
      }));
      return { accepted: false, error: triage.guidance };
    }
  }, [defaultModel, defaultProvider, workspace.selectedThreadId, workspace.threads]);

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
        provider: parent?.provider || defaultProvider,
        model: parent?.model || defaultModel,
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
  }, [defaultModel, defaultProvider, live, workspace.threads]);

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

  const threadList = Object.values(workspace.threads);
  const delegateList: DaemonDelegateRun[] = Object.values(workspace.delegates);
  const threadSummaries = fromDaemonThreads(threadList, delegateList);
  const activeThread = workspace.selectedThreadId ? (workspace.threads[workspace.selectedThreadId] ?? null) : null;
  const workingSubagentsCount = countWorkingSubagents(delegateList);
  const subagentTreeRoot = buildSubagentInspectorTree(
    activeThread,
    workspace.threads,
    delegateList,
    workspace.promptInFlight,
  );
  const delegateIdSet = new Set(delegateList.map((d) => d.id));
  const sortedSummaries = threadSummaries.filter((thread) => !thread.archived).sort((a, b) =>
    Number(Boolean(b.pinned)) - Number(Boolean(a.pinned)) || compareThreadsDesc(a, b),
  );
  const sideChatItems: SideChatItem[] = sortedSummaries.length > 1 || delegateList.length > 0
    ? sortedSummaries.map((summary) => {
        const isThread = Boolean(workspace.threads[summary.id]);
        const delegate = workspace.delegates[summary.id];
        return {
          id: summary.id,
          title: isThread ? summary.title : undefined,
          subtitle: !isThread ? (delegate?.summary ?? null) : null,
          kind: delegateIdSet.has(summary.id) || summary.parentThreadId !== null ? "subagent" : "thread",
          status: mapThreadRunStateToSideChatStatus(summary.runState),
          model: summary.model,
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
  const activeEntries = promptEntries.length > 0
    ? promptEntries
    : threadMessagesToStreamEntries(
        activeThread,
        delegateList,
        activeThread ? workspace.streamingMessages[activeThread.id] : undefined,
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
  const threadsDrawerProps = {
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
    errorText: workspace.error,
  };

  const selectView = (id: View) => {
    const next = selectViewClosingPrompter(prompter, id);
    setPrompter(next.prompter);
    setView(next.view);
  };

  const commandPaletteActions: CommandPaletteAction[] = [
    {
      id: "view-overview",
      category: "View",
      label: "Switch to Overview",
      keywords: ["overview", "home", "dashboard", "telemetry"],
      shortcut: "1",
      onSelect: () => selectView("overview"),
    },
    {
      id: "view-providers",
      category: "View",
      label: "Switch to Projects & Timeline",
      keywords: ["projects", "timeline", "providers", "pacing"],
      shortcut: "2",
      onSelect: () => selectView("providers"),
    },
    {
      id: "view-graph",
      category: "View",
      label: "Switch to Fleet Graph (Orbit)",
      keywords: ["fleet", "orbit", "graph", "topology"],
      shortcut: "3",
      onSelect: () => selectView("graph"),
    },
    {
      id: "view-flowchart",
      category: "View",
      label: "Switch to Flowchart",
      keywords: ["flowchart", "orbis", "dependencies"],
      shortcut: "4",
      onSelect: () => selectView("flowchart"),
    },
    {
      id: "view-diagnostics",
      category: "View",
      label: "Switch to Safety & Diagnostics",
      keywords: ["safety", "diagnostics", "license", "hooks"],
      shortcut: "5",
      onSelect: () => selectView("diagnostics"),
    },
    {
      id: "view-updates",
      category: "View",
      label: "Switch to Fleet & Mesh",
      keywords: ["fleet", "updates", "mesh", "tailscale"],
      shortcut: "6",
      onSelect: () => selectView("updates"),
    },
    {
      id: "view-schedules",
      category: "View",
      label: "Switch to Schedules",
      keywords: ["schedules", "cron", "tasks", "autopilot"],
      shortcut: "7",
      onSelect: () => selectView("schedules"),
    },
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
      label: threadsOpen ? "Hide Threads Drawer" : "Show Threads Drawer",
      keywords: ["threads", "conversations", "drawer"],
      onSelect: () => setThreadsOpen((o) => !o),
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
    <div className="shell" data-mode={mode} style={themeCssVars}>
      <div className="shell-main" ref={shellBgRef} aria-hidden={(onboardingOpen || cmdkOpen || addProviderOpen || newProjectOpen) || undefined}>
        <nav className="nav" aria-label={PUBLIC_BRAND_TITLE}>
          <div className="brand"><span className="mark" aria-hidden />{PUBLIC_BRAND_TITLE}</div>
          <NavTabs tabs={VIEWS} active={view} onSelect={selectView} onIntent={preloadView} label="Sections" orientation="horizontal" />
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
            <button
              type="button"
              className="nav-item prompter-open"
              aria-pressed={prompter.open}
              onMouseEnter={preloadPrompter}
              onFocus={preloadPrompter}
              onClick={() => setPrompter(togglePrompter)}
            >
              {PROMPTER_LABEL}
            </button>
            <ModeSwitcher
              mode={mode}
              onSelectMode={handleSelectMode}
              onOpenOnboarding={() => setOnboardingOpen(true)}
              onOnboardingIntent={preloadOnboarding}
              triggerRef={modeSwitcherBtnRef}
            />
          </div>
        </nav>
        {threadsOpen && !prompter.open && (
          <div className="content threads-host" role="region" aria-label="Threads drawer">
            <Suspense fallback={null}>
              <ThreadsWorkspaceDrawer {...threadsDrawerProps} />
            </Suspense>
          </div>
        )}
        {prompter.open && (
          <div className="content prompter-host" role="region" aria-label={PROMPTER_LABEL}>
            <div style={{ display: "flex", gap: "12px", height: "100%", minHeight: 0 }}>
              {threadsOpen && (
                <Suspense fallback={null}>
                  <ThreadsWorkspaceDrawer {...threadsDrawerProps} />
                </Suspense>
              )}
              <div style={{ flex: 1, minWidth: 0 }}>
                <Suspense fallback={null}>
                  <OrchestratorPage
                    state={prompterStateFromThread(snap?.data ?? null, live, activeThread, workspace.promptInFlight)}
                    entries={activeEntries}
                    onSendPrompt={effectiveSendHandler}
                    threadPills={threadsOpen ? undefined : prompterThreadPills}
                    onSelectThread={handleSelectThread}
                    executionStage={activeExecutionStage}
                    disableEscape={Boolean(onboardingOpen) || subagentsOpen || cmdkOpen || addProviderOpen || newProjectOpen}
                    onBack={() => setPrompter(closePrompter())}
                    sideChats={threadsOpen ? undefined : sideChatItems}
                    activeSideChatId={selectedThreadId}
                    onSelectSideChat={handleSelectSideChat}
                    onInspectSubagents={() => setSubagentsOpen(true)}
                    experienceMode={mode}
                  />
                </Suspense>
                {selectedThreadId && threadPageById[selectedThreadId]?.hasMore && (
                  <button type="button" onClick={() => void handleLoadOlderMessages()} disabled={threadPageById[selectedThreadId]?.loading}>
                    {threadPageById[selectedThreadId]?.loading ? "Loading older messages…" : "Load older messages"}
                  </button>
                )}
                {selectedThreadId && threadRefreshNeeded[selectedThreadId] && (
                  <button type="button" onClick={() => void handleRefreshThreadHistory()} disabled={threadPageById[selectedThreadId]?.loading}>
                    {threadPageById[selectedThreadId]?.loading ? "Refreshing thread history…" : "Refresh thread history"}
                  </button>
                )}
              </div>
            </div>
          </div>
        )}
        <main className="content" id={panelId(view)} hidden={prompter.open} role="tabpanel" aria-labelledby={tabId(view)} tabIndex={0}>
          {view === "overview" && (
            <Overview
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
              guideDismissed={guideDismissed}
              onDismissGuide={handleDismissGuide}
              onRestoreGuide={handleRestoreGuide}
              tokenEconomics={releasePanels.tokenEconomics ?? null}
              cachedSnapshotAtMs={cachedSnapshotAtMs}
              onNewProject={() => setNewProjectOpen(true)}
              projectNotice={projectNotice}
              onDismissProjectNotice={() => setProjectNotice(null)}
              createdProjects={createdProjects}
            />
          )}
          {view === "providers" && (
            <div className="stack">
              <div className="np-cta-row">
                <button
                  type="button"
                  className={`btn primary np-cta-btn${isDefaultUiMode(mode) ? " is-prominent" : ""}`}
                  data-testid="new-project-btn"
                  data-prominent={isDefaultUiMode(mode) ? "true" : "false"}
                  onClick={() => setNewProjectOpen(true)}
                >
                  + New Project
                </button>
              </div>
              <Suspense fallback={null}>
                <TimelinePanel snapshot={snap?.data} nowMs={now} />
              </Suspense>
              <ProvidersPacing loaded={pacing} meters={snap?.data?.meters ?? null} busy={busy} pendingId={pendingId}
                               actionError={pacingError} onSetMode={setPacingMode} onRefresh={refresh} />
              <BurnModeModelsCard
                minimized={Boolean(minimized[BURN_MODE_MODELS_CARD_ID])}
                onToggleMinimize={handleToggleMinimize}
              />
              <Providers loaded={providers} />
              <div className="head-actions">
                <button type="button" className="btn" onClick={() => setAddProviderOpen(true)}>+ Add Provider</button>
                {savedProviders.length > 0 && (
                  <span className="muted small" data-testid="saved-provider-count">
                    {savedProviders.length} custom provider{savedProviders.length === 1 ? "" : "s"} saved
                  </span>
                )}
              </div>
              {savedProviderNotice && (
                <div className="banner" role="status" data-testid="saved-provider-notice">
                  <span>{savedProviderNotice}</span>
                  <button
                    type="button"
                    className="btn"
                    onClick={() => setSavedProviderNotice(null)}
                    aria-label="Dismiss saved provider notice"
                  >
                    Dismiss
                  </button>
                </div>
              )}
              <ColabControlsCard minimized={Boolean(minimized[COLAB_CONTROLS_CARD_ID])} onToggleMinimize={handleToggleMinimize} />
            </div>
          )}
          {view === "graph" && (
            <Suspense fallback={null}>
              <FleetGraphPanel snap={snap} source={source} />
            </Suspense>
          )}
          {view === "schedules" && (
            <Suspense fallback={null}>
              <ScheduledTasksPanel client={scheduleClient} />
            </Suspense>
          )}
          {view === "flowchart" && (
            <Suspense fallback={null}>
              <OrbisFlowchartView
                snapshot={releasePanels.orbisSnapshot ?? null}
                isDemo={Boolean(releasePanels.orbisSnapshot) && source?.kind === "demo"}
                dependencyNodes={releasePanels.orbisDependencies}
              />
            </Suspense>
          )}
          {view === "diagnostics" && (
            <SettingsPage>
              <SettingsGroup id="license" title="License" description="Edition, entitlements and license diagnostics.">
                <EditionLicenseCard
                  snapshot={licenseSnapshot}
                  nowUnixSecs={Math.floor(now / 1000)}
                  onImport={(fields) => setImportedLicense(importedLicenseSnapshot(fields))}
                />
                <Suspense fallback={null}>
                  <LicenseDiagnosticsPanel />
                </Suspense>
              </SettingsGroup>
              <SettingsGroup id="safety" title="Safety" description="Limits that keep automated work inside the approved envelope.">
                <SafetyEnvelopeCard
                  envelope={onboarding.proEnvelope}
                  minimized={Boolean(minimized["safety-envelope"])}
                  onToggleMinimize={handleToggleMinimize}
                />
              </SettingsGroup>
            </SettingsPage>
          )}
          {view === "updates" && (
            <SettingsPage>
              <Suspense fallback={null}>
                <UpdatesPanel />
              </Suspense>
              <SettingsGroup id="fleet" title="Fleet" description="Pro envelope limits, paired hosts and mesh sharing.">
                <FleetEnvelopeCard
                  envelope={onboarding.proEnvelope}
                  minimized={Boolean(minimized["fleet-envelope"])}
                  onToggleMinimize={handleToggleMinimize}
                />
                <TailscalePairingCard
                  configuredHosts={onboarding.proEnvelope.tailscaleHosts}
                  minimized={Boolean(minimized[TAILSCALE_PAIRING_CARD_ID])}
                  onToggleMinimize={handleToggleMinimize}
                />
                <FleetMeshSharingCard
                  minimized={Boolean(minimized["fleet-mesh-sharing"])}
                  onToggleMinimize={handleToggleMinimize}
                />
              </SettingsGroup>
              <SettingsGroup id="routing" title="Routing and knowledge" description="How tasks pick a model and which context they can retrieve.">
                <DynamicRagSettingsCard
                  minimized={Boolean(minimized[DYNAMIC_RAG_CARD_ID])}
                  onToggleMinimize={handleToggleMinimize}
                />
                <CollapsibleCard
                  id="auto-task-routing"
                  title="Auto-Mode Task Routing"
                  minimized={minimized["auto-task-routing"] ?? true}
                  onToggleMinimize={handleToggleMinimize}
                >
                  <AutoTaskRoutingSettings />
                </CollapsibleCard>
              </SettingsGroup>
              <SettingsGroup id="appearance" title="Appearance" description="Theme, colors and density for Dark and Light modes.">
                <CollapsibleCard
                  id="fleet-theme-studio"
                  title="Theme Studio & Appearance"
                  summary={themeState.themeName}
                  minimized={minimized["fleet-theme-studio"] ?? true}
                  onToggleMinimize={handleToggleMinimize}
                >
                  <Suspense fallback={null}>
                    <ThemeStudioPanel onThemeChange={setThemeState} />
                  </Suspense>
                </CollapsibleCard>
              </SettingsGroup>
            </SettingsPage>
          )}
        </main>
        <nav className="bottom-nav" aria-label="Mobile navigation">
          {VIEWS.map((t) => {
            const selected = t.id === view;
            return (
              <button
                key={t.id}
                type="button"
                className={`bottom-tab${selected ? " active" : ""}`}
                aria-current={selected ? "page" : undefined}
                onClick={() => selectView(t.id)}
                onMouseEnter={() => preloadView(t.id)}
                onFocus={() => preloadView(t.id)}
              >
                {t.label}
              </button>
            );
          })}
        </nav>
        {subagentsOpen && (
          <div className="subagent-drawer-host" data-testid="subagent-drawer-host">
            <Suspense fallback={null}>
              <SubagentInspectorDrawer
                open={subagentsOpen}
                root={subagentTreeRoot}
                selectedId={selectedSubagentId}
                onSelectNode={(nodeId) => setSelectedSubagentId(nodeId)}
                onBack={() => setSelectedSubagentId(null)}
                onStop={live ? (nodeId) => handleCancelDelegate(nodeId, true) : undefined}
                disableEscape={Boolean(onboardingOpen) || cmdkOpen || addProviderOpen}
                onClose={closeAgents}
              />
            </Suspense>
          </div>
        )}
      </div>
      {onboardingOpen !== null && (
        <Suspense fallback={null}>
          <OnboardingModal
            open={onboardingOpen}
            isReopen={onboarding.completed}
            initialMode={mode}
            initialEnvelope={onboarding.proEnvelope}
            returnFocusRef={modeSwitcherBtnRef}
            onComplete={handleCompleteOnboarding}
            onSkip={handleSkipOnboarding}
            onCancel={handleCancelOnboarding}
          />
        </Suspense>
      )}
      <CommandPalette
        open={cmdkOpen}
        onClose={() => setCmdkOpen(false)}
        actions={commandPaletteActions}
      />
      <AddProviderModal
        open={addProviderOpen}
        onClose={() => setAddProviderOpen(false)}
        onSave={handleSaveProvider}
      />
      <NewProjectModal
        open={newProjectOpen}
        mode={mode}
        onClose={() => setNewProjectOpen(false)}
        onCreate={handleCreateProject}
      />
    </div>
  );
}

export function Overview(props: {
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
  guideDismissed?: boolean;
  onDismissGuide?: () => void;
  onRestoreGuide?: () => void;
  /// Live token-economics payload; absent or null renders the card's fail-closed Unknown state.
  tokenEconomics?: TokenEconomicsPayload;
  /// Epoch ms when a localStorage-cached live snapshot was saved (null when live or uncached).
  cachedSnapshotAtMs?: number | null;
  onNewProject?: () => void;
  projectNotice?: string | null;
  onDismissProjectNotice?: () => void;
  createdProjects?: readonly CreatedProjectPayload[];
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
    guideDismissed = false,
    onDismissGuide = () => undefined,
    onRestoreGuide = () => undefined,
    tokenEconomics = null,
    cachedSnapshotAtMs = null,
    onNewProject,
    projectNotice = null,
    onDismissProjectNotice,
    createdProjects = [],
  } = props;
  const s = snap?.data ?? null;
  const hasLiveData = s !== null && snap?.offline === null;
  const liveWithoutAge = s && source?.kind === "live" && s.snapshot_age_s === null;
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
      : `${snapshotText("Snapshot")} · updated ${age(s.snapshot_age_s)}`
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
          <h1>Overview</h1>
          <p className="muted">{subtitle}</p>
        </div>
        <div className="head-actions">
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
      <OfflineBanner reason={snap?.offline ?? null} />
      <ErrorBanner error={snap?.error ?? null} hasLiveData={hasLiveData} subject="snapshot" />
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
      {createdProjects.length > 0 && (
        <div className="chips start" aria-label="Created projects" data-testid="created-projects-strip">
          {createdProjects.map((project) => (
            <span key={project.id} className="chip" data-project-priority={project.priority}>
              {project.name} · {formatPriorityLabel(project.priority, mode)} · {formatOrchestratorLabel(project.orchestrator)}
            </span>
          ))}
        </div>
      )}
      <GuideBanner
        snap={s}
        mode={mode}
        dismissed={guideDismissed}
        minimized={Boolean(minimized[GUIDE_CARD_ID])}
        onToggleMinimize={onToggleMinimize}
        onDismiss={onDismissGuide}
        onRestore={onRestoreGuide}
      />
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
              <MeterCard
                key={m.source}
                row={m}
                even={s.weekly_elapsed_pct}
                burn={burnFor(m)}
                now={now}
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
  now,
  mode,
  minimized,
  onToggleMinimize,
}: {
  row: MeterRow;
  even: number | null;
  burn: BurnPolicy | null;
  now: number;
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
        <span>5h reset in {countdown(row.resets_at, now)}</span>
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
  const [draft, setDraft] = useState<Record<string, BurnPolicy>>({});
  const data = loaded?.data ?? null;
  const offline = loaded?.offline ?? null;
  const error = loaded?.error ?? null;
  const hasLiveData = data !== null && offline === null;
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
      <OfflineBanner reason={offline} />
      <ErrorBanner error={error} hasLiveData={hasLiveData} subject="provider configuration" />
      {data && !offline && !data.config_found && <div className="banner">No config.json yet; defaults are shown.</div>}
      {data && (
        <div className="table">
          <div className="tr th"><span>Provider</span><span>Auth</span><span>Meter</span><span>Burn policy</span></div>
          {data.providers.map((p) => {
            const value = draft[p.id] ?? p.burn_policy;
            return (
              <div className="tr" key={p.id}>
                <span className="strong">{p.name}</span>
                <span>
                  <span className={`chip auth-${p.auth_mode}`}>{AUTH_LABEL[p.auth_mode]}</span>
                  {p.key_env_names.length > 0 && <span className="muted small"> {p.key_env_names.join(", ")}</span>}
                </span>
                <span>{p.metered ? "Live meter" : "—"}</span>
                <span>
                  <select value={value} aria-label={`Burn policy for ${p.name}`}
                          onChange={(e) => setDraft({ ...draft, [p.id]: e.target.value as BurnPolicy })}>
                    {BURN_POLICIES.map((b) => <option key={b} value={b}>{BURN_LABEL[b]}</option>)}
                  </select>
                  {value !== p.burn_policy && <span className="muted small"> Preview only; not saved</span>}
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
  const hasLiveData = data !== null && license?.offline === null;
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
      <OfflineBanner reason={license?.offline ?? null} />
      <ErrorBanner error={license?.error ?? null} hasLiveData={hasLiveData} subject="license status" />
      {data && (
        <dl className="facts">
          <dt>Enforcement</dt><dd>{data.enforced ? "On" : "Off"}</dd>
          <dt>Reason</dt><dd>{reasonText(data.reason)}</dd>
        </dl>
      )}
    </article>
  );
}
