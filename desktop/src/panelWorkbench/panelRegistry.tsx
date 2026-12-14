import type { ComponentType } from "react";
import { lazyPanel } from "../lazyPanels";

/// Registry of the feature panels the desktop shell reaches through the Panels view.
///
/// Every entry is lazy-loaded, so opening the shell does not pay for panels nobody opens. Entries mount their
/// panel with NO host callbacks and NO seed data on purpose: each panel then runs in its documented fail-closed
/// mode (local draft, "Unknown" or "unavailable") instead of pretending a host confirmed something. Wiring a
/// panel to a live daemon source is a per-panel change made here, in one place.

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
    () => import("../components/operator-controls/ContextWindowPanel").then((m) => ({ default: () => <m.ContextWindowPanel /> })), DRAFT_ONLY),
  def("hardware-gates", "Hardware gates", "operator", "RAM, disk and Tailscale host gates for automated work.",
    () => import("../components/operator-controls/HardwareResourceGatesPanel").then((m) => ({ default: () => <m.HardwareResourceGatesPanel /> })), DRAFT_ONLY),
  def("pro-safety-hooks", "Safety hooks", "operator", "Pre-tool safety hooks and the master disable switch.",
    () => import("../components/operator-controls/ProSafetyHooksPanel").then((m) => ({ default: () => <m.ProSafetyHooksPanel /> })), DRAFT_ONLY),
  def("pretool-settings", "Pre-tool rules", "operator", "Rules evaluated before an agent tool call runs.",
    () => import("../components/pretool-settings/PreToolSettingsPanel").then((m) => ({ default: () => <m.PreToolSettingsPanel /> })), DRAFT_ONLY),
  def("rule-builder", "Rule builder", "operator", "Draft safety rules, hooks and skills with a read-only guard preview.",
    () => import("../components/rule-builder/RuleBuilderPanel").then((m) => ({ default: () => <m.RuleBuilderPanel /> })),
    "Guard preview is unavailable until a host evaluator is connected. Nothing is saved from here."),
  def("refill-hook", "Refill hook", "operator", "Keeps a minimum number of agent streams active within a RAM ceiling.",
    () => import("../components/refill-hook/RefillHookPanel").then((m) => ({ default: () => <m.RefillHookPanel /> })), DRAFT_ONLY),
  def("pro-routing", "Routing and limits", "operator", "Fleet limits, routing rules and a dry-run of task routing.",
    () => import("../components/pro-routing/ProRoutingPanel").then((m) => ({ default: () => <m.ProRoutingPanel /> })), DRAFT_ONLY),
  def("pro-power", "Pro power", "operator", "Storage sweeper, token efficiency, quiet hours, air-gap and rollback.",
    () => import("../components/pro-power/ProPowerPanel").then((m) => ({ default: () => <m.ProPowerPanel /> })),
    "Telemetry and rollback snapshot on this panel are simulated sample values, not live host data. Host actions are unavailable."),
  def("approval-inbox", "Approval inbox", "operator", "Pending tool and merge approvals awaiting a human decision.",
    () => import("../components/approval-inbox/ApprovalInboxPanel").then((m) => ({ default: () => <m.ApprovalInboxPanel requests={null} /> })),
    "No approval feed is connected, so the inbox reports unavailable and offers no actions."),

  def("agent-brain", "Agent brain", "agents", "Agent rules, skills and MCP server drafts.",
    () => import("../components/agent-brain/AgentBrainPanel").then((m) => ({ default: () => <m.AgentBrainPanel /> })),
    "Applying is disabled until a host apply handler is connected."),
  def("live-chat", "Chat composer", "agents", "Draft a prompt with attachments, voice and context controls.",
    () => import("../components/live-chat/LiveChatComposerPanel").then((m) => ({ default: () => <m.LiveChatComposerPanel threadId="workbench-draft" /> })),
    "Sending is unavailable here. Use the Prompter to send to an agent."),
  def("queue-bookmarks", "Queue and bookmarks", "agents", "Queued work and bookmarked verdicts by track.",
    () => import("../QueueBookmarksPanel").then((m) => ({ default: () => <m.QueueBookmarksPanel queueItems={NO_ITEMS} bookmarks={NO_ITEMS} /> })),
    "No queue or bookmark feed is connected, so both lists are empty."),
  def("connectors", "Connectors", "agents", "Outbound connector configuration with secret-free apply.",
    () => import("../components/connectors/ConnectorsPanel").then((m) => ({ default: () => <m.ConnectorsPanel /> })), DRAFT_ONLY),

  def("provider-connect", "Connect providers", "providers", "Quick connect and per-provider granularity for CLI sign-in.",
    () => import("../components/provider-connect/ProviderConnectPanel").then((m) => ({ default: () => <m.ProviderConnectPanel /> })),
    "Connection status reads Unknown until a host reports an observation."),
  def("provider-pacing", "Pacing and install", "providers", "Per-provider pacing drafts and install commands.",
    () => import("../components/provider-pacing/ProviderPacingAndInstallPanel").then((m) => ({ default: () => <m.ProviderPacingAndInstallPanel /> })),
    "Pacing here is a local draft. Live pacing is set on the Timeline view."),
  def("commercial-ops", "Commercial ops", "providers", "Layer-3 metering, health probe, support bundle, BYOK and BYO-Sub settings.",
    () => import("../components/commercial-ops/CommercialOpsPanel").then((m) => ({ default: () => <m.CommercialOpsPanel /> })),
    "Keys are never shown or stored here. Keychain, connection tests and apply need a host."),

  def("rag-directory", "RAG directory", "knowledge", "Indexed documents grouped by folder.",
    () => import("../components/rag-directory/RagDirectoryPanel").then((m) => ({ default: () => <m.RagDirectoryPanel documents={null} /> })),
    "No RAG index is connected, so the directory reports unavailable."),
  def("rag-visualizer", "RAG visualizer", "knowledge", "Retrieval pipeline stages for the last query.",
    () => import("../components/rag-visualizer/RagVisualizerPanel").then((m) => ({ default: () => <m.RagVisualizerPanel snapshot={null} /> })),
    "No RAG server snapshot is connected."),

  def("visualizer", "Visualizer", "visual", "Interactive graph of the fleet with a live spectrum.",
    () => import("../components/visualizer/VisualizerPanel").then((m) => ({ default: () => <m.VisualizerPanel /> })),
    "No fleet seed or telemetry is connected, so the graph is empty."),
  def("project-visualizer", "Project orbit", "visual", "3D orbit of one project's threads and queue.",
    () => import("../components/project-visualizer/ProjectVisualizerPanel").then((m) => ({ default: () => <m.ProjectVisualizerPanel project={null} /> })),
    "No project is selected, so only the orchestrator core is drawn."),
  def("orbit-constellation", "Constellation", "visual", "Routes between orchestrators and providers. The Orbit view shows the live fleet graph.",
    () => import("../components/orbit/OrbitConstellationPanel").then((m) => ({ default: () => <m.OrbitConstellationPanel /> })),
    "No nodes or routes are connected, so the constellation is empty."),

  def("team-cloud", "Team cloud", "cloud", "Teammates, approval roles and pooled provider quotas.",
    () => import("../components/cloud-hud/TeamCloudCollaborationPanel").then((m) => ({ default: () => <m.TeamCloudCollaborationPanel /> })),
    "Invites and role changes need an authenticated host and are unavailable here."),
  def("xreal-hud", "Xreal glasses HUD", "cloud", "Lens transparency, aspect and safe-area presets for the glasses HUD.",
    () => import("../components/cloud-hud/XrealGlassesHudPanel").then((m) => ({ default: () => <m.XrealGlassesHudPanel /> })),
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

export function findWorkbenchPanel(id: string): WorkbenchPanelDef | undefined {
  return WORKBENCH_PANELS.find((panel) => panel.id === id);
}
