## Web UI Architecture

Search `web/index.html` and `web/partials/` by script ID or setting label.
`web/index.html` holds the page shell and script tags. Its `<!--#part partials/...-->` lines name the markup files, which the
daemon joins in place (`web_host_routes/web_ui/index_variants.rs`). Keep them and `web_ui/embedded_partials.rs` in step.
Large scripts and styles are bundles under `web/assets/bundles/`. A bundle either holds its code or lists `#part` files.
The daemon joins the parts in list order (`web_host_routes/web_ui/bundles.rs`). Parts are fragments that share one scope, so
they do not run alone. Keep the list and `web_ui/embedded_bundles.rs` in the same order.

Tab IDs (Settings opens from the header, Orbit from Fleet) · `home`, `chats`, `work`, `fleet`

### Dashboard assets in document order

- `assets/boot_requests.js`
- `assets/bundles/network.js`
- `assets/dom_helpers.js`
- `assets/connect_guide.js`
- `assets/bundles/visible-timers.js`
- `assets/bundles/press-hold.js`
- `assets/bundles/boot-appearance.js`
- `assets/bundles/scale-boot.js`
- `assets/state_classes.js`
- `assets/bundles/provider-help.js`
- `assets/bundles/chat-context.js`
- `assets/peer_nodes.js`
- `assets/project_pools.js`
- `assets/bundles/add-provider-mode.js`
- `assets/bundles/overview-panels.js`
- `assets/pace_goal.js`
- `assets/generated/pacing-modes.js`
- `assets/ai_routing.js`
- `assets/backlog_panel.js`
- `assets/oss_onboarding.js`
- `assets/peer_failover.js`
- `assets/connect_onboarding.js`
- `assets/runtime_approvals.js`
- `assets/pairing_approval.js`
- `assets/onboarding_cards.js`
- `assets/auth_init_card.js`
- `assets/chat_execution.js`
- `assets/chat_viewport.js`
- `assets/thread_transcript.js`
- `assets/t3_sent_badges.js`
- `assets/subthreads_tray.js`
- `assets/thread_pages.js`
- `assets/event_stream_cursor.js`
- `assets/multitab_sse_mux.js`
- `assets/delegate_events.js`
- `assets/schedule-compute.js`
- `assets/dispatch_preview.js`
- `assets/schedule-run.js`
- `assets/schedule-state.js`
- `assets/thread_documents.js`
- `assets/thread_media.js`
- `assets/rich_text_markdown.js`
- `assets/model_catalog_panel.js`
- `assets/operator_panel.js`
- `assets/bundles/fleet-threads.js`
- `assets/model_drift_panel.js`
- `assets/pr_watch_panel.js`
- `assets/prompt_budget_panel.js`
- `assets/automation_blueprints.js`
- `assets/schedule_incidents.js`
- `assets/memory_pressure_banner.js`
- `assets/x_watch_panel.js`
- `assets/restart_panel.js`
- `assets/gpu_memory.js`
- `assets/write_scan_panel.js`
- `assets/pack_provenance.js`
- `assets/turn_events_panel.js`
- `assets/context_lifecycle_panel.js`
- `assets/host_labels.js`
- `assets/thread_main_model.js`
- `assets/thread_mailbox_panel.js`
- `assets/review_process_ui.js`
- `assets/mcp_servers_panel.js`
- `assets/bundles/dashboard.js`
- `assets/bundles/w4-controls-suite.js`
- `assets/bundles/token-econ-charts.js`
- `assets/bundles/ux-w2.js`
- `assets/bundles/ux5.js`
- `assets/fleet_graph.js`
- `assets/fleet_visualizer.js`
- `assets/bundles/ux-w4.js`
- `assets/bundles/rag-visual.js`
- `assets/bundles/w5.js`
- `assets/notify_bubble_prefs.js`
- `assets/project_memory_panel.js`
- `assets/project_orchestrator.js`
- `assets/bundles/projects-overhaul.js`
- `assets/bundles/ux-polish-wave.js`
- `assets/bundles/sub-thread-status.js`
- `assets/bundles/thread-inspector.js`
- `assets/bundles/import-export.js`
- `assets/bundles/scale-controls.js`
- `assets/bundles/control-tip.js`
- `assets/model_sheet_catalog.js`
- `assets/model_sheet_gestures.js`
- `assets/model_sheet.js`
- `assets/bundles/viz-guide-and-pm-flow.js`
- `assets/pinned_blocks.js`
- `assets/bundles/main-chat-t3-drawers.js`
- `assets/clarify_flow.js`
- `assets/project_overview.js`
- `assets/project_create.js`
- `assets/default_overview.js`
- `assets/orbis_ux_fixes.js`
- `assets/safe_attach_menu.js`
- `assets/bundles/mode-tailored-composer.js`
- `assets/bundles/t3-markdown-renderer.js`
- `assets/bundles/steer-queue.js`
- `assets/bundles/main-console-route.js`
- `assets/bundles/side-chat.js`
- `assets/bundles/fleet-mesh.js`
- `assets/bundles/console-polish.js`
- `assets/bundles/composer-extras.js`
- `assets/collapsible_bottom_nav.js`
- `assets/webview_quick_wins.js`
- `assets/slash_score.js`
- `assets/command_palette.js`
- `assets/orch_thinking_pipeline.js`
- `assets/bundles/server-origins.js`
- `assets/bundles/wave-de-controls.js`
- `assets/bundles/wave-abc-logo.js`
- `assets/bundles/custom-config.js`
- `assets/bundles/auto-mode-pr4-ui.js`
- `assets/bundles/ui-polish-pass2.js`
- `assets/bundles/pass3-orbit-timeline.js`
- `assets/bundles/pass4-phone-polish.js`
- `assets/bundles/final-boot-reveal.js`
- `assets/tools_mic_attach.js`
- `assets/bundles/message-bubbles.js`
- `assets/bundles/pq-tls-settings.js`
- `assets/bundles/phone-settings.js`
- `assets/bundles/desktop-drawers-resizer.js`
- `assets/bundles/polish-batch.js`
- `assets/header_and_gestures_polish.js`
- `assets/bundles/four-item-micropass.js`
- `assets/bundles/kpi-compact-observer.js`
- `assets/eight_item_polish.js`
- `assets/settings_sections.js`
- `assets/bundles/studio-wallpaper-controls.js`
- `assets/bundles/live-wallpaper.js`
- `assets/bundles/auto-reload-watcher.js`
- `assets/t3_visuals_and_secrets.js`
- `assets/bundles/orch-reply-disclosure.js`
- `assets/bundles/user-core-editor.js`
- `assets/bundles/environment-profiles.js`
- `assets/bundles/settings-search.js`
- `assets/bundles/parallel-lanes.js`
- `assets/monitor_visibility_gate.js`
- `assets/delivery_panel.js`
- `assets/ops_panels.js`
- `assets/safety_hooks_panel.js`
- `assets/estop_banner.js`
- `assets/trace_inspector.js`
- `assets/chats_delegate_recovery.js`
- `assets/settings_persistence_bridge.js`
- `assets/hooks_loops_controller.js`
- `assets/runtime_badges.js`
- `assets/agent_rules_editor.js`
- `assets/safety_guardrails_panel.js`
- `assets/t3_text_threads.js`
- `assets/ui_theme_sync.js`
- `assets/remote_access_status.js`

### Named scripts

| Script ID | Direct window assignments |
| --- | --- |
| fwNetwork | `__fwSessionAutoRefreshInstalled` |
| fwVisibleTimers | — |
| fwPressHold | `__fwCreatePressHold` |
| fwScaleBoot | — |
| providerHelpScript | — |
| chatContextScript | — |
| paceGoalScript | — |
| fwPacingModesScript | — |
| fwAiRoutingScript | `__fwAiRoutingNotify` |
| fwReviewProcessScript | — |
| fwMcpServersScript | — |
| fwW4ControlsSuite | — |
| fwTokenEconChartsScript | — |
| fwUxW2Script | `__fwResetSection`, `__fwResetSectionKeys` |
| fwUx5Script | — |
| fwUxW3Script | — |
| fwUxW4Script | `__fwRefreshScheduleModels`, `__fwRunNativeSchedule`, `__fwW4` |
| fwRagVisualScript | `__fwLastLiveRag` |
| fwW5Script | `__fw5PulseOn` |
| fwNotifyBubblePrefs | — |
| fwProjectsOverhaulScript | `__fwHasOpenOverlay`, `__fwPullToRefreshInstalled` |
| fwUxPolishWaveScript | `__fwCreateSandboxedVisualCardEl`, `__fwExtractVisualSpec`, `__fwIsSafeMediaUrl`, `__fwIsValidThreadLinkId`, `__fwMediaImageSource`, `__fwSyncGuideDismissState` |
| fwSubThreadStatus | — |
| fwThreadInspectorScript | `__fwAdhocFetchEpoch`, `__fwAllAdhocThreads`, `__fwAllDelegates`, `__fwColabRuntime`, `__fwFetchSubs`, `__fwHandleMenuBack`, `__fwLastCoachLoop`, `__fwOpenSubagentInspector`, `__fwOrchSubagents`, `__fwProviderCardHold`, `__fwRefreshOrchSubagentStrip`, `__fwSetOrchThreadsMinimized` |
| fwImportExportScript | — |
| fwScaleControls | — |
| fwModelSheetScript | `__fwExplicitComposerTarget`, `__fwRefreshModelSheet` |
| fwVizGuideAndPmFlowScript | — |
| fwPinnedBlocksScript | — |
| fwMainChatT3DrawersScript | `__fwLoadRightFiles`, `__fwLoadRightGit` |
| fwClarifyFlowScript | — |
| fwProjectCreateScript | `__fwPromptRouting` |
| fwDefaultOverviewSpecScript | — |
| fwOrbisUxFixesScript | — |
| fwSafeAttachMenuScript | — |
| fwModeTailoredComposerScript | — |
| fwT3MarkdownRendererScript | — |
| fwSteerQueueScript | `__fwSteerQueue`, `__fwSteerQueueMode`, `__fwSteerQueuePref` |
| mainConsoleRouteScript | `__fwMainConsoleRoute` |
| sideChatScript | `__fwSideChat` |
| fwFleetMeshScript | — |
| fwWebviewQuickWinsScript | `__fwLayerOccluded`, `__fwRenderDrawerButton`, `__fwSetDesktopSidebarCollapsed`, `__fwToggleLeftSidebar` |
| fwOrchThinkingPipelineScript | `__fwRefreshOrchPipeline`, `__fwSyncFloatingAgentPill` |
| fwServerOrigins | — |
| fwWaveDEControlsScript | — |
| fwWaveABCLogoScript | `__fwRefreshVectorCatalog` |
| fwCustomConfigScript | `__fwOpenCustomConfigModal`, `__fwRenderCustomConfigs` |
| fwAutoModePr4UiScript | `__fwAutoModePr4Wired`, `__fwRenderAdhocChips` |
| fwUiPolishPass2Script | `__fwUiPolishPass2Wired` |
| fwPass3OrbitTimelineScript | `__fwFlushOfflinePrompts`, `__fwIsConnectionOffline`, `__fwPass3OrbitTimelineWired`, `__fwPendingOfflinePrompts`, `__fwQueueOfflinePrompt`, `__fwTailscaleOffline` |
| fwPass4PhonePolishScript | — |
| fwFinalBootRevealScript | — |
| fwToolsMicAttach20261210Script | `__fwSaveBacklogOn` |
| fwMessageBubbles | `__fwMessageBubblePoll` |
| pqTlsSettings | — |
| fwPhoneSettings20261210 | — |
| fwDesktopDrawersResizerScript | `__fwResetDrawerWidths` |
| fwPolishBatch10Items20261210Script | `__fwSyncScrollBottomBtn` |
| fwHeaderAndGesturesPolish20261210Script | — |
| fwFourItemMicropass20261210Script | — |
| fwOrbisKpiCompactObserver20261210 | — |
| fwEightItemPolish20261210Script | `__fwSyncCompactChatsBubble` |
| fwSettingsSectionsScript | — |
| studioWallpaperControls | — |
| fwLiveWallpaper20261210Script | — |
| fwAutoReloadWatcher | — |
| fwT3VisualsAndSecretsScript | `__fwCancelSecretPrompt`, `__fwGetPendingSecrets`, `__fwOpenSecretModal`, `__fwPollPendingSecrets` |
| orchReplyDisclosure | — |
| userCoreEditor | — |
| environmentProfiles | — |
| fwSettingsSearchScript | — |
| fwParallelLanesScript | — |
| fwAgentRulesEditorScript | — |
| fwRemoteAccessStatusScript | — |

### Scripts loaded on demand

`assets/bundles/tour.js`, `assets/bundles/orbis-trace-orbit.js` · each is a `rel="lazy-script"` link that `window.fwLoadScript(id)` runs once.

Dynamic ES module imports: `assets/html_preview_card.js`, `assets/token_efficiency.js`.

### Settings groups

Settings groups in document order.

| Label |
| --- |
| Peer Nodes |
| Multi-Project Elastic Pools |
| OSS reuse |
| Experience Presets |
| Reply defaults |
| Subscription Optimization |
| App & Connection |
| Restart Daemon |
| Login & Remote Access |
| Overview Blocks |
| File Visibility & Access |
| Quick Jump & Live Commands |
| Phone Settings |
| Interface Style |
| Theme Presets |
| Font Size |
| Menu Size |
| Backgrounds & Local Wallpaper |
| Opt-In Companion Widget |
| Built-in SVG Avatars (Zero External URLs) |
| Theme Studio |
| Vibe a Theme |
| Custom Color Pickers |
| Saved Themes |
| Live Background & Wallpaper |
| T3 Code |
| Providers & Models |
| Custom Harnesses |
| MCP Servers |
| Polymath Packs |
| FW Review Process |
| Main Console |
| Model Drift |
| PR Watch & CI Logs |
| Prompt Budget |
| Automation Blueprints |
| Schedule Incidents |
| Account Watch |
| Write Scan Waivers |
| Turn Events |
| Context Lifecycle & Clear/Restore |
| Thread Mailbox |
| Saved Model Preference |
| Universal Providers (+ Add Any Provider) |
| Overview Compute & Provider Cards |
| Provider & Compute Blocks |
| Orbis Display & Nodes |
| Orbis Ring Order |
| Auto Task Delegation |
| Improvement & 24/7 Autopilot Loops |
| RAG Engine Type |
| Customizability Prompt |
| Local Engine Core (Bundled or Custom Daemon) |
| Install / Connect Your Own Core |
| User Cores |
| Safety & Hooks |
| Hook Timers & Custom Scripts |
| Pro Operator Envelope |
| Live Subsystem JSON Inspector |
| Diagnostics & Reset |
| Guide & Help |
| License & Build |
| Model + Effort Routing |
| Connect a page to Orbis |
| Connected browsers and phones |
| Check this computer |
| Pick a project folder & start |
| Model catalog & runtime checks |
| Engine Limits & Refill |
| Pro Routing Rules |
| Quick Connect |
| Per-Provider Granularity |
| Import & Export |
| Reset Layout (Per Page) |
| Drawer Swipes |
| Auto Mode Policy & Routing Matrix |

### Global contracts

Direct assignments across all scripts, including anonymous blocks. Prefix each with `window.`.

- `__fw5PulseOn`
- `__fwActiveChatThreadId`
- `__fwActivePromptId`
- `__fwAdhocFetchEpoch`
- `__fwAdoptWorkingTurn`
- `__fwAiRoutingNotify`
- `__fwAllAdhocThreads`
- `__fwAllDelegates`
- `__fwAllThreads`
- `__fwApplyClearedThread`
- `__fwApplyDesignTheme`
- `__fwApplySuggestPromptsState`
- `__fwApplyTheme`
- `__fwAttachmentDraft`
- `__fwAttachmentsUploading`
- `__fwAutoModePr4Wired`
- `__fwBindColabControls`
- `__fwBootFailSafeTimer`
- `__fwBootPrefs`
- `__fwBootTab`
- `__fwBuildSandboxedSrcdoc`
- `__fwCancelSecretPrompt`
- `__fwCapturePollUiState`
- `__fwCloseLeftDrawer`
- `__fwCloseRightDrawer`
- `__fwColabActionBusy`
- `__fwColabClearLockAction`
- `__fwColabControlsInit`
- `__fwColabPacingAt`
- `__fwColabPacingCache`
- `__fwColabPacingFetching`
- `__fwColabRuntime`
- `__fwColabSelectedTier`
- `__fwColabStartAction`
- `__fwColabStatusAt`
- `__fwColabStatusFetching`
- `__fwColabStatusGen`
- `__fwColabStatusPromise`
- `__fwColabStopAction`
- `__fwColabTierUserPicked`
- `__fwColabWatchEveryMs`
- `__fwColabWatchMaxMs`
- `__fwColabWatchTimer`
- `__fwColabWatchToken`
- `__fwCompactThreadLabel`
- `__fwComposerIntent`
- `__fwComposerSnapshot`
- `__fwConnectDelegateEventStream`
- `__fwCreateChatEntry`
- `__fwCreatePressHold`
- `__fwCreateSandboxedVisualCardEl`
- `__fwCurrentT3`
- `__fwDelegateEventStream`
- `__fwDrawerScheduledSort`
- `__fwEngCopyDelegated`
- `__fwEnsureConversationThread`
- `__fwExplicitComposerTarget`
- `__fwExtractVisualSpec`
- `__fwFailedAttachmentRecoveries`
- `__fwFailedAttachmentRecoveryBound`
- `__fwFetchSubs`
- `__fwFinishBoot`
- `__fwFinishedThreads`
- `__fwFlushOfflinePrompts`
- `__fwFormatColabErr`
- `__fwGetPendingSecrets`
- `__fwGetSavedDefaultModel`
- `__fwHandleMenuBack`
- `__fwHandleNlModelRoute`
- `__fwHasComposerAttachments`
- `__fwHasOpenOverlay`
- `__fwHomeCockpitAux`
- `__fwHooksLoopsController`
- `__fwHydrateDefaultModel`
- `__fwIsConnectionOffline`
- `__fwIsSafeMediaUrl`
- `__fwIsSlowConnection`
- `__fwIsSuggestPromptsOn`
- `__fwIsValidThreadLinkId`
- `__fwLastCoachLoop`
- `__fwLastEstopEvent`
- `__fwLastLiveRag`
- `__fwLastOrchStatus`
- `__fwLastPromptText`
- `__fwLastUserInteractionMs`
- `__fwLayerOccluded`
- `__fwLivePollEpoch`
- `__fwLivePollEpochBound`
- `__fwLiveSnapshot`
- `__fwLoadChatThread`
- `__fwLoadRightFiles`
- `__fwLoadRightGit`
- `__fwMainConsoleRoute`
- `__fwMarkLiveHeartbeat`
- `__fwMediaImageSource`
- `__fwMessageBubblePoll`
- `__fwOnDelegateEvents`
- `__fwOpenCustomConfigModal`
- `__fwOpenLeftDrawer`
- `__fwOpenRequestsPayload`
- `__fwOpenRightDrawer`
- `__fwOpenSecretModal`
- `__fwOpenSidebarWorkersTab`
- `__fwOpenSubagentInspector`
- `__fwOrbit`
- `__fwOrbitLastTraceKind`
- `__fwOrbitTraceTs`
- `__fwOrchAddEntry`
- `__fwOrchDispatchPrompt`
- `__fwOrchIsPreparingHere`
- `__fwOrchIsRunning`
- `__fwOrchIsRunningHere`
- `__fwOrchPromptActive`
- `__fwOrchRunningThreadId`
- `__fwOrchSteer`
- `__fwOrchSubagents`
- `__fwParseNlModelRoute`
- `__fwPass3OrbitTimelineWired`
- `__fwPendingOfflinePrompts`
- `__fwPollInteractionGraceMs`
- `__fwPollPendingSecrets`
- `__fwProEnvOpenPrCap`
- `__fwPromptRouting`
- `__fwProviderCardHold`
- `__fwPullToRefreshInstalled`
- `__fwQueueOfflinePrompt`
- `__fwReadT3Subs`
- `__fwRecordFinishedThread`
- `__fwRecordLocalThreadMessage`
- `__fwRefreshAdhoc`
- `__fwRefreshAppointment`
- `__fwRefreshChatThreadsList`
- `__fwRefreshColabStatus`
- `__fwRefreshFallbackCatalog`
- `__fwRefreshInbox`
- `__fwRefreshModelSheet`
- `__fwRefreshOrchPipeline`
- `__fwRefreshOrchSubagentStrip`
- `__fwRefreshScheduleModels`
- `__fwRefreshSidebarWorkers`
- `__fwRefreshSubsConsole`
- `__fwRefreshVectorCatalog`
- `__fwRegisterAdhocThread`
- `__fwRegisterOptimisticSideChat`
- `__fwReleaseAttachments`
- `__fwReloadModelCatalog`
- `__fwRenderAdhocChips`
- `__fwRenderColabControlsHtml`
- `__fwRenderCustomConfigs`
- `__fwRenderDrawerButton`
- `__fwReplyT3`
- `__fwResetDrawerWidths`
- `__fwResetSection`
- `__fwResetSectionKeys`
- `__fwRestorePollUiState`
- `__fwRestoringPollUiState`
- `__fwRunNativeSchedule`
- `__fwSafetyGuardrailsSettings`
- `__fwSafetyHooksPanel`
- `__fwSaveBacklogOn`
- `__fwSavedMainConsoleHtml`
- `__fwSelectRightDrawerTab`
- `__fwSelectedDestination`
- `__fwSendT3`
- `__fwSessionAutoRefreshInstalled`
- `__fwSetComposerTarget`
- `__fwSetDefaultModel`
- `__fwSetDesktopSidebarCollapsed`
- `__fwSetOrchThreadsMinimized`
- `__fwShowComposerEffort`
- `__fwShowDestination`
- `__fwShowOlderEphemeralThreads`
- `__fwSideChat`
- `__fwSteerQueue`
- `__fwSteerQueueMode`
- `__fwSteerQueuePref`
- `__fwStopColabWatch`
- `__fwSuppressToggleUntilMs`
- `__fwSwipeAxisLock`
- `__fwSyncAdhocThreads`
- `__fwSyncCompactChatsBubble`
- `__fwSyncComposerButtons`
- `__fwSyncFloatingAgentPill`
- `__fwSyncGuideDismissState`
- `__fwSyncOrchTargetFromComposer`
- `__fwSyncScrollBottomBtn`
- `__fwT3Agents`
- `__fwT3RunningHere`
- `__fwT3Threads`
- `__fwTailscaleOffline`
- `__fwTakeComposerAttachments`
- `__fwThreadClearEpoch`
- `__fwToggleLeftSidebar`
- `__fwToggleRightDrawer`
- `__fwUiPolishPass2Wired`
- `__fwUiThemeController`
- `__fwUiThemeSyncStarted`
- `__fwUpsertSideChatBubble`
- `__fwW4`
- `__fwWatchColabStart`
- `__fwWorkingTurns`
