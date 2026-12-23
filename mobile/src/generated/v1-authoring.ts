// GENERATED — DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
type Request<M, P, T> = (method: M, path: P) => Promise<T>;
export function authoringClient(V1_ROUTES: typeof import("./v1-client").V1_ROUTES,
  bind: (path: string, id: string, project?: boolean) => string) {
  return {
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
  };
}
