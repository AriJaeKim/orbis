import tsParser from "@typescript-eslint/parser";

const message =
  "Avoid useEffect. Derive values during render, handle events in handlers, or use a custom hook or store subscription. " +
  "For external synchronization, explain why with // eslint-disable-next-line no-restricted-syntax -- <reason>.";

const effectCalls = [
  { selector: 'CallExpression[callee.name="useEffect"]', message },
  { selector: 'CallExpression[callee.property.name="useEffect"]', message },
];

// Keep this list file-specific. Remove each entry when its last effect is gone.
const legacyEffectFiles = [
  "src/App.tsx",
  "src/LicenseDiagnosticsPanel.tsx",
  "src/ModeSwitcher.tsx",
  "src/OnboardingModal.tsx",
  "src/ThreadActionScope.tsx",
  "src/UpdatesPanel.tsx",
  "src/components/CommandPalette.tsx",
  "src/components/FleetMeshSharingCard.tsx",
  "src/components/MasterDetailPane.tsx",
  "src/components/SubagentInspectorDrawer.tsx",
  "src/components/add-provider/AddProviderModal.tsx",
  "src/components/agent-brain/AgentBrainPanel.tsx",
  "src/components/approval-inbox/ApprovalInboxPanel.tsx",
  "src/components/auto-task-routing/AutoTaskRoutingSettings.tsx",
  "src/components/burn-mode-models/BurnModeModelsCard.tsx",
  "src/components/cloud-hud/TeamCloudCollaborationPanel.tsx",
  "src/components/cloud-hud/XrealGlassesHudPanel.tsx",
  "src/components/colab-controls/ColabControlsCard.tsx",
  "src/components/commercial-ops/ByokByoSubPanel.tsx",
  "src/components/connectors/ConnectorsPanel.tsx",
  "src/components/dashboard-grid/DraggableDashboardGrid.tsx",
  "src/components/dynamic-rag/DynamicRagSettingsCard.tsx",
  "src/components/layout-canvas/DesktopLayoutCanvas.tsx",
  "src/components/live-chat/LiveChatComposerPanel.tsx",
  "src/components/live-chat/useLiveChatComposer.ts",
  "src/components/miro-flowchart/MiroFlowchartCanvas.tsx",
  "src/components/onboarding/CohortFeedbackModal.tsx",
  "src/components/onboarding/ProviderConnectCard.tsx",
  "src/components/operator-controls/ContextWindowPanel.tsx",
  "src/components/operator-controls/HardwareResourceGatesPanel.tsx",
  "src/components/operator-controls/ProSafetyHooksPanel.tsx",
  "src/components/orbis-flowchart/OrbisFlowchartView.tsx",
  "src/components/orbit/OrbitAndFleetGuideModal.tsx",
  "src/components/orbit/OrbitConstellationPanel.tsx",
  "src/components/orchestrator-page/CopyEntryButton.tsx",
  "src/components/orchestrator-page/OrchestratorPage.tsx",
  "src/components/pro-power/ProPowerPanel.tsx",
  "src/components/project-create/NewProjectModal.tsx",
  "src/components/project-visualizer/ProjectVisualizerPanel.tsx",
  "src/components/provider-connect/ProviderConnectPanel.tsx",
  "src/components/provider-pacing/ProviderPacingAndInstallPanel.tsx",
  "src/components/rag-trace/RagTraceCard.tsx",
  "src/components/rule-builder/RuleBuilderPanel.tsx",
  "src/components/scheduled-tasks/ScheduleForm.tsx",
  "src/components/scheduled-tasks/ScheduledTasksPanel.tsx",
  "src/components/tailscale-qr/TailscalePairingCard.tsx",
  "src/components/tailscale-qr/TailscaleQrCard.tsx",
  "src/components/theme-studio/CompanionWidget.tsx",
  "src/components/theme-studio/ThemeStudioPanel.tsx",
  "src/components/timeline/AgentWorkSwimlanes.tsx",
  "src/components/timeline/MaximizeUsageControl.tsx",
  "src/components/visualizer/MultiVisualizerDeck.tsx",
  "src/components/visualizer/VisualizerPanel.tsx",
];

export default [
  {
    files: ["src/**/*.{js,jsx,mjs,cjs,ts,tsx,mts,cts}"],
    languageOptions: { parser: tsParser },
    rules: { "no-restricted-syntax": ["error", ...effectCalls] },
  },
  {
    files: legacyEffectFiles,
    // A severity-only override preserves both selectors and their guidance.
    rules: { "no-restricted-syntax": "warn" },
  },
];
