// GENERATED — DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
export type BgeModelAvailability = {
  mode: string;
  model_dir?: string | null;
  model_file_present: boolean;
  ort_runtime_present: boolean;
  ready: boolean;
  setup_hint?: string | null;
  tokenizer_file_present: boolean;
};
export type CreateProjectMemory = {
  category: string;
  commit_sha?: string | null;
  content: string;
  evidence_ref?: string | null;
  key: string;
  pinned?: boolean;
};
export type ExternalRagAdapter = "generic" | "qdrant" | "chroma";
export type ExternalRagProbeResult = {
  adapter: ExternalRagAdapter;
  error?: string | null;
  latency_ms: number;
  reachable: boolean;
  status_code?: number | null;
};
export type PatchProjectMemory = {
  category?: string;
  commit_sha?: string | null;
  content?: string;
  evidence_ref?: string | null;
  expected_updated_at_ms?: number;
  key?: string;
  pinned?: boolean;
} & (
  { "category": string }
  | { "commit_sha": string | null }
  | { "content": string }
  | { "evidence_ref": string | null }
  | { "expected_updated_at_ms": number }
  | { "key": string }
  | { "pinned": boolean }
);
export type ProjectMemory = {
  category: string;
  commit_sha?: string | null;
  content: string;
  created_at_ms: number;
  evidence_ref?: string | null;
  id: string;
  key: string;
  pinned: boolean;
  project_id: string;
  updated_at_ms: number;
};
export type ProjectMemoryDeleted = {
  ok: boolean;
};
export type ProjectMemoryList = {
  memories: Array<ProjectMemory>;
};
export type ProjectMemoryResponse = {
  memory: ProjectMemory;
};
export type RagEngineConfig = {
  bge_model_dir?: string | null;
  engine: RagEngineType;
  external_adapter?: ExternalRagAdapter | null;
  external_api_key_env?: string | null;
  external_collection?: string | null;
  external_timeout_ms?: number | null;
  external_url?: string | null;
  schema_version: number;
  send_local_bge_query_vector?: boolean;
  updated_at_ms: number;
};
export type RagEngineOption = {
  description: string;
  id: RagEngineType;
  is_default: boolean;
  label: string;
  requires_url: boolean;
};
export type RagEngineResponse = {
  bge_model_dir?: string | null;
  bge_status?: BgeModelAvailability | null;
  choices: Array<RagEngineOption>;
  config: RagEngineConfig;
  engine: RagEngineType;
  external_adapter?: ExternalRagAdapter | null;
  external_api_key_env?: string | null;
  external_collection?: string | null;
  external_health?: ExternalRagProbeResult | null;
  external_timeout_ms?: number | null;
  external_url?: string | null;
  schema_version: number;
  send_local_bge_query_vector?: boolean;
  updated_at_ms: number;
};
export type RagEngineType = "hybrid_bge_small" | "binary_compact_1bit" | "fts5_keyword_only" | "external_http" | "tree_index" | "hybrid" | "off";
export type RagEngineUpdate = {
  bge_model_dir?: string | null;
  engine: RagEngineType;
  external_adapter?: ExternalRagAdapter | null;
  external_api_key_env?: string | null;
  external_collection?: string | null;
  external_timeout_ms?: number | null;
  external_url?: string | null;
  send_local_bge_query_vector?: boolean | null;
};
export type RagEngineUpdated = {
  bge_model_dir?: string | null;
  bge_status?: BgeModelAvailability | null;
  choices: Array<RagEngineOption>;
  config: RagEngineConfig;
  engine: RagEngineType;
  external_adapter?: ExternalRagAdapter | null;
  external_api_key_env?: string | null;
  external_collection?: string | null;
  external_health?: ExternalRagProbeResult | null;
  external_timeout_ms?: number | null;
  external_url?: string | null;
  ok: boolean;
  schema_version: number;
  send_local_bge_query_vector?: boolean;
  updated_at_ms: number;
};
