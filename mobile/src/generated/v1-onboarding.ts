// GENERATED — DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
export type ClientHealth = {
  checked: number;
  client: string;
  error?: string | null;
  exists: boolean;
  file: string;
  findings: number;
  scope: Scope;
  status: Health;
};
export type DoctorCli = {
  id: string;
  label: string;
  status: string;
};
export type DoctorDaemon = {
  environment: string;
  snapshot: string;
  status: string;
  version: string;
};
export type DoctorResource = {
  available_bytes?: number | null;
  status: string;
  total_bytes?: number | null;
  used_percent?: number | null;
};
export type DoctorResponse = {
  daemon: DoctorDaemon;
  disk: DoctorResource;
  memory: DoctorResource;
  os: string;
  provider_clis: Array<DoctorCli>;
  schema_version: number;
};
export type Finding = {
  client: string;
  event: string;
  field: string;
  file: string;
  group?: string | null;
  issue: Issue;
  path: string;
  repair_target?: string | null;
  scope: Scope;
};
export type Health = "healthy" | "degraded" | "broken";
export type HealthReport = {
  advisories: Array<Finding>;
  canonical_hooks_dir: string;
  canonical_hooks_dir_exists: boolean;
  clients: Array<ClientHealth>;
  commands_checked: number;
  findings: Array<Finding>;
  ok: boolean;
  schema_version: number;
  skill_dir: string;
  status: Health;
};
export type HookRepairRequest = {
  apply?: boolean;
};
export type Issue = "ephemeral_worktree" | "outside_canonical" | "missing";
export type PairingApproveRequest = {
  grant_id: string;
  remember?: boolean | null;
};
export type PairingApproved = {
  expires_at?: number | null;
  origin: string;
  remembered: boolean;
  session_id: string;
  token: string;
};
export type PairingBeginRequest = {
  origin: string;
  remember?: boolean;
};
export type PairingDisconnectRequest = {
  session_id?: string | null;
};
export type PairingDisconnected = {
  disconnected: boolean;
};
export type PairingGrant = {
  expires_at: number;
  grant_id: string;
  origin: string;
  remember: boolean;
};
export type PairingSession = {
  created_at: number;
  expires_at?: number | null;
  origin: string;
  remembered: boolean;
  session_id: string;
};
export type PairingSessions = {
  pending: Array<PairingGrant>;
  sessions: Array<PairingSession>;
};
export type RepairChange = {
  client: string;
  event: string;
  field: string;
  file: string;
  from: string;
  group?: string | null;
  to: string;
};
export type RepairError = {
  error: string;
  file: string;
};
export type RepairReport = {
  applied: boolean;
  backups: Array<string>;
  changes: Array<RepairChange>;
  errors: Array<RepairError>;
  files_changed: number;
  health: HealthReport;
  unrepairable: Array<Unrepairable>;
};
export type Scope = "host" | "t3_provider";
export type Unrepairable = {
  client: string;
  event: string;
  field: string;
  file: string;
  group?: string | null;
  issues: Array<Issue>;
  path: string;
  reason: string;
};
