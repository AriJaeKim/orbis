// GENERATED — DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
import { threadClient } from "./v1-threads";
export type { V1Queries } from "./v1-threads";
export const V1_ROUTES = Object.freeze({
  getAgentRules: "/v1/agent-rules",
  putAgentRules: "/v1/agent-rules",
  getApprovals: "/v1/approvals",
  postApprovalsIdDecide: "/v1/approvals/{id}/decide",
  postAttachments: "/v1/attachments",
  postAuthInit: "/v1/auth/init",
  postAuthLogin: "/v1/auth/login",
  postAuthLogout: "/v1/auth/logout",
  getAuthStatus: "/v1/auth/status",
  getBacklog: "/v1/backlog",
  postBacklog: "/v1/backlog",
  getBacklogBookmarks: "/v1/backlog/bookmarks",
  putBacklogBookmarks: "/v1/backlog/bookmarks",
  getBacklogStatusSummary: "/v1/backlog/status-summary",
  postBacklogIdClose: "/v1/backlog/{id}/close",
  getCapabilities: "/v1/capabilities",
  postClarify: "/v1/clarify",
  getCoachLessons: "/v1/coach/lessons",
  postCoachTick: "/v1/coach/tick",
  getColabPacing: "/v1/colab/pacing",
  getColabStatus: "/v1/colab/status",
  postCoresVerify: "/v1/cores/verify",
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
  getEventsStream: "/v1/events/stream",
  getFeatureRequests: "/v1/feature-requests",
  postFeatureRequests: "/v1/feature-requests",
  getFilePolicy: "/v1/file-policy",
  postFilePolicy: "/v1/file-policy",
  getFleetPeers: "/v1/fleet/peers",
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
  getMemoryFiles: "/v1/memory-files",
  getModelsCatalog: "/v1/models/catalog",
  getModelsDrift: "/v1/models/drift",
  patchModelsDriftConfig: "/v1/models/drift/config",
  postModelsDriftOutcome: "/v1/models/drift/outcome",
  postModelsProbe: "/v1/models/probe",
  getModelsRegistry: "/v1/models/registry",
  getPacing: "/v1/pacing",
  postPairingApprove: "/v1/pairing/approve",
  postPairingBegin: "/v1/pairing/begin",
  postPairingDisconnect: "/v1/pairing/disconnect",
  getPairingSessions: "/v1/pairing/sessions",
  getPeers: "/v1/peers",
  postPeers: "/v1/peers",
  postPeersPairingCode: "/v1/peers/pairing-code",
  getProjects: "/v1/projects",
  getProjectsProjectIdMemory: "/v1/projects/{project_id}/memory",
  postProjectsProjectIdMemory: "/v1/projects/{project_id}/memory",
  deleteProjectsProjectIdMemoryId: "/v1/projects/{project_id}/memory/{id}",
  patchProjectsProjectIdMemoryId: "/v1/projects/{project_id}/memory/{id}",
  postPrompt: "/v1/prompt",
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
  postSchedulesIdRun: "/v1/schedules/{id}/run",
  getSecretsPending: "/v1/secrets/pending",
  postSecretsIdCancel: "/v1/secrets/{id}/cancel",
  postSecretsIdSubmit: "/v1/secrets/{id}/submit",
  getSkills: "/v1/skills",
  putSkills: "/v1/skills",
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
  getThreadsIdHealth: "/v1/threads/{id}/health",
  postThreadsIdInterrupt: "/v1/threads/{id}/interrupt",
  postThreadsIdMessages: "/v1/threads/{id}/messages",
  getThreadsIdProfile: "/v1/threads/{id}/profile",
  patchThreadsIdProfile: "/v1/threads/{id}/profile",
  postThreadsIdRestore: "/v1/threads/{id}/restore",
  getToggles: "/v1/toggles",
  patchToggles: "/v1/toggles",
  postToggles: "/v1/toggles",
  getTokenEconomics: "/v1/token-economics",
  postTranscribe: "/v1/transcribe",
  getTurnsEvents: "/v1/turns/events",
  getTurnsSettlement: "/v1/turns/settlement",
  getUiTheme: "/v1/ui/theme",
  patchUiTheme: "/v1/ui/theme",
  postUpdaterCheck: "/v1/updater/check",
  postUpdaterRemove: "/v1/updater/remove",
  postUpdaterRestore: "/v1/updater/restore",
  getUpdaterStatus: "/v1/updater/status",
  getWakeInbox: "/v1/wake/inbox",
  postWorktreesPrune: "/v1/worktrees/prune",
  getXWatch: "/v1/x-watch",
  patchXWatch: "/v1/x-watch",
} as const);

// Callers own authentication, body encoding and runtime validation.
export type { V1Requests, V1Responses, ErrorEnvelope } from "./v1-contract";
type Request<M, P, T> = (method: M, path: P) => Promise<T>;

const bind = (path: string, id: string, project = false): string => {
  const valid = project ? /^[a-z0-9][a-z0-9_-]{0,63}$/ : /^[a-zA-Z0-9_-]+$/;
  if (!id || !valid.test(id)) throw new Error(project ? "Invalid project identifier" : "Invalid resource identifier");
  return path.replace(project ? "{project_id}" : "{id}", id);
};
export const V1_CLIENT = Object.freeze({
  ...threadClient(V1_ROUTES, bind),
  async getAgentRules<T>(request: Request<"GET", typeof V1_ROUTES.getAgentRules, T>) {
    return request("GET", V1_ROUTES.getAgentRules); },
  async putAgentRules<T>(request: Request<"PUT", typeof V1_ROUTES.putAgentRules, T>) {
    return request("PUT", V1_ROUTES.putAgentRules); },
  async getApprovals<T>(request: Request<"GET", typeof V1_ROUTES.getApprovals, T>) {
    return request("GET", V1_ROUTES.getApprovals); },
  async postApprovalsIdDecide<T>(request: Request<"POST", string, T>, id: string) {
    return request("POST", bind(V1_ROUTES.postApprovalsIdDecide, id)); },
  async postAttachments<T>(request: Request<"POST", typeof V1_ROUTES.postAttachments, T>) {
    return request("POST", V1_ROUTES.postAttachments); },
  async postAuthInit<T>(request: Request<"POST", typeof V1_ROUTES.postAuthInit, T>) {
    return request("POST", V1_ROUTES.postAuthInit); },
  async postAuthLogin<T>(request: Request<"POST", typeof V1_ROUTES.postAuthLogin, T>) {
    return request("POST", V1_ROUTES.postAuthLogin); },
  async postAuthLogout<T>(request: Request<"POST", typeof V1_ROUTES.postAuthLogout, T>) {
    return request("POST", V1_ROUTES.postAuthLogout); },
  async getAuthStatus<T>(request: Request<"GET", typeof V1_ROUTES.getAuthStatus, T>) {
    return request("GET", V1_ROUTES.getAuthStatus); },
  async getBacklog<T>(request: Request<"GET", typeof V1_ROUTES.getBacklog, T>) {
    return request("GET", V1_ROUTES.getBacklog); },
  async postBacklog<T>(request: Request<"POST", typeof V1_ROUTES.postBacklog, T>) {
    return request("POST", V1_ROUTES.postBacklog); },
  async getBacklogBookmarks<T>(request: Request<"GET", typeof V1_ROUTES.getBacklogBookmarks, T>) {
    return request("GET", V1_ROUTES.getBacklogBookmarks); },
  async putBacklogBookmarks<T>(request: Request<"PUT", typeof V1_ROUTES.putBacklogBookmarks, T>) {
    return request("PUT", V1_ROUTES.putBacklogBookmarks); },
  async getBacklogStatusSummary<T>(request: Request<"GET", typeof V1_ROUTES.getBacklogStatusSummary, T>) {
    return request("GET", V1_ROUTES.getBacklogStatusSummary); },
  async postBacklogIdClose<T>(request: Request<"POST", string, T>, id: string) {
    return request("POST", bind(V1_ROUTES.postBacklogIdClose, id)); },
  async getCapabilities<T>(request: Request<"GET", typeof V1_ROUTES.getCapabilities, T>) {
    return request("GET", V1_ROUTES.getCapabilities); },
  async postClarify<T>(request: Request<"POST", typeof V1_ROUTES.postClarify, T>) {
    return request("POST", V1_ROUTES.postClarify); },
  async getCoachLessons<T>(request: Request<"GET", typeof V1_ROUTES.getCoachLessons, T>) {
    return request("GET", V1_ROUTES.getCoachLessons); },
  async postCoachTick<T>(request: Request<"POST", typeof V1_ROUTES.postCoachTick, T>) {
    return request("POST", V1_ROUTES.postCoachTick); },
  async getColabPacing<T>(request: Request<"GET", typeof V1_ROUTES.getColabPacing, T>) {
    return request("GET", V1_ROUTES.getColabPacing); },
  async getColabStatus<T>(request: Request<"GET", typeof V1_ROUTES.getColabStatus, T>) {
    return request("GET", V1_ROUTES.getColabStatus); },
  async postCoresVerify<T>(request: Request<"POST", typeof V1_ROUTES.postCoresVerify, T>) {
    return request("POST", V1_ROUTES.postCoresVerify); },
  async getCustomScripts<T>(request: Request<"GET", typeof V1_ROUTES.getCustomScripts, T>) {
    return request("GET", V1_ROUTES.getCustomScripts); },
  async postCustomScripts<T>(request: Request<"POST", typeof V1_ROUTES.postCustomScripts, T>) {
    return request("POST", V1_ROUTES.postCustomScripts); },
  async getCustomScriptsConfig<T>(request: Request<"GET", typeof V1_ROUTES.getCustomScriptsConfig, T>) {
    return request("GET", V1_ROUTES.getCustomScriptsConfig); },
  async getCutoverReadiness<T>(request: Request<"GET", typeof V1_ROUTES.getCutoverReadiness, T>) {
    return request("GET", V1_ROUTES.getCutoverReadiness); },
  async getDashboardSnapshot<T>(request: Request<"GET", typeof V1_ROUTES.getDashboardSnapshot, T>) {
    return request("GET", V1_ROUTES.getDashboardSnapshot); },
  async getDelegates<T>(request: Request<"GET", typeof V1_ROUTES.getDelegates, T>) {
    return request("GET", V1_ROUTES.getDelegates); },
  async postDelegates<T>(request: Request<"POST", typeof V1_ROUTES.postDelegates, T>) {
    return request("POST", V1_ROUTES.postDelegates); },
  async getDelegatesId<T>(request: Request<"GET", string, T>, id: string) {
    return request("GET", bind(V1_ROUTES.getDelegatesId, id)); },
  async getDelegationBalance<T>(request: Request<"GET", typeof V1_ROUTES.getDelegationBalance, T>) {
    return request("GET", V1_ROUTES.getDelegationBalance); },
  async putDelegationBalancePolicy<T>(request: Request<"PUT", typeof V1_ROUTES.putDelegationBalancePolicy, T>) {
    return request("PUT", V1_ROUTES.putDelegationBalancePolicy); },
  async postDiagnosticsExport<T>(request: Request<"POST", typeof V1_ROUTES.postDiagnosticsExport, T>) {
    return request("POST", V1_ROUTES.postDiagnosticsExport); },
  async postDispatchEvaluate<T>(request: Request<"POST", typeof V1_ROUTES.postDispatchEvaluate, T>) {
    return request("POST", V1_ROUTES.postDispatchEvaluate); },
  async postDispatchT3<T>(request: Request<"POST", typeof V1_ROUTES.postDispatchT3, T>) {
    return request("POST", V1_ROUTES.postDispatchT3); },
  async getDoctor<T>(request: Request<"GET", typeof V1_ROUTES.getDoctor, T>) {
    return request("GET", V1_ROUTES.getDoctor); },
  async getEventsStream<T>(request: Request<"GET", typeof V1_ROUTES.getEventsStream, T>) {
    return request("GET", V1_ROUTES.getEventsStream); },
  async getFeatureRequests<T>(request: Request<"GET", typeof V1_ROUTES.getFeatureRequests, T>) {
    return request("GET", V1_ROUTES.getFeatureRequests); },
  async postFeatureRequests<T>(request: Request<"POST", typeof V1_ROUTES.postFeatureRequests, T>) {
    return request("POST", V1_ROUTES.postFeatureRequests); },
  async getFilePolicy<T>(request: Request<"GET", typeof V1_ROUTES.getFilePolicy, T>) {
    return request("GET", V1_ROUTES.getFilePolicy); },
  async postFilePolicy<T>(request: Request<"POST", typeof V1_ROUTES.postFilePolicy, T>) {
    return request("POST", V1_ROUTES.postFilePolicy); },
  async getFleetPeers<T>(request: Request<"GET", typeof V1_ROUTES.getFleetPeers, T>) {
    return request("GET", V1_ROUTES.getFleetPeers); },
  async getGlassesHud<T>(request: Request<"GET", typeof V1_ROUTES.getGlassesHud, T>) {
    return request("GET", V1_ROUTES.getGlassesHud); },
  async getGrants<T>(request: Request<"GET", typeof V1_ROUTES.getGrants, T>) {
    return request("GET", V1_ROUTES.getGrants); },
  async getHarnesses<T>(request: Request<"GET", typeof V1_ROUTES.getHarnesses, T>) {
    return request("GET", V1_ROUTES.getHarnesses); },
  async postHarnesses<T>(request: Request<"POST", typeof V1_ROUTES.postHarnesses, T>) {
    return request("POST", V1_ROUTES.postHarnesses); },
  async getHealth<T>(request: Request<"GET", typeof V1_ROUTES.getHealth, T>) {
    return request("GET", V1_ROUTES.getHealth); },
  async postHookModulesToggle<T>(request: Request<"POST", typeof V1_ROUTES.postHookModulesToggle, T>) {
    return request("POST", V1_ROUTES.postHookModulesToggle); },
  async getHookTimers<T>(request: Request<"GET", typeof V1_ROUTES.getHookTimers, T>) {
    return request("GET", V1_ROUTES.getHookTimers); },
  async postHookTimers<T>(request: Request<"POST", typeof V1_ROUTES.postHookTimers, T>) {
    return request("POST", V1_ROUTES.postHookTimers); },
  async getHooksHealth<T>(request: Request<"GET", typeof V1_ROUTES.getHooksHealth, T>) {
    return request("GET", V1_ROUTES.getHooksHealth); },
  async postHooksRepair<T>(request: Request<"POST", typeof V1_ROUTES.postHooksRepair, T>) {
    return request("POST", V1_ROUTES.postHooksRepair); },
  async getIntegrationsT3<T>(request: Request<"GET", typeof V1_ROUTES.getIntegrationsT3, T>) {
    return request("GET", V1_ROUTES.getIntegrationsT3); },
  async getIntegrationsT3AttachmentsId<T>(request: Request<"GET", string, T>, id: string) {
    return request("GET", bind(V1_ROUTES.getIntegrationsT3AttachmentsId, id)); },
  async getLicense<T>(request: Request<"GET", typeof V1_ROUTES.getLicense, T>) {
    return request("GET", V1_ROUTES.getLicense); },
  async postLicenseImport<T>(request: Request<"POST", typeof V1_ROUTES.postLicenseImport, T>) {
    return request("POST", V1_ROUTES.postLicenseImport); },
  async getLive<T>(request: Request<"GET", typeof V1_ROUTES.getLive, T>) {
    return request("GET", V1_ROUTES.getLive); },
  async putLocalLlmConfig<T>(request: Request<"PUT", typeof V1_ROUTES.putLocalLlmConfig, T>) {
    return request("PUT", V1_ROUTES.putLocalLlmConfig); },
  async postLocalLlmStart<T>(request: Request<"POST", typeof V1_ROUTES.postLocalLlmStart, T>) {
    return request("POST", V1_ROUTES.postLocalLlmStart); },
  async getLocalLlmStatus<T>(request: Request<"GET", typeof V1_ROUTES.getLocalLlmStatus, T>) {
    return request("GET", V1_ROUTES.getLocalLlmStatus); },
  async postLocalLlmStop<T>(request: Request<"POST", typeof V1_ROUTES.postLocalLlmStop, T>) {
    return request("POST", V1_ROUTES.postLocalLlmStop); },
  async getLoopsCatalog<T>(request: Request<"GET", typeof V1_ROUTES.getLoopsCatalog, T>) {
    return request("GET", V1_ROUTES.getLoopsCatalog); },
  async postLoopsToggle<T>(request: Request<"POST", typeof V1_ROUTES.postLoopsToggle, T>) {
    return request("POST", V1_ROUTES.postLoopsToggle); },
  async getMcp<T>(request: Request<"GET", typeof V1_ROUTES.getMcp, T>) {
    return request("GET", V1_ROUTES.getMcp); },
  async postMcpServers<T>(request: Request<"POST", typeof V1_ROUTES.postMcpServers, T>) {
    return request("POST", V1_ROUTES.postMcpServers); },
  async deleteMcpServersId<T>(request: Request<"DELETE", string, T>, id: string) {
    return request("DELETE", bind(V1_ROUTES.deleteMcpServersId, id)); },
  async patchMcpServersId<T>(request: Request<"PATCH", string, T>, id: string) {
    return request("PATCH", bind(V1_ROUTES.patchMcpServersId, id)); },
  async getMemoryFiles<T>(request: Request<"GET", typeof V1_ROUTES.getMemoryFiles, T>) {
    return request("GET", V1_ROUTES.getMemoryFiles); },
  async getModelsCatalog<T>(request: Request<"GET", typeof V1_ROUTES.getModelsCatalog, T>) {
    return request("GET", V1_ROUTES.getModelsCatalog); },
  async getModelsDrift<T>(request: Request<"GET", typeof V1_ROUTES.getModelsDrift, T>) {
    return request("GET", V1_ROUTES.getModelsDrift); },
  async patchModelsDriftConfig<T>(request: Request<"PATCH", typeof V1_ROUTES.patchModelsDriftConfig, T>) {
    return request("PATCH", V1_ROUTES.patchModelsDriftConfig); },
  async postModelsDriftOutcome<T>(request: Request<"POST", typeof V1_ROUTES.postModelsDriftOutcome, T>) {
    return request("POST", V1_ROUTES.postModelsDriftOutcome); },
  async postModelsProbe<T>(request: Request<"POST", typeof V1_ROUTES.postModelsProbe, T>) {
    return request("POST", V1_ROUTES.postModelsProbe); },
  async getModelsRegistry<T>(request: Request<"GET", typeof V1_ROUTES.getModelsRegistry, T>) {
    return request("GET", V1_ROUTES.getModelsRegistry); },
  async getPacing<T>(request: Request<"GET", typeof V1_ROUTES.getPacing, T>) {
    return request("GET", V1_ROUTES.getPacing); },
  async postPairingApprove<T>(request: Request<"POST", typeof V1_ROUTES.postPairingApprove, T>) {
    return request("POST", V1_ROUTES.postPairingApprove); },
  async postPairingBegin<T>(request: Request<"POST", typeof V1_ROUTES.postPairingBegin, T>) {
    return request("POST", V1_ROUTES.postPairingBegin); },
  async postPairingDisconnect<T>(request: Request<"POST", typeof V1_ROUTES.postPairingDisconnect, T>) {
    return request("POST", V1_ROUTES.postPairingDisconnect); },
  async getPairingSessions<T>(request: Request<"GET", typeof V1_ROUTES.getPairingSessions, T>) {
    return request("GET", V1_ROUTES.getPairingSessions); },
  async getPeers<T>(request: Request<"GET", typeof V1_ROUTES.getPeers, T>) {
    return request("GET", V1_ROUTES.getPeers); },
  async postPeers<T>(request: Request<"POST", typeof V1_ROUTES.postPeers, T>) {
    return request("POST", V1_ROUTES.postPeers); },
  async postPeersPairingCode<T>(request: Request<"POST", typeof V1_ROUTES.postPeersPairingCode, T>) {
    return request("POST", V1_ROUTES.postPeersPairingCode); },
  async getProjects<T>(request: Request<"GET", typeof V1_ROUTES.getProjects, T>) {
    return request("GET", V1_ROUTES.getProjects); },
  async getProjectsProjectIdMemory<T>(request: Request<"GET", string, T>, projectId: string) {
    return request("GET", bind(V1_ROUTES.getProjectsProjectIdMemory, projectId, true)); },
  async postProjectsProjectIdMemory<T>(request: Request<"POST", string, T>, projectId: string) {
    return request("POST", bind(V1_ROUTES.postProjectsProjectIdMemory, projectId, true)); },
  async deleteProjectsProjectIdMemoryId<T>(request: Request<"DELETE", string, T>, projectId: string, id: string) {
    return request("DELETE", bind(bind(V1_ROUTES.deleteProjectsProjectIdMemoryId, projectId, true), id)); },
  async patchProjectsProjectIdMemoryId<T>(request: Request<"PATCH", string, T>, projectId: string, id: string) {
    return request("PATCH", bind(bind(V1_ROUTES.patchProjectsProjectIdMemoryId, projectId, true), id)); },
  async postPrompt<T>(request: Request<"POST", typeof V1_ROUTES.postPrompt, T>) {
    return request("POST", V1_ROUTES.postPrompt); },
  async getProviders<T>(request: Request<"GET", typeof V1_ROUTES.getProviders, T>) {
    return request("GET", V1_ROUTES.getProviders); },
  async getProvidersAuth<T>(request: Request<"GET", typeof V1_ROUTES.getProvidersAuth, T>) {
    return request("GET", V1_ROUTES.getProvidersAuth); },
  async postProvidersPacingMode<T>(request: Request<"POST", typeof V1_ROUTES.postProvidersPacingMode, T>) {
    return request("POST", V1_ROUTES.postProvidersPacingMode); },
  async postProvidersTest<T>(request: Request<"POST", typeof V1_ROUTES.postProvidersTest, T>) {
    return request("POST", V1_ROUTES.postProvidersTest); },
  async getPrs<T>(request: Request<"GET", typeof V1_ROUTES.getPrs, T>) {
    return request("GET", V1_ROUTES.getPrs); },
  async postPrsLinks<T>(request: Request<"POST", typeof V1_ROUTES.postPrsLinks, T>) {
    return request("POST", V1_ROUTES.postPrsLinks); },
  async deletePrsLinksId<T>(request: Request<"DELETE", string, T>, id: string) {
    return request("DELETE", bind(V1_ROUTES.deletePrsLinksId, id)); },
  async putPrsSettings<T>(request: Request<"PUT", typeof V1_ROUTES.putPrsSettings, T>) {
    return request("PUT", V1_ROUTES.putPrsSettings); },
  async postPrsWatch<T>(request: Request<"POST", typeof V1_ROUTES.postPrsWatch, T>) {
    return request("POST", V1_ROUTES.postPrsWatch); },
  async deletePrsWatchId<T>(request: Request<"DELETE", string, T>, id: string) {
    return request("DELETE", bind(V1_ROUTES.deletePrsWatchId, id)); },
  async getPrsIdCiLogs<T>(request: Request<"GET", string, T>, id: string) {
    return request("GET", bind(V1_ROUTES.getPrsIdCiLogs, id)); },
  async postPrsIdCiRerun<T>(request: Request<"POST", string, T>, id: string) {
    return request("POST", bind(V1_ROUTES.postPrsIdCiRerun, id)); },
  async getRagContents<T>(request: Request<"GET", typeof V1_ROUTES.getRagContents, T>) {
    return request("GET", V1_ROUTES.getRagContents); },
  async postRagDocument<T>(request: Request<"POST", typeof V1_ROUTES.postRagDocument, T>) {
    return request("POST", V1_ROUTES.postRagDocument); },
  async getRagEngine<T>(request: Request<"GET", typeof V1_ROUTES.getRagEngine, T>) {
    return request("GET", V1_ROUTES.getRagEngine); },
  async postRagEngine<T>(request: Request<"POST", typeof V1_ROUTES.postRagEngine, T>) {
    return request("POST", V1_ROUTES.postRagEngine); },
  async getRagPolicy<T>(request: Request<"GET", typeof V1_ROUTES.getRagPolicy, T>) {
    return request("GET", V1_ROUTES.getRagPolicy); },
  async postRagPolicy<T>(request: Request<"POST", typeof V1_ROUTES.postRagPolicy, T>) {
    return request("POST", V1_ROUTES.postRagPolicy); },
  async putRagPolicy<T>(request: Request<"PUT", typeof V1_ROUTES.putRagPolicy, T>) {
    return request("PUT", V1_ROUTES.putRagPolicy); },
  async getRagProbe<T>(request: Request<"GET", typeof V1_ROUTES.getRagProbe, T>) {
    return request("GET", V1_ROUTES.getRagProbe); },
  async getRagQuery<T>(request: Request<"GET", typeof V1_ROUTES.getRagQuery, T>) {
    return request("GET", V1_ROUTES.getRagQuery); },
  async postRagQuery<T>(request: Request<"POST", typeof V1_ROUTES.postRagQuery, T>) {
    return request("POST", V1_ROUTES.postRagQuery); },
  async getRagRebuild<T>(request: Request<"GET", typeof V1_ROUTES.getRagRebuild, T>) {
    return request("GET", V1_ROUTES.getRagRebuild); },
  async postRagRebuild<T>(request: Request<"POST", typeof V1_ROUTES.postRagRebuild, T>) {
    return request("POST", V1_ROUTES.postRagRebuild); },
  async getRagTelemetry<T>(request: Request<"GET", typeof V1_ROUTES.getRagTelemetry, T>) {
    return request("GET", V1_ROUTES.getRagTelemetry); },
  async getRagThreadsSearch<T>(request: Request<"GET", typeof V1_ROUTES.getRagThreadsSearch, T>) {
    return request("GET", V1_ROUTES.getRagThreadsSearch); },
  async postRagThreadsSearch<T>(request: Request<"POST", typeof V1_ROUTES.postRagThreadsSearch, T>) {
    return request("POST", V1_ROUTES.postRagThreadsSearch); },
  async getReady<T>(request: Request<"GET", typeof V1_ROUTES.getReady, T>) {
    return request("GET", V1_ROUTES.getReady); },
  async getRuntimeRequests<T>(request: Request<"GET", typeof V1_ROUTES.getRuntimeRequests, T>) {
    return request("GET", V1_ROUTES.getRuntimeRequests); },
  async postRuntimeRequests<T>(request: Request<"POST", typeof V1_ROUTES.postRuntimeRequests, T>) {
    return request("POST", V1_ROUTES.postRuntimeRequests); },
  async postRuntimeRequestsIdCancel<T>(request: Request<"POST", string, T>, id: string) {
    return request("POST", bind(V1_ROUTES.postRuntimeRequestsIdCancel, id)); },
  async postRuntimeRequestsIdConsume<T>(request: Request<"POST", string, T>, id: string) {
    return request("POST", bind(V1_ROUTES.postRuntimeRequestsIdConsume, id)); },
  async getSchedules<T>(request: Request<"GET", typeof V1_ROUTES.getSchedules, T>) {
    return request("GET", V1_ROUTES.getSchedules); },
  async postSchedules<T>(request: Request<"POST", typeof V1_ROUTES.postSchedules, T>) {
    return request("POST", V1_ROUTES.postSchedules); },
  async postSchedulesIdRun<T>(request: Request<"POST", string, T>, id: string) {
    return request("POST", bind(V1_ROUTES.postSchedulesIdRun, id)); },
  async getSecretsPending<T>(request: Request<"GET", typeof V1_ROUTES.getSecretsPending, T>) {
    return request("GET", V1_ROUTES.getSecretsPending); },
  async postSecretsIdCancel<T>(request: Request<"POST", string, T>, id: string) {
    return request("POST", bind(V1_ROUTES.postSecretsIdCancel, id)); },
  async postSecretsIdSubmit<T>(request: Request<"POST", string, T>, id: string) {
    return request("POST", bind(V1_ROUTES.postSecretsIdSubmit, id)); },
  async getSkills<T>(request: Request<"GET", typeof V1_ROUTES.getSkills, T>) {
    return request("GET", V1_ROUTES.getSkills); },
  async putSkills<T>(request: Request<"PUT", typeof V1_ROUTES.putSkills, T>) {
    return request("PUT", V1_ROUTES.putSkills); },
  async getStandaloneCutover<T>(request: Request<"GET", typeof V1_ROUTES.getStandaloneCutover, T>) {
    return request("GET", V1_ROUTES.getStandaloneCutover); },
  async getStatus<T>(request: Request<"GET", typeof V1_ROUTES.getStatus, T>) {
    return request("GET", V1_ROUTES.getStatus); },
  async getTailscaleStatus<T>(request: Request<"GET", typeof V1_ROUTES.getTailscaleStatus, T>) {
    return request("GET", V1_ROUTES.getTailscaleStatus); },
  async postTeamInvite<T>(request: Request<"POST", typeof V1_ROUTES.postTeamInvite, T>) {
    return request("POST", V1_ROUTES.postTeamInvite); },
  async postTeamRole<T>(request: Request<"POST", typeof V1_ROUTES.postTeamRole, T>) {
    return request("POST", V1_ROUTES.postTeamRole); },
  async getTeamRoster<T>(request: Request<"GET", typeof V1_ROUTES.getTeamRoster, T>) {
    return request("GET", V1_ROUTES.getTeamRoster); },
  async getTelemetryResources<T>(request: Request<"GET", typeof V1_ROUTES.getTelemetryResources, T>) {
    return request("GET", V1_ROUTES.getTelemetryResources); },
  async postThreads<T>(request: Request<"POST", typeof V1_ROUTES.postThreads, T>) {
    return request("POST", V1_ROUTES.postThreads); },
  async deleteThreadsId<T>(request: Request<"DELETE", string, T>, id: string) {
    return request("DELETE", bind(V1_ROUTES.deleteThreadsId, id)); },
  async patchThreadsId<T>(request: Request<"PATCH", string, T>, id: string) {
    return request("PATCH", bind(V1_ROUTES.patchThreadsId, id)); },
  async getToggles<T>(request: Request<"GET", typeof V1_ROUTES.getToggles, T>) {
    return request("GET", V1_ROUTES.getToggles); },
  async patchToggles<T>(request: Request<"PATCH", typeof V1_ROUTES.patchToggles, T>) {
    return request("PATCH", V1_ROUTES.patchToggles); },
  async postToggles<T>(request: Request<"POST", typeof V1_ROUTES.postToggles, T>) {
    return request("POST", V1_ROUTES.postToggles); },
  async getTokenEconomics<T>(request: Request<"GET", typeof V1_ROUTES.getTokenEconomics, T>) {
    return request("GET", V1_ROUTES.getTokenEconomics); },
  async postTranscribe<T>(request: Request<"POST", typeof V1_ROUTES.postTranscribe, T>) {
    return request("POST", V1_ROUTES.postTranscribe); },
  async getTurnsEvents<T>(request: Request<"GET", typeof V1_ROUTES.getTurnsEvents, T>) {
    return request("GET", V1_ROUTES.getTurnsEvents); },
  async getTurnsSettlement<T>(request: Request<"GET", typeof V1_ROUTES.getTurnsSettlement, T>) {
    return request("GET", V1_ROUTES.getTurnsSettlement); },
  async getUiTheme<T>(request: Request<"GET", typeof V1_ROUTES.getUiTheme, T>) {
    return request("GET", V1_ROUTES.getUiTheme); },
  async patchUiTheme<T>(request: Request<"PATCH", typeof V1_ROUTES.patchUiTheme, T>) {
    return request("PATCH", V1_ROUTES.patchUiTheme); },
  async postUpdaterCheck<T>(request: Request<"POST", typeof V1_ROUTES.postUpdaterCheck, T>) {
    return request("POST", V1_ROUTES.postUpdaterCheck); },
  async postUpdaterRemove<T>(request: Request<"POST", typeof V1_ROUTES.postUpdaterRemove, T>) {
    return request("POST", V1_ROUTES.postUpdaterRemove); },
  async postUpdaterRestore<T>(request: Request<"POST", typeof V1_ROUTES.postUpdaterRestore, T>) {
    return request("POST", V1_ROUTES.postUpdaterRestore); },
  async getUpdaterStatus<T>(request: Request<"GET", typeof V1_ROUTES.getUpdaterStatus, T>) {
    return request("GET", V1_ROUTES.getUpdaterStatus); },
  async getWakeInbox<T>(request: Request<"GET", typeof V1_ROUTES.getWakeInbox, T>) {
    return request("GET", V1_ROUTES.getWakeInbox); },
  async postWorktreesPrune<T>(request: Request<"POST", typeof V1_ROUTES.postWorktreesPrune, T>) {
    return request("POST", V1_ROUTES.postWorktreesPrune); },
  async getXWatch<T>(request: Request<"GET", typeof V1_ROUTES.getXWatch, T>) {
    return request("GET", V1_ROUTES.getXWatch); },
  async patchXWatch<T>(request: Request<"PATCH", typeof V1_ROUTES.patchXWatch, T>) {
    return request("PATCH", V1_ROUTES.patchXWatch); },
});
