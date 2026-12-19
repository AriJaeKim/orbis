// GENERATED — DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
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
