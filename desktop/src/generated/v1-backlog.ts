// GENERATED — DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
import type { BacklogItem } from "./v1-work";
export type BacklogDismissal = {
  reason: string;
};
export type BacklogHeartbeatResponse = {
  expires_at: string;
  id: string;
  ok: boolean;
};
export type BacklogLeaseConflict = {
  claimed_by_host?: string | null;
  error: string;
  expires_at?: string | null;
  id?: string | null;
  status?: string | null;
  worker_id?: string | null;
};
export type BacklogLeaseEnded = {
  item: BacklogItem;
  ok: boolean;
};
export type BacklogLeaseResponse = {
  claimed_by_host: string;
  expires_at: string;
  item: BacklogItem;
  lease_id: string;
  ok: boolean;
  worker_id: string;
};
export type BacklogMutationResponse = {
  backlogged?: boolean | null;
  id: string;
  item?: BacklogItem | null;
  ok: boolean;
};
export type BacklogPromotion = {
  priority?: string | null;
};
export type BacklogProposal = {
  dedupe_key?: string | null;
  description?: string | null;
  file_scope?: Array<string>;
  priority?: string | null;
  project?: string | null;
  routine?: boolean | null;
  source: string;
  tags?: Array<string> | null;
  title: string;
};
export type BacklogProposalResponse = {
  deduped: boolean;
  existing_id?: string | null;
  existing_status?: string | null;
  item: BacklogItem;
  ok: boolean;
};
export type BacklogReviewResponse = {
  item: BacklogItem;
  ok: boolean;
};
export type ClaimBacklogRequest = {
  host_id?: string | null;
  lease_ttl_s?: number | null;
  worker_id: string;
};
export type ClaimNextBacklogRequest = {
  host_id?: string | null;
  lease_ttl_s?: number | null;
  project_id?: string | null;
  slice_id?: string | null;
  worker_id: string;
};
export type CompleteBacklogRequest = {
  head_sha?: string | null;
  lease_id: string;
  pr_url?: string | null;
};
export type HeartbeatBacklogRequest = {
  extend_ttl_s?: number | null;
  lease_id: string;
};
export type ReleaseBacklogRequest = {
  force?: boolean;
  lease_id?: string | null;
};
export type SliceChild = {
  file_scope?: Array<string>;
  notes?: string | null;
  priority?: string | null;
  title: string;
};
export type SplitSliceRequest = {
  children: Array<SliceChild>;
  parent_id?: string | null;
  project_id?: string | null;
  slice_id?: string | null;
};
export type SplitSliceResponse = {
  items: Array<BacklogItem>;
  ok: boolean;
  parent_id?: string | null;
  slice_id: string;
};

type Request<M, P, T> = (method: M, path: P) => Promise<T>;
export function backlogClient(V1_ROUTES: typeof import("./v1-client").V1_ROUTES, bind: (path: string, id: string) => string) {
  return {
    async postBacklog<T>(request: Request<"POST", typeof V1_ROUTES.postBacklog, T>) {
      return request("POST", V1_ROUTES.postBacklog); },
    async postBacklogClaimNext<T>(request: Request<"POST", typeof V1_ROUTES.postBacklogClaimNext, T>) {
      return request("POST", V1_ROUTES.postBacklogClaimNext); },
    async postBacklogPropose<T>(request: Request<"POST", typeof V1_ROUTES.postBacklogPropose, T>) {
      return request("POST", V1_ROUTES.postBacklogPropose); },
    async postBacklogSplitSlice<T>(request: Request<"POST", typeof V1_ROUTES.postBacklogSplitSlice, T>) {
      return request("POST", V1_ROUTES.postBacklogSplitSlice); },
    async getBacklogStatusSummary<T>(request: Request<"GET", typeof V1_ROUTES.getBacklogStatusSummary, T>) {
      return request("GET", V1_ROUTES.getBacklogStatusSummary); },
    async postBacklogIdClaim<T>(request: Request<"POST", string, T>, id: string) {
      return request("POST", bind(V1_ROUTES.postBacklogIdClaim, id)); },
    async postBacklogIdClose<T>(request: Request<"POST", string, T>, id: string) {
      return request("POST", bind(V1_ROUTES.postBacklogIdClose, id)); },
    async postBacklogIdComplete<T>(request: Request<"POST", string, T>, id: string) {
      return request("POST", bind(V1_ROUTES.postBacklogIdComplete, id)); },
    async postBacklogIdDismiss<T>(request: Request<"POST", string, T>, id: string) {
      return request("POST", bind(V1_ROUTES.postBacklogIdDismiss, id)); },
    async postBacklogIdHeartbeat<T>(request: Request<"POST", string, T>, id: string) {
      return request("POST", bind(V1_ROUTES.postBacklogIdHeartbeat, id)); },
    async postBacklogIdPromote<T>(request: Request<"POST", string, T>, id: string) {
      return request("POST", bind(V1_ROUTES.postBacklogIdPromote, id)); },
  };
}
