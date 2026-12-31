// Consolidated Fleet & Settings view: groups everyday settings (Appearance, Routing & Knowledge,
// Devices & Mesh) ahead of clearly separated Advanced/Developer controls (Delegation Policy JSON,
// Updates & Rollback) with keyboard-accessible section navigation.
import { Suspense, useState, type ReactNode } from "react";
import { CollapsibleCard } from "../CollapsibleCard";
import { AutoTaskRoutingSettings } from "../components/auto-task-routing/AutoTaskRoutingSettings";
import { DelegationPolicy } from "../components/DaemonControls";
import { DYNAMIC_RAG_CARD_ID, DynamicRagSettingsCard } from "../components/dynamic-rag";
import { FleetThreads } from "../components/FleetThreads";
import { FleetMeshSharingCard } from "../components/FleetMeshSharingCard";
import { InterfaceStylePicker } from "../components/glass-theme/InterfaceStylePicker";
import { PEER_CONFIG_SYNC_CARD_ID, PeerConfigSyncCard } from "../components/PeerConfigSyncCard";
import { PEER_SETUP_CARD_ID, PeerSetupSettingsCard } from "../components/peer-onboarding/SetUpComputerCard";
import { TAILSCALE_PAIRING_CARD_ID, TailscalePairingCard } from "../components/tailscale-qr";
import type { ThemeStudioState } from "../components/theme-studio/themeStudioState";
import { ThemeStudioPanel, UpdatesPanel } from "../lazyPanels";
import { loadRagPolicy } from "../panelWorkbench/panelFeeds";
import {
  SettingsAdvancedSection,
  SettingsGroup,
  SettingsHeader,
  SettingsPage,
  SettingsSectionNav,
  type SettingsSectionItem,
} from "../SettingsPrimitives";
import type { ProOperatorEnvelope } from "../shellState";

export type FleetSettingsSectionId = "all" | "appearance" | "routing" | "fleet" | "updates";

export const FLEET_SETTINGS_SECTIONS: readonly SettingsSectionItem<FleetSettingsSectionId>[] = [
  { id: "all", label: "All" },
  { id: "appearance", label: "Appearance" },
  { id: "routing", label: "Routing & Knowledge" },
  { id: "fleet", label: "Devices & Mesh" },
  { id: "updates", label: "Updates & Rollback", advanced: true },
];

export interface FleetSectionRequest {
  section: FleetSettingsSectionId;
  seq: number;
}

export interface FleetSettingsViewProps {
  envelope: ProOperatorEnvelope;
  minimized: Record<string, boolean>;
  onToggleMinimize: (id: string) => void;
  themeState: ThemeStudioState;
  onThemeChange: (next: ThemeStudioState) => void;
  modeLabel: string;
  onOpenOnboarding: () => void;
  fleetEnvelopeCard: ReactNode;
  initialSection?: FleetSettingsSectionId;
  /// External section request; incrementing `seq` switches sections without remounting the view.
  requestedSection?: FleetSectionRequest;
}

export function FleetSettingsView(props: FleetSettingsViewProps) {
  const {
    envelope,
    minimized,
    onToggleMinimize,
    themeState,
    onThemeChange,
    modeLabel,
    onOpenOnboarding,
    fleetEnvelopeCard,
    initialSection = "all",
    requestedSection,
  } = props;
  const [section, setSection] = useState<FleetSettingsSectionId>(
    () => (requestedSection && requestedSection.seq > 0 ? requestedSection.section : initialSection),
  );
  const [appliedSectionSeq, setAppliedSectionSeq] = useState<number>(requestedSection?.seq ?? 0);
  if (requestedSection && requestedSection.seq > 0 && requestedSection.seq !== appliedSectionSeq) {
    setAppliedSectionSeq(requestedSection.seq);
    setSection(requestedSection.section);
  }
  const show = (id: Exclude<FleetSettingsSectionId, "all">) => section === "all" || section === id;

  return (
    <SettingsPage className="fw-fleet-settings">
      <SettingsHeader
        title="Fleet & Settings"
        description="Customize appearance, model routing, connected devices, and updates. Everyday controls come first; developer options stay tucked away."
        actions={
          <button type="button" className="btn" onClick={onOpenOnboarding}>
            Profile: {modeLabel}
          </button>
        }
      />

      <SettingsSectionNav
        sections={FLEET_SETTINGS_SECTIONS}
        active={section}
        onSelect={setSection}
        label="Fleet settings sections"
      />

      {show("appearance") && (
        <SettingsGroup
          id="appearance"
          title="Appearance"
          description="Theme, colors, and display density for Dark and Light modes."
          tier="everyday"
        >
          <InterfaceStylePicker />
          <CollapsibleCard
            id="fleet-theme-studio"
            title="Theme Studio & Appearance"
            summary={themeState.themeName}
            minimized={minimized["fleet-theme-studio"] ?? true}
            onToggleMinimize={onToggleMinimize}
          >
            <Suspense fallback={null}>
              <ThemeStudioPanel onThemeChange={onThemeChange} />
            </Suspense>
          </CollapsibleCard>
        </SettingsGroup>
      )}

      {show("routing") && (
        <SettingsGroup
          id="routing"
          title="Routing & Knowledge"
          description="Choose how tasks pick a model and which files or sources they can search."
          tier="everyday"
        >
          <DynamicRagSettingsCard
            feed={loadRagPolicy}
            minimized={Boolean(minimized[DYNAMIC_RAG_CARD_ID])}
            onToggleMinimize={onToggleMinimize}
          />
          <CollapsibleCard
            id="auto-task-routing"
            title="Auto-Mode Task Routing"
            minimized={minimized["auto-task-routing"] ?? true}
            onToggleMinimize={onToggleMinimize}
          >
            <AutoTaskRoutingSettings />
          </CollapsibleCard>
        </SettingsGroup>
      )}

      {show("fleet") && (
        <SettingsGroup
          id="fleet"
          title="Devices & Mesh"
          description="Pair your phone or other computers, manage shared tools, and review parallel work limits."
          tier="everyday"
        >
          <CollapsibleCard id="fleet-threads" title="Network activity"
            minimized={Boolean(minimized["fleet-threads"])} onToggleMinimize={onToggleMinimize}>
            {!minimized["fleet-threads"] && <FleetThreads />}
          </CollapsibleCard>
          <TailscalePairingCard
            configuredHosts={envelope.tailscaleHosts}
            minimized={Boolean(minimized[TAILSCALE_PAIRING_CARD_ID])}
            onToggleMinimize={onToggleMinimize}
          />
          <PeerSetupSettingsCard
            minimized={Boolean(minimized[PEER_SETUP_CARD_ID])}
            onToggleMinimize={onToggleMinimize}
          />
          <FleetMeshSharingCard
            minimized={Boolean(minimized["fleet-mesh-sharing"])}
            onToggleMinimize={onToggleMinimize}
          />
          <PeerConfigSyncCard
            minimized={Boolean(minimized[PEER_CONFIG_SYNC_CARD_ID])}
            onToggleMinimize={onToggleMinimize}
          />
          {fleetEnvelopeCard}
          <SettingsAdvancedSection
            id="fleet-delegation-policy"
            title="Delegation policy & node JSON"
            description="Fine-tune RAM, CPU, and heavy-job caps or edit raw node weights and peer JSON for multi-machine dispatch."
          >
            <DelegationPolicy />
          </SettingsAdvancedSection>
        </SettingsGroup>
      )}

      {show("updates") && (
        <SettingsGroup
          id="updates"
          title="Updates & Rollback"
          description="Check signed local release manifests, inspect rollback backups, and manage the daemon auto-updater."
          tier="advanced"
        >
          <Suspense fallback={null}>
            <UpdatesPanel embedded />
          </Suspense>
        </SettingsGroup>
      )}
    </SettingsPage>
  );
}
