// GENERATED â€” DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
export type CreateProjectMemory = {
  category: string;
  commit_sha?: string | null;
  content: string;
  evidence_ref?: string | null;
  key: string;
  pinned?: boolean;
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
