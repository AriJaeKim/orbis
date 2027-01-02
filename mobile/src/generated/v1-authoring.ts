// GENERATED — DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
export const bind = (path: string, id: string, project = false): string => {
  const valid = project ? /^[a-z0-9][a-z0-9_-]{0,63}$/ : /^[a-zA-Z0-9_-]+$/;
  if (!id || !valid.test(id)) throw new Error(project ? "Invalid project identifier" : "Invalid resource identifier");
  return path.replace(project ? "{project_id}" : "{id}", id);
};
type Request<M, P, T> = (method: M, path: P) => Promise<T>;
export function authoringClient(V1_ROUTES: typeof import("./v1-client").V1_ROUTES) {
  return {
    async getAgentRules<T>(request: Request<"GET", typeof V1_ROUTES.getAgentRules, T>) {
      return request("GET", V1_ROUTES.getAgentRules); },
    async putAgentRules<T>(request: Request<"PUT", typeof V1_ROUTES.putAgentRules, T>) {
      return request("PUT", V1_ROUTES.putAgentRules); },
    async postApprovalsIdCheck<T>(request: Request<"POST", string, T>, id: string) {
      return request("POST", bind(V1_ROUTES.postApprovalsIdCheck, id)); },
    async postApprovalsIdRespond<T>(request: Request<"POST", string, T>, id: string) {
      return request("POST", bind(V1_ROUTES.postApprovalsIdRespond, id)); },
    async getColabPacing<T>(request: Request<"GET", typeof V1_ROUTES.getColabPacing, T>) {
      return request("GET", V1_ROUTES.getColabPacing); },
    async getColabStatus<T>(request: Request<"GET", typeof V1_ROUTES.getColabStatus, T>) {
      return request("GET", V1_ROUTES.getColabStatus); },
    async getCores<T>(request: Request<"GET", typeof V1_ROUTES.getCores, T>) {
      return request("GET", V1_ROUTES.getCores); },
    async postCores<T>(request: Request<"POST", typeof V1_ROUTES.postCores, T>) {
      return request("POST", V1_ROUTES.postCores); },
    async getCoresTemplate<T>(request: Request<"GET", typeof V1_ROUTES.getCoresTemplate, T>) {
      return request("GET", V1_ROUTES.getCoresTemplate); },
    async postCoresVerify<T>(request: Request<"POST", typeof V1_ROUTES.postCoresVerify, T>) {
      return request("POST", V1_ROUTES.postCoresVerify); },
    async deleteCoresId<T>(request: Request<"DELETE", string, T>, id: string) {
      return request("DELETE", bind(V1_ROUTES.deleteCoresId, id)); },
    async patchCoresId<T>(request: Request<"PATCH", string, T>, id: string) {
      return request("PATCH", bind(V1_ROUTES.patchCoresId, id)); },
    async postCoresIdDuplicate<T>(request: Request<"POST", string, T>, id: string) {
      return request("POST", bind(V1_ROUTES.postCoresIdDuplicate, id)); },
    async getCustomScripts<T>(request: Request<"GET", typeof V1_ROUTES.getCustomScripts, T>) {
      return request("GET", V1_ROUTES.getCustomScripts); },
    async postCustomScripts<T>(request: Request<"POST", typeof V1_ROUTES.postCustomScripts, T>) {
      return request("POST", V1_ROUTES.postCustomScripts); },
    async getCustomScriptsConfig<T>(request: Request<"GET", typeof V1_ROUTES.getCustomScriptsConfig, T>) {
      return request("GET", V1_ROUTES.getCustomScriptsConfig); },
    async getDelegationBalance<T>(request: Request<"GET", typeof V1_ROUTES.getDelegationBalance, T>) {
      return request("GET", V1_ROUTES.getDelegationBalance); },
    async putDelegationBalancePolicy<T>(request: Request<"PUT", typeof V1_ROUTES.putDelegationBalancePolicy, T>) {
      return request("PUT", V1_ROUTES.putDelegationBalancePolicy); },
    async getFeatureRequests<T>(request: Request<"GET", typeof V1_ROUTES.getFeatureRequests, T>) {
      return request("GET", V1_ROUTES.getFeatureRequests); },
    async postFeatureRequests<T>(request: Request<"POST", typeof V1_ROUTES.postFeatureRequests, T>) {
      return request("POST", V1_ROUTES.postFeatureRequests); },
    async getHarnesses<T>(request: Request<"GET", typeof V1_ROUTES.getHarnesses, T>) {
      return request("GET", V1_ROUTES.getHarnesses); },
    async postHarnesses<T>(request: Request<"POST", typeof V1_ROUTES.postHarnesses, T>) {
      return request("POST", V1_ROUTES.postHarnesses); },
    async postHookModulesToggle<T>(request: Request<"POST", typeof V1_ROUTES.postHookModulesToggle, T>) {
      return request("POST", V1_ROUTES.postHookModulesToggle); },
    async getHookTimers<T>(request: Request<"GET", typeof V1_ROUTES.getHookTimers, T>) {
      return request("GET", V1_ROUTES.getHookTimers); },
    async postHookTimers<T>(request: Request<"POST", typeof V1_ROUTES.postHookTimers, T>) {
      return request("POST", V1_ROUTES.postHookTimers); },
    async getLicense<T>(request: Request<"GET", typeof V1_ROUTES.getLicense, T>) {
      return request("GET", V1_ROUTES.getLicense); },
    async postLicenseImport<T>(request: Request<"POST", typeof V1_ROUTES.postLicenseImport, T>) {
      return request("POST", V1_ROUTES.postLicenseImport); },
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
    async postMergeTrainBuild<T>(request: Request<"POST", typeof V1_ROUTES.postMergeTrainBuild, T>) {
      return request("POST", V1_ROUTES.postMergeTrainBuild); },
    async postMergeTrainPlan<T>(request: Request<"POST", typeof V1_ROUTES.postMergeTrainPlan, T>) {
      return request("POST", V1_ROUTES.postMergeTrainPlan); },
    async getModelsDrift<T>(request: Request<"GET", typeof V1_ROUTES.getModelsDrift, T>) {
      return request("GET", V1_ROUTES.getModelsDrift); },
    async getModelsDriftCatalog<T>(request: Request<"GET", typeof V1_ROUTES.getModelsDriftCatalog, T>) {
      return request("GET", V1_ROUTES.getModelsDriftCatalog); },
    async postModelsDriftCatalogAck<T>(request: Request<"POST", typeof V1_ROUTES.postModelsDriftCatalogAck, T>) {
      return request("POST", V1_ROUTES.postModelsDriftCatalogAck); },
    async patchModelsDriftConfig<T>(request: Request<"PATCH", typeof V1_ROUTES.patchModelsDriftConfig, T>) {
      return request("PATCH", V1_ROUTES.patchModelsDriftConfig); },
    async postModelsDriftOutcome<T>(request: Request<"POST", typeof V1_ROUTES.postModelsDriftOutcome, T>) {
      return request("POST", V1_ROUTES.postModelsDriftOutcome); },
    async postPreviewFetch<T>(request: Request<"POST", typeof V1_ROUTES.postPreviewFetch, T>) {
      return request("POST", V1_ROUTES.postPreviewFetch); },
    async postPreviewHtmlPrepare<T>(request: Request<"POST", typeof V1_ROUTES.postPreviewHtmlPrepare, T>) {
      return request("POST", V1_ROUTES.postPreviewHtmlPrepare); },
    async postPreviewSnapshot<T>(request: Request<"POST", typeof V1_ROUTES.postPreviewSnapshot, T>) {
      return request("POST", V1_ROUTES.postPreviewSnapshot); },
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
    async getPromptBudget<T>(request: Request<"GET", typeof V1_ROUTES.getPromptBudget, T>) {
      return request("GET", V1_ROUTES.getPromptBudget); },
    async getPromptHistory<T>(request: Request<"GET", typeof V1_ROUTES.getPromptHistory, T>) {
      return request("GET", V1_ROUTES.getPromptHistory); },
    async getPromptSteer<T>(request: Request<"GET", typeof V1_ROUTES.getPromptSteer, T>) {
      return request("GET", V1_ROUTES.getPromptSteer); },
    async postPromptSteer<T>(request: Request<"POST", typeof V1_ROUTES.postPromptSteer, T>) {
      return request("POST", V1_ROUTES.postPromptSteer); },
    async getPromptTrace<T>(request: Request<"GET", typeof V1_ROUTES.getPromptTrace, T>) {
      return request("GET", V1_ROUTES.getPromptTrace); },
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
    async postPrsIdCiHealRecordFailure<T>(request: Request<"POST", string, T>, id: string) {
      return request("POST", bind(V1_ROUTES.postPrsIdCiHealRecordFailure, id)); },
    async postPrsIdCiHealVerify<T>(request: Request<"POST", string, T>, id: string) {
      return request("POST", bind(V1_ROUTES.postPrsIdCiHealVerify, id)); },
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
    async getSkills<T>(request: Request<"GET", typeof V1_ROUTES.getSkills, T>) {
      return request("GET", V1_ROUTES.getSkills); },
    async putSkills<T>(request: Request<"PUT", typeof V1_ROUTES.putSkills, T>) {
      return request("PUT", V1_ROUTES.putSkills); },
    async deleteTraces<T>(request: Request<"DELETE", typeof V1_ROUTES.deleteTraces, T>) {
      return request("DELETE", V1_ROUTES.deleteTraces); },
    async getTraces<T>(request: Request<"GET", typeof V1_ROUTES.getTraces, T>) {
      return request("GET", V1_ROUTES.getTraces); },
    async getTracesPolicy<T>(request: Request<"GET", typeof V1_ROUTES.getTracesPolicy, T>) {
      return request("GET", V1_ROUTES.getTracesPolicy); },
    async putTracesPolicy<T>(request: Request<"PUT", typeof V1_ROUTES.putTracesPolicy, T>) {
      return request("PUT", V1_ROUTES.putTracesPolicy); },
    async getTracesId<T>(request: Request<"GET", string, T>, id: string) {
      return request("GET", bind(V1_ROUTES.getTracesId, id)); },
    async getXWatch<T>(request: Request<"GET", typeof V1_ROUTES.getXWatch, T>) {
      return request("GET", V1_ROUTES.getXWatch); },
    async patchXWatch<T>(request: Request<"PATCH", typeof V1_ROUTES.patchXWatch, T>) {
      return request("PATCH", V1_ROUTES.patchXWatch); },
  };
}
