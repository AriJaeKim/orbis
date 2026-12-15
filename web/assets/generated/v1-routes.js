// GENERATED — DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
export const V1_ROUTES = Object.freeze({
  postAttachments: "/v1/attachments",
  getBacklog: "/v1/backlog",
  postBacklog: "/v1/backlog",
  getBacklogStatusSummary: "/v1/backlog/status-summary",
  getCapabilities: "/v1/capabilities",
  getColabPacing: "/v1/colab/pacing",
  getColabStatus: "/v1/colab/status",
  getDashboardSnapshot: "/v1/dashboard/snapshot",
  getDelegates: "/v1/delegates",
  postDelegates: "/v1/delegates",
  getFleetPeers: "/v1/fleet/peers",
  getHealth: "/v1/health",
  getLive: "/v1/live",
  getLoopsCatalog: "/v1/loops/catalog",
  getModelsCatalog: "/v1/models/catalog",
  getModelsRegistry: "/v1/models/registry",
  getPacing: "/v1/pacing",
  getProviders: "/v1/providers",
  getProvidersAuth: "/v1/providers/auth",
  getPrs: "/v1/prs",
  postPrsWatch: "/v1/prs/watch",
  getReady: "/v1/ready",
  getSchedules: "/v1/schedules",
  postSchedules: "/v1/schedules",
  getStatus: "/v1/status",
  getTelemetryResources: "/v1/telemetry/resources",
  getThreads: "/v1/threads",
  postThreads: "/v1/threads",
  getToggles: "/v1/toggles",
  patchToggles: "/v1/toggles",
  postToggles: "/v1/toggles",
  getTokenEconomics: "/v1/token-economics",
  postTranscribe: "/v1/transcribe",
  getWakeInbox: "/v1/wake/inbox",
});

/** @param {keyof typeof V1_ROUTES} operation */
export function v1Route(operation) {
  return V1_ROUTES[operation];
}
