import { useState, type ComponentType, type ReactNode } from "react";
import { lazyPanel } from "../lazyPanels";
import { LiveFeed } from "./LiveFeed";
import {
  loadBacklog, loadContextPolicy, loadHardware, loadPacing, loadProviderAuth, loadRagFeed,
  loadRefill, loadRouting, type Setting,
} from "./panelFeeds";

// These panels commit their drafts synchronously. Hide optimistic confirmations until the daemon replies.
function Editor<T>({ setting, render }: {
  setting: Setting<T>;
  render: (value: T, save: (next: T) => void) => ReactNode;
}) {
  const [current, setCurrent] = useState(setting);
  const [state, setState] = useState<"ready" | "saving" | "error">("ready");
  function save(next: T) {
    setState("saving");
    current.save(next).then(
      confirmed => { setCurrent(confirmed); setState("ready"); },
      () => setState("error"),
    );
  }
  if (state === "saving") return <p role="status">Saving settings…</p>;
  if (state === "error") return <p role="alert">Could not confirm all changes. Refresh to check saved settings.</p>;
  return <>{current.note && <p className="muted">{current.note}</p>}{render(current.value, save)}</>;
}

export type WorkbenchGroupId = "operator" | "agents" | "providers" | "knowledge" | "visual" | "cloud";

export const WORKBENCH_GROUPS: readonly { id: WorkbenchGroupId; label: string }[] = [
  { id: "operator", label: "Operator controls" },
  { id: "agents", label: "Agents and chat" },
  { id: "providers", label: "Providers and commercial" },
  { id: "knowledge", label: "Knowledge" },
  { id: "visual", label: "Visualizers" },
  { id: "cloud", label: "Cloud and glasses" },
];

export interface WorkbenchPanelDef {
  id: string;
  label: string;
  group: WorkbenchGroupId;
  /// One line shown above the panel so the user knows what it is for.
  summary: string;
  /// Honest caveat shown above the panel when it renders simulated or draft-only content.
  notice?: string;
  Component: ComponentType;
  preload: () => void;
}

const NO_ITEMS: readonly never[] = [];
const DRAFT_ONLY = "No host is connected to this panel, so changes stay as a local draft until a host confirms them.";

function def(
  id: string,
  label: string,
  group: WorkbenchGroupId,
  summary: string,
  load: () => Promise<{ default: ComponentType }>,
  notice?: string,
): WorkbenchPanelDef {
  const { Panel, preload } = lazyPanel(load);
  return { id, label, group, summary, notice, Component: Panel, preload };
}

export const WORKBENCH_PANELS: readonly WorkbenchPanelDef[] = [
  def("context-window", "Context window", "operator", "Context budget and compaction thresholds.",
    () => import("../components/operator-controls/ContextWindowPanel")
      .then(({ ContextWindowPanel }) => ({
        default: () => <LiveFeed source="Context policy" load={loadContextPolicy}
          render={setting => setting
            ? <Editor setting={setting} render={(config, save) =>
              <ContextWindowPanel initialConfig={config} effectiveConfig={config} storage={null} onChange={save} />} />
            : <fieldset disabled><ContextWindowPanel storage={null} /></fieldset>} />,
      }))),
  def("hardware-gates", "Hardware gates", "operator", "Disk, concurrency, PR and Tailscale settings.",
    () => import("../components/operator-controls/HardwareResourceGatesPanel")
      .then(({ HardwareResourceGatesPanel }) => ({
        default: () => <LiveFeed source="Hardware gates" load={loadHardware}
          render={setting => setting && <Editor setting={setting} render={(config, save) =>
            <HardwareResourceGatesPanel initialConfig={config} storage={null} onChange={save}
              effectiveConfig={config.tailscaleHosts.length ? undefined : config} />} />} />,
      })),
    "Disk, parallel runs, PR caps and Tailscale save immediately. The daemon cannot save RAM, CPU or core overrides."),
  def("pro-safety-hooks", "Safety hooks", "operator", "Pre-tool safety hooks and the master disable switch.",
    () => import("../components/operator-controls/ProSafetyHooksPanel")
      .then(({ ProSafetyHooksPanel }) => ({ default: () => <ProSafetyHooksPanel /> })), DRAFT_ONLY),
  def("pretool-settings", "Pre-tool rules", "operator", "Rules evaluated before an agent tool call runs.",
    () => import("../components/pretool-settings/PreToolSettingsPanel")
      .then(({ PreToolSettingsPanel }) => ({ default: () => <PreToolSettingsPanel /> })), DRAFT_ONLY),
  def("rule-builder", "Rule builder", "operator", "Draft safety rules, hooks and skills with a read-only guard preview.",
    () => import("../components/rule-builder/RuleBuilderPanel")
      .then(({ RuleBuilderPanel }) => ({ default: () => <RuleBuilderPanel /> })),
    "Guard preview is unavailable until a host evaluator is connected. Nothing is saved from here."),
  def("refill-hook", "Refill hook", "operator", "Keep a minimum number of agent streams active.",
    () => import("../components/refill-hook/RefillHookPanel")
      .then(({ RefillHookPanel }) => ({
        default: () => <LiveFeed source="Refill settings" load={loadRefill}
          render={setting => setting && <Editor setting={setting} render={(config, save) =>
            <RefillHookPanel initialConfig={config} onApply={save} />} />} />,
      })),
    "The daemon accepts the refill switch and minimum streams. Leave the maximum and RAM ceiling unchanged."),
  def("pro-routing", "Routing and limits", "operator", "Fleet limits, routing rules and a local dry-run.",
    () => import("../components/pro-routing/ProRoutingPanel")
      .then(({ ProRoutingPanel }) => ({
        default: () => <LiveFeed source="Routing rules" load={loadRouting}
          render={setting => setting ? <Editor setting={setting} render={(config, save) =>
            <ProRoutingPanel initialConfig={config} onApply={save} />} /> : <ProRoutingPanel />} />,
      })),
    "Use comma-separated keywords and a daemon model or auto. Fallback chains, offload, queue depth and hourly limits are unsupported."),
  def("pro-power", "Pro power", "operator", "Storage sweeper, token efficiency, quiet hours, air-gap and rollback.",
    () => import("../components/pro-power/ProPowerPanel")
      .then(({ ProPowerPanel }) => ({ default: () => <ProPowerPanel /> })),
    "Telemetry and rollback snapshot on this panel are simulated sample values, not live host data. Host actions are unavailable."),
  def("approval-inbox", "Approval inbox", "operator", "Pending tool and merge approvals awaiting a human decision.",
    () => import("../components/approval-inbox/ApprovalInboxPanel")
      .then(({ ApprovalInboxPanel }) => ({ default: () => <ApprovalInboxPanel requests={null} /> })),
    "No approval feed is connected, so the inbox reports unavailable and offers no actions."),

  def("agent-brain", "Agent brain", "agents", "Agent rules, skills and MCP server drafts.",
    () => import("../components/agent-brain/AgentBrainPanel")
      .then(({ AgentBrainPanel }) => ({ default: () => <AgentBrainPanel /> })),
    "Applying is disabled until a host apply handler is connected."),
  def("live-chat", "Chat composer", "agents", "Draft a prompt with attachments, voice and context controls.",
    () => import("../components/live-chat/LiveChatComposerPanel")
      .then(({ LiveChatComposerPanel }) => ({ default: () => <LiveChatComposerPanel threadId="workbench-draft" /> })),
    "Sending is unavailable here. Use the Prompter to send to an agent."),
  def("queue-bookmarks", "Queue and bookmarks", "agents", "Queued work and bookmarked verdicts by track.",
    () => import("../QueueBookmarksPanel")
      .then(({ QueueBookmarksPanel }) => ({
        default: () => <LiveFeed source="Work queue" load={loadBacklog}
          render={(items) => (items === null
            ? <p className="muted" role="status" data-testid="queue-feed-unavailable">Work queue unavailable until the daemon backlog responds.</p>
            : <QueueBookmarksPanel queueItems={items} bookmarks={NO_ITEMS} />)} />,
      })),
    "The queue is read from the daemon backlog. No bookmark feed exists yet, so bookmarks stay empty."),
  def("connectors", "Connectors", "agents", "Outbound connector configuration with secret-free apply.",
    () => import("../components/connectors/ConnectorsPanel")
      .then(({ ConnectorsPanel }) => ({ default: () => <ConnectorsPanel /> })), DRAFT_ONLY),

  def("provider-connect", "Connect providers", "providers", "Quick connect and per-provider granularity for CLI sign-in.",
    () => import("../components/provider-connect/ProviderConnectPanel")
      .then(({ ProviderConnectPanel }) => ({
        default: () => <LiveFeed source="Provider sign-in status" load={loadProviderAuth}
          render={(feed) => <ProviderConnectPanel observations={feed?.observations} nowMs={feed?.checkedAtMs} />} />,
      })),
    "Connection status is read from the daemon provider auth check. Sign-in still runs in each provider CLI."),
  def("provider-pacing", "Pacing and install", "providers", "Per-provider pacing and install commands.",
    () => import("../components/provider-pacing/ProviderPacingAndInstallPanel")
      .then(({ ProviderPacingAndInstallPanel }) => ({
        default: () => <LiveFeed source="Provider pacing" load={loadPacing}
          render={setting => setting && <Editor setting={setting} render={(config, save) =>
            <ProviderPacingAndInstallPanel value={config} onApply={save} />} />} />,
      }))),
  def("commercial-ops", "Commercial ops", "providers", "Layer-3 metering, health probe, support bundle, BYOK and BYO-Sub settings.",
    () => import("../components/commercial-ops/CommercialOpsPanel")
      .then(({ CommercialOpsPanel }) => ({ default: () => <CommercialOpsPanel /> })),
    "Keys are never shown or stored here. Keychain, connection tests and apply need a host."),

  def("rag-directory", "RAG directory", "knowledge", "Indexed documents grouped by folder.",
    () => import("../components/rag-directory/RagDirectoryPanel")
      .then(({ RagDirectoryPanel }) => ({
        default: () => <LiveFeed source="RAG index" load={loadRagFeed}
          render={(feed) => <RagDirectoryPanel documents={feed?.documents ?? null} summary={feed?.summary} />} />,
      })),
    "Documents are read from the daemon RAG index. Very large indexes are truncated by the daemon."),
  def("rag-visualizer", "RAG visualizer", "knowledge", "Retrieval pipeline stages for the last query.",
    () => import("../components/rag-visualizer/RagVisualizerPanel")
      .then(({ RagVisualizerPanel }) => ({
        default: () => <LiveFeed source="RAG index" load={loadRagFeed}
          render={(feed) => <RagVisualizerPanel snapshot={feed?.snapshot ?? null} />} />,
      })),
    "Index size and backend are read from the daemon. Query latency and hit rate are not reported, so they read Unknown."),

  def("visualizer", "Visualizer", "visual", "Interactive graph of the fleet with a live spectrum.",
    () => import("../components/visualizer/VisualizerPanel")
      .then(({ VisualizerPanel }) => ({ default: () => <VisualizerPanel /> })),
    "No fleet seed or telemetry is connected, so the graph is empty."),
  def("project-visualizer", "Project orbit", "visual", "3D orbit of one project's threads and queue.",
    () => import("../components/project-visualizer/ProjectVisualizerPanel")
      .then(({ ProjectVisualizerPanel }) => ({ default: () => <ProjectVisualizerPanel project={null} /> })),
    "No project is selected, so only the orchestrator core is drawn."),
  def("orbit-constellation", "Constellation", "visual", "Routes between orchestrators and providers. The Orbit view shows the live fleet graph.",
    () => import("../components/orbit/OrbitConstellationPanel")
      .then(({ OrbitConstellationPanel }) => ({ default: () => <OrbitConstellationPanel /> })),
    "No nodes or routes are connected, so the constellation is empty."),

  def("team-cloud", "Team cloud", "cloud", "Teammates, approval roles and pooled provider quotas.",
    () => import("../components/cloud-hud/TeamCloudCollaborationPanel")
      .then(({ TeamCloudCollaborationPanel }) => ({ default: () => <TeamCloudCollaborationPanel /> })),
    "Invites and role changes need an authenticated host and are unavailable here."),
  def("xreal-hud", "Xreal glasses HUD", "cloud", "Lens transparency, aspect and safe-area presets for the glasses HUD.",
    () => import("../components/cloud-hud/XrealGlassesHudPanel")
      .then(({ XrealGlassesHudPanel }) => ({ default: () => <XrealGlassesHudPanel /> })),
    "The preview strip reads Unknown until a host reports telemetry. Presets are stored on this device."),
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
export function WorkbenchPanelHost({ panel }: { panel: WorkbenchPanelDef }) {
  const Selected = panel.Component;
  return <Selected />;
}

export function findWorkbenchPanel(id: string): WorkbenchPanelDef | undefined {
  return WORKBENCH_PANELS.find((panel) => panel.id === id);
}
