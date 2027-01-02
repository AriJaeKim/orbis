import { Fragment, useContext, useMemo, useState, type ComponentType, type ReactNode } from "react";
import { loadSkills } from "../components/agent-brain/skillSettings";
import { loadHostAgentBrainState } from "../components/agent-brain/agentBrainState";
import { workbenchHistory } from "../components/live-chat/workbenchHistory";
import { WorkbenchChatContext } from "../components/live-chat/WorkbenchChatContext";
import { lazyPanel } from "../lazyPanels";
import { LiveFeed } from "./LiveFeed";
import { SafetyGuardrailsCard } from "../components/safety-guardrails/SafetyGuardrailsCard";
import { forceReleaseBacklog } from "./backlogRelease";
import {
  cancelRuntimeRequest, decideApproval, inviteTeammate, loadApprovals, loadHud, loadQueue, loadRagSnapshot, loadTeam, reconcileApproval,
  saveBookmarks, updateRole,
  loadAirGap, loadContextPolicy, loadHardware, loadProviderAuth, loadRagFeed,
  loadRefill, loadRouting, type Setting,
} from "./panelFeeds";
import { loadPools, loadPoolSettings } from "./poolFeeds";
import { loadPacing } from "./pacingFeed";
import { HostSummary } from "./HostSummary";
import {
  ORBIT_POLL_INTERVAL_MS, loadFilePolicyFeed, loadSafetyHostFeed, loadSweeperTelemetry, loadTokenEconomics, orbitGraph,
  UNKNOWN_TOKEN_TELEMETRY, visualizerSeed, visualizerTelemetry,
} from "../panelS4Feeds";
import {
  applyAgentBrainDraft, DIAGNOSTICS_ARTIFACTS, exportDiagnosticsBundle, loadFleetGraph, loadProjectVisualizer,
  runHealthProbe, scanIdleWorktrees, sendLiveChatTurn, testByokConnection,
} from "../panelS4Actions";
import {
  applyAgentFiles, approveGuardRule, authorizeSafetyChange, daemonGuardPreview, loadAgentFiles, pruneApprovedWorktrees,
  testConnector, testProviderConnection,
} from "../panelWiringActions";
import {
  loadDaemonConnectors, loadPreToolRules, refuseUnloadedSave, saveDaemonConnectors, savePreToolRules,
} from "../panelSettingsActions";
import type { HealthProbeAndSupportCardProps } from "../components/commercial-ops/HealthProbeAndSupportCard";
import type { ByokByoSubPanelProps } from "../components/commercial-ops/ByokByoSubPanel";
import type { PoolSettings, ProjectPoolsSection } from "../components/refill-hook";
import type { ProjectPoolsResponse } from "../generated/v1-contract";
import type { StorageSweeperTelemetry } from "../components/pro-power/types";

const POOLS_POLL_MS = 5_000;

// These panels commit their drafts synchronously. Hide optimistic confirmations until the daemon replies.
function Editor<T>({ setting, render }: {
  setting: Setting<T>;
  render: (value: T, save: (next: T) => void) => ReactNode;
}) {
  const [prevProp, setPrevProp] = useState(setting);
  const [current, setCurrent] = useState(setting);
  const [version, setVersion] = useState(0);
  const [interacted, setInteracted] = useState(false);
  const [state, setState] = useState<"ready" | "saving" | "error">("ready");
  if (setting !== prevProp) {
    setPrevProp(setting);
    if (!interacted) {
      if (JSON.stringify(setting.value) !== JSON.stringify(current.value)) setVersion((v) => v + 1);
      setCurrent(setting);
    }
  }
  function save(next: T) {
    setInteracted(true);
    setState("saving");
    current.save(next).then(
      confirmed => { setCurrent(confirmed); setState("ready"); },
      () => setState("error"),
    );
  }
  if (state === "saving") return <p role="status">Saving settings…</p>;
  if (state === "error") return <p role="alert">Could not confirm all changes. Refresh to check saved settings.</p>;
  return <Fragment key={version}>{current.note && <p className="muted">{current.note}</p>}{render(current.value, save)}</Fragment>;
}

/// Keeps the draft on screen when a save fails, and saves again from the last confirmed state.
function PoolsEditor({ setting, live, Section }: {
  setting: Setting<PoolSettings>;
  live: ProjectPoolsResponse | null;
  Section: typeof ProjectPoolsSection;
}) {
  const [prevProp, setPrevProp] = useState(setting);
  const [current, setCurrent] = useState(setting);
  const [version, setVersion] = useState(0);
  const [interacted, setInteracted] = useState(false);
  if (setting !== prevProp) {
    setPrevProp(setting);
    if (!interacted) {
      if (JSON.stringify(setting.value) !== JSON.stringify(current.value)) setVersion((v) => v + 1);
      setCurrent(setting);
    }
  }
  return <Section key={version} settings={current.value} live={live} onSave={async (next) => {
    setInteracted(true);
    const confirmed = await current.save(next);
    setCurrent(confirmed);
    return confirmed.value;
  }} />;
}

/// A whole-list settings panel whose daemon GET failed or is still in flight. Its Apply would PUT the full list,
/// so it must never send the local defaults shown here: the controls are disabled and the panel's Apply handler
/// refuses without calling the daemon.
function UnloadedSettings({ source, testId, children }: { source: string; testId: string; children: ReactNode }) {
  return <>
    <p className="banner" role="status" data-testid={testId}>
      {source} are not loaded from the daemon. Editing and Apply are off, so local defaults cannot overwrite the
      daemon's saved {source.toLowerCase()}.
    </p>
    <fieldset disabled>{children}</fieldset>
  </>;
}

/// Registry of the feature panels the desktop shell reaches through the Panels view.
///
/// Every entry is lazy-loaded, so opening the shell does not pay for panels nobody opens. A panel gets only the
/// host callbacks and data the daemon can actually back; everything else runs in the panel's documented
/// fail-closed mode (local draft, "Unknown" or "unavailable"). Panels with a matching daemon read are wrapped in
/// `LiveFeed`, which loads the daemon reply through `panelFeeds` or `panelS4Feeds`.

export const WORKBENCH_GROUPS = [
  { id: "general", label: "General" },
  { id: "appearance", label: "Appearance" },
  { id: "providers", label: "Providers" },
  { id: "routing", label: "Routing" },
  { id: "agents", label: "Agents" },
  { id: "safety", label: "Safety & Hooks" },
  { id: "integrations", label: "Integrations" },
  { id: "devices", label: "Devices" },
  { id: "system", label: "System" },
] as const;

export type WorkbenchGroupId = typeof WORKBENCH_GROUPS[number]["id"];

export interface WorkbenchPanelProps {
  /// The item a link named, for panels that list items.
  itemId?: string;
}

export interface WorkbenchPanelDef {
  id: string;
  label: string;
  group: WorkbenchGroupId;
  /// One line shown above the panel so the user knows what it is for.
  summary: string;
  /// Honest caveat shown above the panel when it renders simulated or draft-only content.
  notice?: string;
  Component: ComponentType<WorkbenchPanelProps>;
  preload: () => void;
}

function AirGapPreference() {
  return <LiveFeed source="Air-gap preference" load={loadAirGap} render={(setting, _reload, _rev, refreshRev) =>
    setting ? <Editor key={refreshRev} setting={setting} render={(enabled, save) =>
      <label className="pp-switch-label">
        <input id="pp-airgap-toggle" type="checkbox" checked={enabled}
          onChange={(event) => save(event.target.checked)} />
        <span className="strong">Offline Air-Gap Mode</span>
      </label>
    } /> : <p>Air-gap preference unavailable.</p>
  } />;
}

function BookmarkEditor({ feed, children }: {
  feed: Awaited<ReturnType<typeof loadQueue>>;
  children: (bookmarks: typeof feed.bookmarks) => ReactNode;
}) {
  const [prevFeed, setPrevFeed] = useState(feed);
  const [bookmarks, setBookmarks] = useState(feed.bookmarks);
  const [status, setStatus] = useState<"ready" | "saving" | "failed" | "saved">("ready");
  if (feed !== prevFeed) {
    setPrevFeed(feed);
    if (status === "ready") setBookmarks(feed.bookmarks);
  }
  return <>
    <form aria-label="Add bookmark" onSubmit={async (event) => {
      event.preventDefault();
      if (status === "saving") return;
      const form = event.currentTarget;
      const data = new FormData(form);
      const field = (name: string) => String(data.get(name) ?? "").trim();
      setStatus("saving");
      try {
        const latest = await loadQueue();
        const next = await saveBookmarks([...latest.bookmarks, {
          id: crypto.randomUUID(), title: field("title"), track: field("track"), url: field("url"),
          summary: "", tags: [], verdict: "bookmark", savedAtEpochS: Math.floor(Date.now() / 1000),
        }]);
        setBookmarks(next);
        form.reset();
        setStatus("saved");
      } catch {
        setStatus("failed");
      }
    }}>
      <fieldset disabled={status === "saving"}>
        <legend>Add bookmark</legend>
        <label>Title <input name="title" required maxLength={320} /></label>
        <label>Track <input name="track" required maxLength={64} /></label>
        <label>URL <input name="url" type="url" required maxLength={2048} /></label>
        <button type="submit">Save bookmark</button>
      </fieldset>
      {status === "failed" && <p role="alert">Save unconfirmed. Refresh before retrying.</p>}
      {status === "saved" && <p role="status">Bookmark saved.</p>}
    </form>
    {children(bookmarks)}
  </>;
}

/// Stable host handlers and props for the S4 panels. Each wrapper passes only the panel's own argument, so a
/// handler's injectable transport parameter is never filled by accident.
const HEALTH_SUPPORT: HealthProbeAndSupportCardProps = {
  initialArtifacts: [...DIAGNOSTICS_ARTIFACTS],
  onRunHealthProbe: () => runHealthProbe(),
  onExportSupportBundle: (artifacts) => exportDiagnosticsBundle(artifacts),
};
const BYOK: ByokByoSubPanelProps = { savedProfileOnly: true, onTestConnection: (provider) => testByokConnection(provider) };
const UNKNOWN_SWEEPER: StorageSweeperTelemetry = {
  diskFreeGb: null, idleWorktreesCount: null, staleMergedWorktreesCount: null, idleBuildCacheGb: null, candidates: [], asOfIso: null,
};

function def(
  id: string,
  label: string,
  group: WorkbenchGroupId,
  summary: string,
  load: () => Promise<{ default: ComponentType<WorkbenchPanelProps> }>,
  notice?: string,
): WorkbenchPanelDef {
  const { Panel, preload } = lazyPanel(load);
  return { id, label, group, summary, notice, Component: Panel, preload };
}

export const WORKBENCH_PANELS: readonly WorkbenchPanelDef[] = [
  def("context-window", "Context window", "general", "Context budget and compaction thresholds.",
    () => import("../components/operator-controls/ContextWindowPanel")
      .then(({ ContextWindowPanel }) => ({
        default: () => <LiveFeed source="Context policy" load={loadContextPolicy}
          render={(setting, _reload, _rev, refreshRev) => setting
            ? <Editor key={refreshRev} setting={setting} render={(config, save) =>
              <ContextWindowPanel initialConfig={config} effectiveConfig={config} storage={null} onChange={save} />} />
            : <fieldset disabled><ContextWindowPanel storage={null} /></fieldset>} />,
      }))),
  def("context-lifecycle", "Context lifecycle", "general", "Per-thread context health, overrides, bookmarks, clear, restore and evaluator.",
    () => import("../components/context-lifecycle/ContextLifecyclePanel")
      .then(({ ContextLifecyclePanel }) => ({
        default: () => <ContextLifecyclePanel />,
      }))),
  def("thread-mailbox", "Thread mailbox", "agents", "Unified cross-provider thread mailbox with fail-closed ML isolation.",
    () => import("../components/thread-mailbox/ThreadMailboxPanel")
      .then(({ ThreadMailboxPanel }) => ({
        default: () => <ThreadMailboxPanel />,
      }))),
  def("turn-events", "Turn Events & Settlement", "agents", "Inspect lifecycle events and open dependencies by thread.",
    () => import("./TurnEvents")),
  def("account-watch", "Account Watch", "integrations", "Manage public feeds and check delivery status.",
    () => import("./AccountWatch")),
  def("hardware-gates", "Hardware gates", "devices", "Disk, concurrency, PR and Tailscale settings.",
    () => import("../components/operator-controls/HardwareResourceGatesPanel")
      .then(({ HardwareResourceGatesPanel }) => ({
        default: () => <LiveFeed source="Hardware gates" load={loadHardware}
          render={(setting, _reload, _rev, refreshRev) => setting && <Editor key={refreshRev} setting={setting} render={(config, save) =>
            <HardwareResourceGatesPanel initialConfig={config} storage={null} onChange={save}
              effectiveConfig={config.tailscaleHosts.length ? undefined : config} />} />} />,
      })),
    "Disk, parallel runs, PR caps and Tailscale save immediately. The daemon cannot save RAM, CPU or core overrides."),
  def("pro-safety-hooks", "Safety hooks", "safety", "Pre-tool safety hooks and the master disable switch.",
    () => import("../components/operator-controls/ProSafetyHooksPanel")
      .then(({ ProSafetyHooksPanel }) => ({
        default: () => <LiveFeed source="Hook timers, custom scripts and grants" load={loadSafetyHostFeed}
          render={(rows) => <>
            <HostSummary label="Daemon safety state" rows={rows} />
            <SafetyGuardrailsCard />
            <ProSafetyHooksPanel onAuthorizeSafetyChange={(draft) => authorizeSafetyChange(draft)} />
          </>} />,
      })),
    "Hook timers, custom scripts and grant status are read from the daemon. Apply sends the switches to the daemon's hooks safety route."),
  def("pretool-settings", "Pre-tool rules", "safety", "Rules evaluated before an agent tool call runs.",
    () => import("../components/pretool-settings/PreToolSettingsPanel")
      .then(({ PreToolSettingsPanel }) => ({
        default: () => <LiveFeed source="File policy" load={loadFilePolicyFeed}
          render={(rows) => <><HostSummary label="Daemon file policy" rows={rows} />
            <LiveFeed source="Pre-tool rules" load={loadPreToolRules} render={(rules, _reload, revision) => rules
              ? <PreToolSettingsPanel key={`daemon-${revision}`} initialRules={rules} onApply={(next) => savePreToolRules(next)} />
              : <UnloadedSettings source="Pre-tool rules" testId="pretool-rules-unloaded">
                <PreToolSettingsPanel key="local" onApply={refuseUnloadedSave("Pre-tool rules")} />
              </UnloadedSettings>} /></>} />,
      })),
    "The file-access policy is read from the daemon. Rules load from and save to the daemon's pre-tool rules route. Until they load, editing and Apply stay off."),
  def("rule-builder", "Rule builder", "safety", "Draft safety rules, hooks and skills with a read-only guard preview.",
    () => import("../components/rule-builder/RuleBuilderPanel")
      .then(({ RuleBuilderPanel }) => ({
        default: () => <RuleBuilderPanel
          guardPreviewEvaluator={daemonGuardPreview()}
          onApprove={(draft) => approveGuardRule(draft)} />,
      })),
    "The guard preview is evaluated read-only by the daemon's guard preview route. Approve saves the rule through the daemon's guard rule route."),
  def("refill-hook", "Refill hook", "routing", "Keep a minimum number of agent streams active.",
    () => import("../components/refill-hook")
      .then(({ RefillHookPanel, ProjectPoolsSection }) => ({
        default: () => <>
          <LiveFeed source="Refill settings" load={loadRefill}
            render={(setting, _reload, _rev, refreshRev) => setting && <Editor key={refreshRev} setting={setting} render={(config, save) =>
              <RefillHookPanel initialConfig={config} onApply={save} />} />} />
          <LiveFeed source="Project pools" load={loadPoolSettings}
            render={(setting, _reload, _rev, refreshRev) => setting && <LiveFeed source="Worker budgets" load={loadPools} pollMs={POOLS_POLL_MS}
              render={live => <PoolsEditor key={refreshRev} setting={setting} live={live} Section={ProjectPoolsSection} />} />} />
        </>,
      })),
    "Refill stops at the stream maximum and pauses when RAM reaches the ceiling."),
  def("pro-routing", "Routing and limits", "routing", "Fleet limits, routing rules and a local dry-run.",
    () => import("../components/pro-routing/ProRoutingPanel")
      .then(({ ProRoutingPanel }) => ({
        default: () => <LiveFeed source="Routing rules" load={loadRouting}
          render={(setting, _reload, _rev, refreshRev) => setting ? <Editor key={refreshRev} setting={setting} render={(config, save) =>
            <ProRoutingPanel initialConfig={config} onApply={save} />} /> : <ProRoutingPanel />} />,
      })),
    "Use comma-separated keywords and a daemon model or auto. Fallback chains, offload, queue depth and hourly limits are unsupported."),
  def("pro-power", "Pro power", "system", "Storage sweeper, token efficiency, quiet hours, air-gap and rollback.",
    () => Promise.all([import("../components/pro-power/ProPowerPanel"), import("../components/pro-power/DaemonUpdaterCard")])
      .then(([{ ProPowerPanel }, { DaemonUpdaterCard }]) => ({
        default: () => <>
          <DaemonUpdaterCard />
          <LiveFeed source="Idle worktrees" load={loadSweeperTelemetry}
            render={(telemetry, _reload, revision) => <ProPowerPanel key={`${revision}-${telemetry?.asOfIso ?? "unknown"}`} storage={null}
              airGapControl={<AirGapPreference />}
              initialSweeperTelemetry={telemetry ?? UNKNOWN_SWEEPER} initialTokenTelemetry={UNKNOWN_TOKEN_TELEMETRY} initialSnapshot={null}
              onHostSweeperScan={(candidates) => scanIdleWorktrees(candidates)}
              onHostSweeperPrune={(request) => pruneApprovedWorktrees(request)} />} />
        </>,
      })),
    "Idle worktrees come from a daemon dry run. Prune removes only the approved worktrees, "
      + "after a fresh scan matches the preview. Disk space and savings are unknown. "
      + "The updater card reads the daemon's auto-updater and last-known-good SHA, and restore re-enables a removed "
      + "auto-updater. The daemon saves the air-gap preference. Dispatcher enforcement is unconfirmed. "
      + "Build rollback remains a local preview."),
  def("approval-inbox", "Approval inbox", "safety", "Pending tool and merge approvals awaiting a human decision.",
    () => import("../components/approval-inbox/ApprovalInboxPanel")
      .then(({ ApprovalInboxPanel }) => ({
        default: () => <LiveFeed source="Approval inbox" load={loadApprovals}
          render={requests => <ApprovalInboxPanel requests={requests} onDecision={decideApproval} reconcileDecision={reconcileApproval}
            onCancel={cancelRuntimeRequest} />} />,
      }))),
  def("agent-brain", "Agent brain", "agents", "Agent rules, skills and MCP server drafts.",
    () => import("../components/agent-brain/AgentBrainPanel")
      .then(({ AgentBrainPanel }) => ({
        default: () => <AgentBrainPanel
          initialState={loadHostAgentBrainState()} loadAgentFiles={loadAgentFiles} loadSkills={loadSkills}
          onApplyDraft={(request) => request.section === "agents"
            ? applyAgentFiles(request.files, request.baselines)
            : applyAgentBrainDraft(request)} />,
      })),
    "Add a server or enable a saved draft before applying. Apply adds selected stdio servers to the Claude "
      + "and Codex configs and saves enabled agent files to daemon agent memory. "
      + "The daemon stores skill settings. Coach decisions and memory notes stay local."),
  def("live-chat", "Chat composer", "agents", "Send text and files to the selected thread.",
    () => Promise.all([import("../components/live-chat/LiveChatComposerPanel"), import("../components/live-chat/LiveChatDensityFrame")])
      .then(([{ LiveChatComposerPanel }, { LiveChatDensityFrame }]) => ({
        default: function WorkbenchChat() {
          const { thread, live } = useContext(WorkbenchChatContext);
          const canSend = live && thread?.id && !thread.archived;
          const messages = useMemo(() => workbenchHistory(thread), [thread]);
          return (
            <LiveChatDensityFrame>
              {thread && <p className="muted">Thread: {thread.title || thread.id}</p>}
              <LiveChatComposerPanel
                threadId={thread?.id ?? ""}
                recordedMessages={messages}
                recordedThread
                initialState={{
                  voice: { status: "unavailable", engine: "No voice connection" },
                  context: { usedTokens: null, windowTokens: null, clearing: false, compacting: false, lastHandoffSummary: null },
                }}
                onSend={canSend ? request => sendLiveChatTurn(request) : undefined}
              />
            </LiveChatDensityFrame>
          );
        },
      }))),
  def("queue-bookmarks", "Queue and bookmarks", "general", "Queued work and bookmarked verdicts by track.",
    () => import("../QueueBookmarksPanel")
      .then(({ QueueBookmarksPanel }) => ({
        default: ({ itemId }: WorkbenchPanelProps) => <LiveFeed source="Work queue and bookmarks" load={loadQueue}
          render={(feed, reload, _rev, refreshRev) => feed === null
            ? <p className="muted" role="status" data-testid="queue-feed-unavailable">Work queue or bookmarks unavailable.</p>
            : <BookmarkEditor key={refreshRev} feed={feed}>{bookmarks =>
              <QueueBookmarksPanel queueItems={feed.items} bookmarks={bookmarks} initialItemId={itemId}
                onForceRelease={id => forceReleaseBacklog(id).then(reload)} />}</BookmarkEditor>} />,
      }))),
  def("connectors", "Connectors", "integrations", "Outbound connector configuration with secret-free apply.",
    () => import("../components/connectors/ConnectorsPanel")
      .then(({ ConnectorsPanel }) => ({
        default: () => <LiveFeed source="Connectors" load={loadDaemonConnectors} render={(connectors, _reload, revision) => connectors
          ? <ConnectorsPanel key={`daemon-${revision}`} initialConnectors={connectors}
            onApply={(next) => saveDaemonConnectors(next)} onTestConnector={(connector) => testConnector(connector)} />
          : <UnloadedSettings source="Connectors" testId="connectors-unloaded">
            <ConnectorsPanel key="local" storage={null} onApply={refuseUnloadedSave("Connectors")} />
          </UnloadedSettings>} />,
      })),
    "Connectors load from and save to the daemon's connectors route. Until they load, editing and Apply stay off. "
      + "Test checks the saved config and credential env var on the daemon; it does not contact the connector."),
  def("provider-connect", "Connect providers", "providers", "Quick connect and per-provider granularity for CLI sign-in.",
    () => import("../components/provider-connect/ProviderConnectPanel")
      .then(({ ProviderConnectPanel }) => ({
        default: () => <LiveFeed source="Provider sign-in status" load={loadProviderAuth}
          render={(feed) => <ProviderConnectPanel syncStreams observations={feed?.observations} nowMs={feed?.checkedAtMs}
            onTestConnection={(providerId) => testProviderConnection(providerId)} />} />,
      })),
    "Connection status and Test come from the daemon provider checks. Sign-in still runs in each provider CLI."),
  def("provider-pacing", "Pacing and install", "providers", "Per-provider pacing and install commands.",
    () => import("../components/provider-pacing/ProviderPacingAndInstallPanel")
      .then(({ ProviderPacingAndInstallPanel }) => ({
        default: () => <LiveFeed source="Provider pacing" load={loadPacing}
          render={(setting, _reload, _rev, refreshRev) => setting && <Editor key={refreshRev} setting={setting} render={(config, save) =>
            <ProviderPacingAndInstallPanel value={config} onApply={save} />} />} />,
      }))),
  def("commercial-ops", "Commercial ops", "providers", "Layer-3 metering, health probe, support bundle, BYOK and BYO-Sub settings.",
    () => Promise.all([import("../components/commercial-ops/CommercialOpsPanel"), import("../components/token-economics")])
      .then(([{ CommercialOpsPanel }, { TokenEconomicsCard }]) => ({
        default: () => <>
          <LiveFeed source="Token economics" load={loadTokenEconomics}
            render={(payload) => payload && <TokenEconomicsCard payload={payload} nowMs={Date.now()} />} />
          <CommercialOpsPanel healthSupportProps={HEALTH_SUPPORT} byokByoSubProps={BYOK} />
        </>,
      })),
    "Token economics, the health probe and the diagnostics bundle come from the daemon. Keys are never shown or stored here; " +
      "OpenAI checks only the saved Codex CLI and key. Custom URLs remain unverified."),
  def("resource-telemetry", "Resource Telemetry", "system", "Host sensor envelopes, daemon process samples and wave inhibit.",
    () => import("./ResourceTelemetry")),
  def("rag-directory", "RAG directory", "system", "Indexed documents grouped by folder.",
    () => import("../components/rag-directory/RagDirectoryPanel")
      .then(({ RagDirectoryPanel }) => ({
        default: () => <LiveFeed source="RAG index" load={loadRagFeed}
          render={(feed) => <RagDirectoryPanel documents={feed?.documents ?? null} summary={feed?.summary} />} />,
      })),
    "Documents are read from the daemon RAG index. Very large indexes are truncated by the daemon."),
  def("rag-visualizer", "RAG visualizer", "system", "Retrieval pipeline stages for the last query.",
    () => import("../components/rag-visualizer/RagVisualizerPanel")
      .then(({ RagVisualizerPanel }) => ({
        default: () => <LiveFeed source="RAG index and query telemetry" load={loadRagSnapshot}
          render={snapshot => <RagVisualizerPanel snapshot={snapshot} />} />,
      }))),

  def("visualizer", "Visualizer", "appearance", "Interactive graph of the fleet with a live spectrum.",
    () => import("../components/visualizer/VisualizerPanel")
      .then(({ VisualizerPanel }) => ({
        default: () => <LiveFeed source="Fleet peers and delegates" load={loadFleetGraph}
          render={(feed) => <VisualizerPanel seed={feed && visualizerSeed(feed)} telemetry={feed && visualizerTelemetry(feed)} />} />,
      })),
    "Machines come from fleet peers and providers from delegate runs. Only the running-agent count is reported; other telemetry reads Unknown."),
  def("project-visualizer", "Project orbit", "appearance", "3D orbit of one project's threads and queue.",
    () => import("../components/project-visualizer/ProjectVisualizerPanel")
      .then(({ ProjectVisualizerPanel }) => ({
        default: () => <LiveFeed source="Projects and threads" load={loadProjectVisualizer}
          render={(project) => <ProjectVisualizerPanel project={project} />} />,
      })),
    "Shows the newest daemon project. Only open threads linked to that project appear. The queue stays empty."),
  def("orbit-constellation", "Constellation", "appearance", "Routes between orchestrators and providers. The Orbit view shows the live fleet graph.",
    () => import("../components/orbit/OrbitConstellationPanel")
      .then(({ OrbitConstellationPanel }) => ({
        default: () => <LiveFeed source="Fleet peers and delegates" load={loadFleetGraph} pollMs={ORBIT_POLL_INTERVAL_MS}
          render={(feed) => {
            const graph = feed && orbitGraph(feed);
            return <OrbitConstellationPanel nodes={graph?.nodes} routes={graph?.routes} />;
          }} />,
      })),
    "Machines come from fleet peers and providers from delegate runs, refreshed by polling. Utilization is not reported, so it reads Unknown."),

  def("team-cloud", "Team cloud", "integrations", "Teammates, approval roles and pooled provider quotas.",
    () => import("../components/cloud-hud/TeamCloudCollaborationPanel")
      .then(({ TeamCloudCollaborationPanel }) => ({
        default: () => <LiveFeed source="Team roster" load={loadTeam}
          render={(team, _reload, revision) => team && <TeamCloudCollaborationPanel key={revision} {...team} storage={null}
            onHostInviteTeammate={inviteTeammate} onHostUpdateRole={updateRole} />} />,
      })),
    "Invites are recorded on this host. Share the invitation separately."),
  def("xreal-hud", "Xreal glasses HUD", "devices", "Lens transparency, aspect and safe-area presets for the glasses HUD.",
    () => import("../components/cloud-hud/XrealGlassesHudPanel")
      .then(({ XrealGlassesHudPanel }) => ({
        default: () => <LiveFeed source="Glasses telemetry" load={loadHud} pollMs={10000}
          render={hud => <XrealGlassesHudPanel telemetry={hud ?? undefined} />} />,
      })),
    "Presets are stored on this device. Missing readings appear as Unknown."),
];

/// Panels that are intentionally not separate entries, with the reason. Asserted by the reachability test.
export const WORKBENCH_CONSOLIDATED: readonly { component: string; reachableVia: string; reason: string }[] = [
  {
    component: "ByokByoSubPanel",
    reachableVia: "commercial-ops",
    reason: "CommercialOpsPanel already renders it. A second entry would show the same BYOK and BYO-Sub controls twice.",
  },
];

/// Renders the selected registry entry. The workbench mounts panels only through this host.
export function WorkbenchPanelHost({ panel, itemId }: { panel: WorkbenchPanelDef } & WorkbenchPanelProps) {
  const Selected = panel.Component;
  return <Selected itemId={itemId} />;
}

export function findWorkbenchPanel(id: string): WorkbenchPanelDef | undefined {
  return WORKBENCH_PANELS.find((panel) => panel.id === id);
}
