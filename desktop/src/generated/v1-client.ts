// GENERATED — DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
export const V1_ROUTES = Object.freeze({
  postAuthLogout: "/v1/auth/logout",
  getBacklog: "/v1/backlog",
  postBacklog: "/v1/backlog",
  getBacklogStatusSummary: "/v1/backlog/status-summary",
  getCapabilities: "/v1/capabilities",
  getCoachLessons: "/v1/coach/lessons",
  postCoachTick: "/v1/coach/tick",
  getColabPacing: "/v1/colab/pacing",
  getColabStatus: "/v1/colab/status",
  getCustomScripts: "/v1/custom-scripts",
  postCustomScripts: "/v1/custom-scripts",
  getCutoverReadiness: "/v1/cutover/readiness",
  getDashboardSnapshot: "/v1/dashboard/snapshot",
  getDelegates: "/v1/delegates",
  postDelegates: "/v1/delegates",
  postDispatchEvaluate: "/v1/dispatch/evaluate",
  getFeatureRequests: "/v1/feature-requests",
  postFeatureRequests: "/v1/feature-requests",
  getFilePolicy: "/v1/file-policy",
  postFilePolicy: "/v1/file-policy",
  getHealth: "/v1/health",
  getHookTimers: "/v1/hook-timers",
  postHookTimers: "/v1/hook-timers",
  getIntegrationsT3: "/v1/integrations/t3",
  getLive: "/v1/live",
  getLoopsCatalog: "/v1/loops/catalog",
  getMemoryFiles: "/v1/memory-files",
  getModelsCatalog: "/v1/models/catalog",
  getModelsRegistry: "/v1/models/registry",
  getPacing: "/v1/pacing",
  getProviders: "/v1/providers",
  getProvidersAuth: "/v1/providers/auth",
  getPrs: "/v1/prs",
  postPrsWatch: "/v1/prs/watch",
  getRagQuery: "/v1/rag/query",
  postRagQuery: "/v1/rag/query",
  getReady: "/v1/ready",
  getSchedules: "/v1/schedules",
  postSchedules: "/v1/schedules",
  getStandaloneCutover: "/v1/standalone/cutover",
  getStatus: "/v1/status",
  getTelemetryResources: "/v1/telemetry/resources",
  getThreads: "/v1/threads",
  postThreads: "/v1/threads",
  getToggles: "/v1/toggles",
  patchToggles: "/v1/toggles",
  postToggles: "/v1/toggles",
  getTokenEconomics: "/v1/token-economics",
  getWakeInbox: "/v1/wake/inbox",
  postWorktreesPrune: "/v1/worktrees/prune",
} as const);

// The contract has no payload schemas. Callers own auth, body encoding and response validation.
type Request<M, P, T> = (method: M, path: P) => Promise<T>;

export const V1_CLIENT = Object.freeze({
  async postAuthLogout<T>(request: Request<"POST", typeof V1_ROUTES.postAuthLogout, T>) {
    return request("POST", V1_ROUTES.postAuthLogout);
  },
  async getBacklog<T>(request: Request<"GET", typeof V1_ROUTES.getBacklog, T>) {
    return request("GET", V1_ROUTES.getBacklog);
  },
  async postBacklog<T>(request: Request<"POST", typeof V1_ROUTES.postBacklog, T>) {
    return request("POST", V1_ROUTES.postBacklog);
  },
  async getBacklogStatusSummary<T>(request: Request<"GET", typeof V1_ROUTES.getBacklogStatusSummary, T>) {
    return request("GET", V1_ROUTES.getBacklogStatusSummary);
  },
  async getCapabilities<T>(request: Request<"GET", typeof V1_ROUTES.getCapabilities, T>) {
    return request("GET", V1_ROUTES.getCapabilities);
  },
  async getCoachLessons<T>(request: Request<"GET", typeof V1_ROUTES.getCoachLessons, T>) {
    return request("GET", V1_ROUTES.getCoachLessons);
  },
  async postCoachTick<T>(request: Request<"POST", typeof V1_ROUTES.postCoachTick, T>) {
    return request("POST", V1_ROUTES.postCoachTick);
  },
  async getColabPacing<T>(request: Request<"GET", typeof V1_ROUTES.getColabPacing, T>) {
    return request("GET", V1_ROUTES.getColabPacing);
  },
  async getColabStatus<T>(request: Request<"GET", typeof V1_ROUTES.getColabStatus, T>) {
    return request("GET", V1_ROUTES.getColabStatus);
  },
  async getCustomScripts<T>(request: Request<"GET", typeof V1_ROUTES.getCustomScripts, T>) {
    return request("GET", V1_ROUTES.getCustomScripts);
  },
  async postCustomScripts<T>(request: Request<"POST", typeof V1_ROUTES.postCustomScripts, T>) {
    return request("POST", V1_ROUTES.postCustomScripts);
  },
  async getCutoverReadiness<T>(request: Request<"GET", typeof V1_ROUTES.getCutoverReadiness, T>) {
    return request("GET", V1_ROUTES.getCutoverReadiness);
  },
  async getDashboardSnapshot<T>(request: Request<"GET", typeof V1_ROUTES.getDashboardSnapshot, T>) {
    return request("GET", V1_ROUTES.getDashboardSnapshot);
  },
  async getDelegates<T>(request: Request<"GET", typeof V1_ROUTES.getDelegates, T>) {
    return request("GET", V1_ROUTES.getDelegates);
  },
  async postDelegates<T>(request: Request<"POST", typeof V1_ROUTES.postDelegates, T>) {
    return request("POST", V1_ROUTES.postDelegates);
  },
  async postDispatchEvaluate<T>(request: Request<"POST", typeof V1_ROUTES.postDispatchEvaluate, T>) {
    return request("POST", V1_ROUTES.postDispatchEvaluate);
  },
  async getFeatureRequests<T>(request: Request<"GET", typeof V1_ROUTES.getFeatureRequests, T>) {
    return request("GET", V1_ROUTES.getFeatureRequests);
  },
  async postFeatureRequests<T>(request: Request<"POST", typeof V1_ROUTES.postFeatureRequests, T>) {
    return request("POST", V1_ROUTES.postFeatureRequests);
  },
  async getFilePolicy<T>(request: Request<"GET", typeof V1_ROUTES.getFilePolicy, T>) {
    return request("GET", V1_ROUTES.getFilePolicy);
  },
  async postFilePolicy<T>(request: Request<"POST", typeof V1_ROUTES.postFilePolicy, T>) {
    return request("POST", V1_ROUTES.postFilePolicy);
  },
  async getHealth<T>(request: Request<"GET", typeof V1_ROUTES.getHealth, T>) {
    return request("GET", V1_ROUTES.getHealth);
  },
  async getHookTimers<T>(request: Request<"GET", typeof V1_ROUTES.getHookTimers, T>) {
    return request("GET", V1_ROUTES.getHookTimers);
  },
  async postHookTimers<T>(request: Request<"POST", typeof V1_ROUTES.postHookTimers, T>) {
    return request("POST", V1_ROUTES.postHookTimers);
  },
  async getIntegrationsT3<T>(request: Request<"GET", typeof V1_ROUTES.getIntegrationsT3, T>) {
    return request("GET", V1_ROUTES.getIntegrationsT3);
  },
  async getLive<T>(request: Request<"GET", typeof V1_ROUTES.getLive, T>) {
    return request("GET", V1_ROUTES.getLive);
  },
  async getLoopsCatalog<T>(request: Request<"GET", typeof V1_ROUTES.getLoopsCatalog, T>) {
    return request("GET", V1_ROUTES.getLoopsCatalog);
  },
  async getMemoryFiles<T>(request: Request<"GET", typeof V1_ROUTES.getMemoryFiles, T>) {
    return request("GET", V1_ROUTES.getMemoryFiles);
  },
  async getModelsCatalog<T>(request: Request<"GET", typeof V1_ROUTES.getModelsCatalog, T>) {
    return request("GET", V1_ROUTES.getModelsCatalog);
  },
  async getModelsRegistry<T>(request: Request<"GET", typeof V1_ROUTES.getModelsRegistry, T>) {
    return request("GET", V1_ROUTES.getModelsRegistry);
  },
  async getPacing<T>(request: Request<"GET", typeof V1_ROUTES.getPacing, T>) {
    return request("GET", V1_ROUTES.getPacing);
  },
  async getProviders<T>(request: Request<"GET", typeof V1_ROUTES.getProviders, T>) {
    return request("GET", V1_ROUTES.getProviders);
  },
  async getProvidersAuth<T>(request: Request<"GET", typeof V1_ROUTES.getProvidersAuth, T>) {
    return request("GET", V1_ROUTES.getProvidersAuth);
  },
  async getPrs<T>(request: Request<"GET", typeof V1_ROUTES.getPrs, T>) {
    return request("GET", V1_ROUTES.getPrs);
  },
  async postPrsWatch<T>(request: Request<"POST", typeof V1_ROUTES.postPrsWatch, T>) {
    return request("POST", V1_ROUTES.postPrsWatch);
  },
  async getRagQuery<T>(request: Request<"GET", typeof V1_ROUTES.getRagQuery, T>) {
    return request("GET", V1_ROUTES.getRagQuery);
  },
  async postRagQuery<T>(request: Request<"POST", typeof V1_ROUTES.postRagQuery, T>) {
    return request("POST", V1_ROUTES.postRagQuery);
  },
  async getReady<T>(request: Request<"GET", typeof V1_ROUTES.getReady, T>) {
    return request("GET", V1_ROUTES.getReady);
  },
  async getSchedules<T>(request: Request<"GET", typeof V1_ROUTES.getSchedules, T>) {
    return request("GET", V1_ROUTES.getSchedules);
  },
  async postSchedules<T>(request: Request<"POST", typeof V1_ROUTES.postSchedules, T>) {
    return request("POST", V1_ROUTES.postSchedules);
  },
  async getStandaloneCutover<T>(request: Request<"GET", typeof V1_ROUTES.getStandaloneCutover, T>) {
    return request("GET", V1_ROUTES.getStandaloneCutover);
  },
  async getStatus<T>(request: Request<"GET", typeof V1_ROUTES.getStatus, T>) {
    return request("GET", V1_ROUTES.getStatus);
  },
  async getTelemetryResources<T>(request: Request<"GET", typeof V1_ROUTES.getTelemetryResources, T>) {
    return request("GET", V1_ROUTES.getTelemetryResources);
  },
  async getThreads<T>(request: Request<"GET", typeof V1_ROUTES.getThreads, T>) {
    return request("GET", V1_ROUTES.getThreads);
  },
  async postThreads<T>(request: Request<"POST", typeof V1_ROUTES.postThreads, T>) {
    return request("POST", V1_ROUTES.postThreads);
  },
  async getToggles<T>(request: Request<"GET", typeof V1_ROUTES.getToggles, T>) {
    return request("GET", V1_ROUTES.getToggles);
  },
  async patchToggles<T>(request: Request<"PATCH", typeof V1_ROUTES.patchToggles, T>) {
    return request("PATCH", V1_ROUTES.patchToggles);
  },
  async postToggles<T>(request: Request<"POST", typeof V1_ROUTES.postToggles, T>) {
    return request("POST", V1_ROUTES.postToggles);
  },
  async getTokenEconomics<T>(request: Request<"GET", typeof V1_ROUTES.getTokenEconomics, T>) {
    return request("GET", V1_ROUTES.getTokenEconomics);
  },
  async getWakeInbox<T>(request: Request<"GET", typeof V1_ROUTES.getWakeInbox, T>) {
    return request("GET", V1_ROUTES.getWakeInbox);
  },
  async postWorktreesPrune<T>(request: Request<"POST", typeof V1_ROUTES.postWorktreesPrune, T>) {
    return request("POST", V1_ROUTES.postWorktreesPrune);
  },
});
