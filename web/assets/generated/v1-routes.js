// GENERATED — DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
export const V1_ROUTES = Object.freeze({
  getAgentRules: "/v1/agent-rules",
  putAgentRules: "/v1/agent-rules",
  getAnalyticsDigestWeekly: "/v1/analytics/digest/weekly",
  getAnalyticsExport: "/v1/analytics/export",
  getAnalyticsFleetScorecard: "/v1/analytics/fleet-scorecard",
  getApprovals: "/v1/approvals",
  postApprovalsIdCheck: "/v1/approvals/{id}/check",
  postApprovalsIdDecide: "/v1/approvals/{id}/decide",
  postApprovalsIdRespond: "/v1/approvals/{id}/respond",
  postAttachments: "/v1/attachments",
  postAuthInit: "/v1/auth/init",
  postAuthLogin: "/v1/auth/login",
  postAuthLogout: "/v1/auth/logout",
  getAuthStatus: "/v1/auth/status",
  getBacklog: "/v1/backlog",
  postBacklog: "/v1/backlog",
  getBacklogBookmarks: "/v1/backlog/bookmarks",
  putBacklogBookmarks: "/v1/backlog/bookmarks",
  postBacklogClaimNext: "/v1/backlog/claim-next",
  postBacklogPropose: "/v1/backlog/propose",
  postBacklogSplitSlice: "/v1/backlog/split-slice",
  getBacklogStatusSummary: "/v1/backlog/status-summary",
  postBacklogIdClaim: "/v1/backlog/{id}/claim",
  postBacklogIdClose: "/v1/backlog/{id}/close",
  postBacklogIdComplete: "/v1/backlog/{id}/complete",
  postBacklogIdDismiss: "/v1/backlog/{id}/dismiss",
  postBacklogIdHeartbeat: "/v1/backlog/{id}/heartbeat",
  postBacklogIdPromote: "/v1/backlog/{id}/promote",
  postBacklogIdRelease: "/v1/backlog/{id}/release",
  getBlackboard: "/v1/blackboard",
  postBlackboard: "/v1/blackboard",
  postBlackboardAck: "/v1/blackboard/ack",
  getCapabilities: "/v1/capabilities",
  postClarify: "/v1/clarify",
  getCoachLessons: "/v1/coach/lessons",
  postCoachTick: "/v1/coach/tick",
  getColabPacing: "/v1/colab/pacing",
  getColabStatus: "/v1/colab/status",
  getCores: "/v1/cores",
  postCores: "/v1/cores",
  getCoresTemplate: "/v1/cores/template",
  postCoresVerify: "/v1/cores/verify",
  deleteCoresId: "/v1/cores/{id}",
  patchCoresId: "/v1/cores/{id}",
  postCoresIdDuplicate: "/v1/cores/{id}/duplicate",
  getCustomScripts: "/v1/custom-scripts",
  postCustomScripts: "/v1/custom-scripts",
  getCustomScriptsConfig: "/v1/custom-scripts/config",
  getCutoverReadiness: "/v1/cutover/readiness",
  getDashboardSnapshot: "/v1/dashboard/snapshot",
  getDelegates: "/v1/delegates",
  postDelegates: "/v1/delegates",
  getDelegatesId: "/v1/delegates/{id}",
  getDelegationBalance: "/v1/delegation/balance",
  putDelegationBalancePolicy: "/v1/delegation/balance/policy",
  postDiagnosticsExport: "/v1/diagnostics/export",
  postDispatchEvaluate: "/v1/dispatch/evaluate",
  postDispatchT3: "/v1/dispatch/t3",
  getDoctor: "/v1/doctor",
  deleteEstop: "/v1/estop",
  getEstop: "/v1/estop",
  postEstop: "/v1/estop",
  getEventsStream: "/v1/events/stream",
  getFeatureRequests: "/v1/feature-requests",
  postFeatureRequests: "/v1/feature-requests",
  getFilePolicy: "/v1/file-policy",
  postFilePolicy: "/v1/file-policy",
  getFleetPeers: "/v1/fleet/peers",
  getFleetThreads: "/v1/fleet/threads",
  getGlassesHud: "/v1/glasses/hud",
  getGrants: "/v1/grants",
  getHarnesses: "/v1/harnesses",
  postHarnesses: "/v1/harnesses",
  getHealth: "/v1/health",
  postHookModulesToggle: "/v1/hook-modules/toggle",
  getHookTimers: "/v1/hook-timers",
  postHookTimers: "/v1/hook-timers",
  getHooksHealth: "/v1/hooks/health",
  postHooksRepair: "/v1/hooks/repair",
  getHooksWriteScan: "/v1/hooks/write-scan",
  putHooksWriteScan: "/v1/hooks/write-scan",
  patchHygieneConfig: "/v1/hygiene/config",
  postHygieneRun: "/v1/hygiene/run",
  getHygieneStatus: "/v1/hygiene/status",
  getIntegrationsT3: "/v1/integrations/t3",
  getIntegrationsT3AttachmentsId: "/v1/integrations/t3/attachments/{id}",
  getIntegrationsT3Outputs: "/v1/integrations/t3/outputs",
  getIntegrationsT3Threads: "/v1/integrations/t3/threads",
  postIntegrationsT3Threads: "/v1/integrations/t3/threads",
  getIntegrationsT3ThreadsId: "/v1/integrations/t3/threads/{id}",
  getIntegrationsT3ThreadsIdMessagesMessageId: "/v1/integrations/t3/threads/{id}/messages/{message_id}",
  postIntegrationsT3ThreadsIdSend: "/v1/integrations/t3/threads/{id}/send",
  getLicense: "/v1/license",
  postLicenseImport: "/v1/license/import",
  getLive: "/v1/live",
  putLocalLlmConfig: "/v1/local-llm/config",
  postLocalLlmStart: "/v1/local-llm/start",
  getLocalLlmStatus: "/v1/local-llm/status",
  postLocalLlmStop: "/v1/local-llm/stop",
  getLoopsCatalog: "/v1/loops/catalog",
  postLoopsToggle: "/v1/loops/toggle",
  getMcp: "/v1/mcp",
  postMcpServers: "/v1/mcp/servers",
  deleteMcpServersId: "/v1/mcp/servers/{id}",
  patchMcpServersId: "/v1/mcp/servers/{id}",
  getMediaLocal: "/v1/media/local",
  getMediaProbe: "/v1/media/probe",
  getMemoryFiles: "/v1/memory-files",
  postMergeTrainBuild: "/v1/merge-train/build",
  postMergeTrainPlan: "/v1/merge-train/plan",
  getMessages: "/v1/messages",
  postMessages: "/v1/messages",
  getMessagesDeadTargets: "/v1/messages/dead-targets",
  postMessagesDeadTargetsClear: "/v1/messages/dead-targets/clear",
  getMessagesDeliveries: "/v1/messages/deliveries",
  postMessagesDeliveriesIdDiscard: "/v1/messages/deliveries/{id}/discard",
  postMessagesDeliveriesIdReplay: "/v1/messages/deliveries/{id}/replay",
  getMessagesLoopGuard: "/v1/messages/loop-guard",
  putMessagesLoopGuard: "/v1/messages/loop-guard",
  postMessagesIdAck: "/v1/messages/{id}/ack",
  getModelsCatalog: "/v1/models/catalog",
  getModelsDrift: "/v1/models/drift",
  getModelsDriftCatalog: "/v1/models/drift/catalog",
  postModelsDriftCatalogAck: "/v1/models/drift/catalog/ack",
  patchModelsDriftConfig: "/v1/models/drift/config",
  postModelsDriftOutcome: "/v1/models/drift/outcome",
  postModelsProbe: "/v1/models/probe",
  postModelsRefresh: "/v1/models/refresh",
  getModelsRegistry: "/v1/models/registry",
  postOnboardingApply: "/v1/onboarding/apply",
  getOnboardingDiscover: "/v1/onboarding/discover",
  postOnboardingPlan: "/v1/onboarding/plan",
  postOnboardingVerify: "/v1/onboarding/verify",
  getPacing: "/v1/pacing",
  getPackRemovals: "/v1/pack-removals",
  postPackRemovals: "/v1/pack-removals",
  deletePackRemovalsId: "/v1/pack-removals/{id}",
  putPacksIdWaivers: "/v1/packs/{id}/waivers",
  postPairingApprove: "/v1/pairing/approve",
  postPairingBegin: "/v1/pairing/begin",
  postPairingDevice: "/v1/pairing/device",
  postPairingDisconnect: "/v1/pairing/disconnect",
  getPairingSessions: "/v1/pairing/sessions",
  getPeers: "/v1/peers",
  postPeers: "/v1/peers",
  postPeersEstop: "/v1/peers/estop",
  getPeersIdentity: "/v1/peers/identity",
  postPeersIdentityHost: "/v1/peers/identity/host",
  postPeersIdentityPin: "/v1/peers/identity/pin",
  postPeersIdentityRevoke: "/v1/peers/identity/revoke",
  postPeersIdentityRotate: "/v1/peers/identity/rotate",
  postPeersPairingCode: "/v1/peers/pairing-code",
  postPreviewFetch: "/v1/preview/fetch",
  postPreviewHtmlPrepare: "/v1/preview/html/prepare",
  postPreviewSnapshot: "/v1/preview/snapshot",
  getProjects: "/v1/projects",
  getProjectsProjectIdMemory: "/v1/projects/{project_id}/memory",
  postProjectsProjectIdMemory: "/v1/projects/{project_id}/memory",
  deleteProjectsProjectIdMemoryId: "/v1/projects/{project_id}/memory/{id}",
  patchProjectsProjectIdMemoryId: "/v1/projects/{project_id}/memory/{id}",
  postPrompt: "/v1/prompt",
  getPromptBudget: "/v1/prompt/budget",
  getPromptHistory: "/v1/prompt/history",
  getPromptSteer: "/v1/prompt/steer",
  postPromptSteer: "/v1/prompt/steer",
  getPromptTrace: "/v1/prompt/trace",
  getProviders: "/v1/providers",
  getProvidersAuth: "/v1/providers/auth",
  postProvidersPacingMode: "/v1/providers/pacing-mode",
  postProvidersTest: "/v1/providers/test",
  getPrs: "/v1/prs",
  postPrsLinks: "/v1/prs/links",
  deletePrsLinksId: "/v1/prs/links/{id}",
  putPrsSettings: "/v1/prs/settings",
  postPrsWatch: "/v1/prs/watch",
  deletePrsWatchId: "/v1/prs/watch/{id}",
  getPrsIdCiLogs: "/v1/prs/{id}/ci-logs",
  postPrsIdCiRerun: "/v1/prs/{id}/ci-rerun",
  postPushRegister: "/v1/push/register",
  postPushUnregister: "/v1/push/unregister",
  getRagContents: "/v1/rag/contents",
  postRagDocument: "/v1/rag/document",
  getRagEngine: "/v1/rag/engine",
  postRagEngine: "/v1/rag/engine",
  getRagPolicy: "/v1/rag/policy",
  postRagPolicy: "/v1/rag/policy",
  putRagPolicy: "/v1/rag/policy",
  getRagProbe: "/v1/rag/probe",
  getRagQuery: "/v1/rag/query",
  postRagQuery: "/v1/rag/query",
  getRagRebuild: "/v1/rag/rebuild",
  postRagRebuild: "/v1/rag/rebuild",
  getRagTelemetry: "/v1/rag/telemetry",
  getRagThreadsSearch: "/v1/rag/threads/search",
  postRagThreadsSearch: "/v1/rag/threads/search",
  getReady: "/v1/ready",
  getRuntimeRequests: "/v1/runtime-requests",
  postRuntimeRequests: "/v1/runtime-requests",
  postRuntimeRequestsIdCancel: "/v1/runtime-requests/{id}/cancel",
  postRuntimeRequestsIdConsume: "/v1/runtime-requests/{id}/consume",
  getSchedules: "/v1/schedules",
  postSchedules: "/v1/schedules",
  getSchedulesBlueprints: "/v1/schedules/blueprints",
  postSchedulesBlueprints: "/v1/schedules/blueprints",
  deleteSchedulesBlueprintsId: "/v1/schedules/blueprints/{id}",
  putSchedulesBlueprintsId: "/v1/schedules/blueprints/{id}",
  postSchedulesBlueprintsIdInstantiate: "/v1/schedules/blueprints/{id}/instantiate",
  getSchedulesIncidents: "/v1/schedules/incidents",
  patchSchedulesIncidentsId: "/v1/schedules/incidents/{id}",
  deleteSchedulesId: "/v1/schedules/{id}",
  getSchedulesId: "/v1/schedules/{id}",
  patchSchedulesId: "/v1/schedules/{id}",
  deleteSchedulesIdNotepad: "/v1/schedules/{id}/notepad",
  getSchedulesIdNotepad: "/v1/schedules/{id}/notepad",
  putSchedulesIdNotepad: "/v1/schedules/{id}/notepad",
  postSchedulesIdRun: "/v1/schedules/{id}/run",
  getSchedulesIdRunsRunArtifact: "/v1/schedules/{id}/runs/{run}/artifact",
  getSecretsPending: "/v1/secrets/pending",
  postSecretsIdCancel: "/v1/secrets/{id}/cancel",
  postSecretsIdSubmit: "/v1/secrets/{id}/submit",
  getSkills: "/v1/skills",
  putSkills: "/v1/skills",
  getSlotRefillPools: "/v1/slot-refill/pools",
  getStandaloneCutover: "/v1/standalone/cutover",
  getStatus: "/v1/status",
  getTailscaleStatus: "/v1/tailscale/status",
  postTeamInvite: "/v1/team/invite",
  postTeamRole: "/v1/team/role",
  getTeamRoster: "/v1/team/roster",
  getTelemetryResources: "/v1/telemetry/resources",
  getThreadOutput: "/v1/thread-output",
  getThreads: "/v1/threads",
  postThreads: "/v1/threads",
  deleteThreadsId: "/v1/threads/{id}",
  getThreadsId: "/v1/threads/{id}",
  patchThreadsId: "/v1/threads/{id}",
  getThreadsIdBookmark: "/v1/threads/{id}/bookmark",
  postThreadsIdBookmark: "/v1/threads/{id}/bookmark",
  postThreadsIdClear: "/v1/threads/{id}/clear",
  postThreadsIdContext: "/v1/threads/{id}/context",
  getThreadsIdHealth: "/v1/threads/{id}/health",
  postThreadsIdInterrupt: "/v1/threads/{id}/interrupt",
  postThreadsIdLifecycleEvaluate: "/v1/threads/{id}/lifecycle/evaluate",
  postThreadsIdMessages: "/v1/threads/{id}/messages",
  getThreadsIdProfile: "/v1/threads/{id}/profile",
  patchThreadsIdProfile: "/v1/threads/{id}/profile",
  postThreadsIdRestore: "/v1/threads/{id}/restore",
  getToggles: "/v1/toggles",
  patchToggles: "/v1/toggles",
  postToggles: "/v1/toggles",
  getTokenEconomics: "/v1/token-economics",
  postTokenEfficiencyApply: "/v1/token-efficiency/apply",
  postTokenEfficiencyRollback: "/v1/token-efficiency/rollback",
  getTokenEfficiencyStatus: "/v1/token-efficiency/status",
  deleteTraces: "/v1/traces",
  getTraces: "/v1/traces",
  getTracesPolicy: "/v1/traces/policy",
  putTracesPolicy: "/v1/traces/policy",
  getTracesId: "/v1/traces/{id}",
  postTranscribe: "/v1/transcribe",
  getTurnsEvents: "/v1/turns/events",
  getTurnsSettlement: "/v1/turns/settlement",
  getUiTheme: "/v1/ui/theme",
  patchUiTheme: "/v1/ui/theme",
  postUpdaterCheck: "/v1/updater/check",
  postUpdaterRemove: "/v1/updater/remove",
  postUpdaterRestartCancel: "/v1/updater/restart-cancel",
  postUpdaterRestartForce: "/v1/updater/restart-force",
  postUpdaterRestartWhenIdle: "/v1/updater/restart-when-idle",
  postUpdaterRestore: "/v1/updater/restore",
  getUpdaterStatus: "/v1/updater/status",
  getWakeInbox: "/v1/wake/inbox",
  getWorkspaceFile: "/v1/workspace/file",
  postWorktreesPrune: "/v1/worktrees/prune",
  getXWatch: "/v1/x-watch",
  patchXWatch: "/v1/x-watch",
});

/** @param {string} path @param {Record<string, string | number | boolean | undefined>} [query] */
function withQuery(path, query) {
  const pairs = Object.entries(query ?? {}).filter(([, value]) => value !== undefined);
  if (!pairs.length) return path;
  return path + "?" + pairs.map(([key, value]) => encodeURIComponent(key) + "=" + encodeURIComponent(String(value))).join("&");
}
/** @param {string} path @param {string | undefined} id */
function threadOutputPath(path, id) {
  if (typeof id !== "string" || !id || id.length > 128 || id === "." || id.includes("..") || /[^a-zA-Z0-9:_.-]/.test(id))
    throw new Error("Invalid thread output identifier");
  return withQuery(path, { id });
}
/** @param {string | undefined} id */
function t3Id(id, message = false) {
  const valid = message ? /^[a-zA-Z0-9](?:[a-zA-Z0-9:_.-]|%[0-9a-fA-F]{2})*$/ : /^[a-zA-Z0-9](?:[a-zA-Z0-9:_.-]|%3A)*$/;
  if (!id || id.length > (message ? 1024 : 256) || id.includes("..") || !valid.test(id)) throw new Error("Invalid T3 identifier");
  return encodeURIComponent(id);
}
/** @param {string | undefined} id */
function threadKey(id) {
  if (id?.startsWith("t3:") && (!id.includes("%") || id.startsWith("t3:thread:delegated-task:"))) return "t3%3A" + t3Id(id.slice(3));
  if (!id || !/^(?:orbis:)?[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$/.test(id)) throw new Error("Invalid thread key");
  return encodeURIComponent(id);
}

/**
 * @param {keyof typeof V1_ROUTES} operation
 * @param {string} [id] First path parameter, required thread output ID or media or workspace file path
 * @param {string} [itemId] Optional second path parameter
 * @param {Record<string, string | number | boolean | undefined>} [query] Optional paging parameters
 */
export function v1Route(operation, id, itemId, query) {
  /** @type {string} */
  let path = V1_ROUTES[operation];
  if (operation === "getThreadOutput") return threadOutputPath(path, id);
  if (operation === "getMediaLocal" || operation === "getMediaProbe" || operation === "getWorkspaceFile") {
    if (!id) throw new Error(operation === "getWorkspaceFile" ? "Missing workspace path" : "Missing media path");
    if (operation === "getWorkspaceFile") return withQuery(path, { path: id, root: query?.root });
    return withQuery(path, { path: id, download: operation === "getMediaLocal" ? query?.download : undefined });
  }
  if (path === V1_ROUTES.getThreadsIdProfile || path === V1_ROUTES.getThreadsIdHealth
      || path === V1_ROUTES.getThreadsIdBookmark || path === V1_ROUTES.postThreadsIdRestore
      || path === V1_ROUTES.postThreadsIdLifecycleEvaluate || path === V1_ROUTES.postThreadsIdContext)
    return path.replace("{id}", threadKey(id));
  if (path.startsWith("/v1/integrations/t3/threads/")) {
    path = path.replace("{id}", t3Id(id));
    if (path.includes("{message_id}")) path = path.replace("{message_id}", t3Id(itemId, true));
    return withQuery(path, query);
  }
  if (path.includes("{project_id}")) {
    if (!id || !/^[a-z0-9][a-z0-9_-]{0,63}$/.test(id)) throw new Error("Invalid project identifier");
    path = path.replace("{project_id}", id);
    id = itemId;
  }
  if (!path.includes("{id}")) return withQuery(path, query);
  if (!id || !/^[a-zA-Z0-9_-]+$/.test(id)) throw new Error("Invalid resource identifier");
  path = path.replace("{id}", id);
  if (path.includes("{run}")) {
    if (!itemId || !/^[a-zA-Z0-9_-]+$/.test(itemId)) throw new Error("Invalid resource identifier");
    path = path.replace("{run}", itemId);
  }
  return withQuery(path, query);
}
