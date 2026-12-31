// Shared data for the setup tests: one computer that can run Claude, linked to "studio".
import { vi } from "vitest";
import type { OnboardingDiscovery, OnboardingPlan, OnboardingReceipt, PeerReadinessView } from "../../generated/v1-contract";
import type { PeerOnboardingClient } from "./peerOnboardingClient";

export const REPO = "github.com/example/app";

export function discovery(patch: Partial<OnboardingDiscovery> = {}): OnboardingDiscovery {
  return {
    schema_version: 1, host: "desk-1", state: "unconfigured", revision: "r1", reasons: [], role: null, incoming: null,
    identities: [{ node_id: "studio", eligible: true, pinned: true, reasons: [], schedules_allowed: true, services_allowed: true }],
    projects: [],
    roots: [
      { name: "app", repo: REPO, linked_worktree: false, reasons: [] },
      { name: "notes", linked_worktree: false, reasons: ["repository_unavailable"] },
    ],
    providers: [{
      provider: "claude", instance: "claude-main", catalog_id: "claude", admitted: true, authenticated: null, installed: true,
      local_eligible: true, remote_eligible: false, policy_allowed: true, transport_ready: true,
      reasons: ["provider_auth_unknown"], models: [{ id: "model-a", label: "Model A", retired: false }],
    }],
    runners: [{ id: "claude", name: "Claude", kind: "builtin", enabled: true, installed: true, reasons: [], remote_eligible: true }],
    ...patch,
  };
}

export function plan(patch: Partial<OnboardingPlan> = {}): OnboardingPlan {
  return {
    schema_version: 1, host: "desk-1", revision: "r1", plan_hash: "hash-1", unchanged: false,
    desired: { schema_version: 1, role: "local_only", runners: [], projects: [], incoming: { allow: false } },
    projects: [], changes: [{ action: "set", section: "role", value: "local_only" }],
    audience: [], confirmations: [], blockers: [],
    ...patch,
  };
}

export function receipt(patch: Partial<OnboardingReceipt> = {}): OnboardingReceipt {
  return {
    schema_version: 1, status: "applied", host: "desk-1", plan_hash: "hash-1", policy_revision: 1, role: "local_only",
    state: "active", projects: [], drift: [], sender_verification_pending: false,
    ...patch,
  };
}

export function readiness(): PeerReadinessView {
  return {
    schema_version: 1,
    peers: [{
      node_id: "studio", status: "online", results: true, capacity: null, models: {},
      agents: [{ provider: "codex", models: ["model-b"] }],
      runs: [{ id: "run-1", provider: "gemini", model: "model-c", parent_thread_id: "t0", state: "completed", updated_at: "2026-01-01T00:00:00Z" }],
      projects: [{ id: "app", name: "App", repo_tag: REPO }],
    }],
  } as PeerReadinessView;
}

export function fakeClient(patch: Partial<PeerOnboardingClient> = {}) {
  return {
    discover: vi.fn(async () => discovery()),
    plan: vi.fn(async (desired) => plan({ desired })),
    apply: vi.fn(async () => receipt()),
    verify: vi.fn(async (request) => ({
      schema_version: 1, eligible: true, receiver_checked: true, launched: false, blockers: [], checked_at: 1_760_000_000,
      version: "1", target_node: request.target_node, provider: request.provider, model: request.model,
    })),
    readiness: vi.fn(async () => readiness()),
    probe: vi.fn(async () => ({})),
    syncStatus: vi.fn(async () => "off"),
    threads: vi.fn(async () => [{ id: "t1", title: "Main thread" }]),
    ...patch,
  } as PeerOnboardingClient;
}
