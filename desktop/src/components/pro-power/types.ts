// Types for Commercial Fleet Watch Desktop — Slice 7: Pro Operator Power Suite.

export const PRO_POWER_STORAGE_KEY = "fw_desktop_pro_power_v1";

export type SweeperItemKind = "worktree" | "build_cache" | "temp_dir" | "junction";

export interface SweeperCandidate {
  id: string;
  label: string;
  path: string;
  kind: SweeperItemKind;
  reclaimableGb: number | null;
  protected: boolean;
  protectionReason?: string;
  isJunction?: boolean;
  isActiveWorktree?: boolean;
}

export interface StorageSweeperTelemetry {
  diskFreeGb: number | null;
  staleMergedWorktreesCount: number | null;
  idleWorktreesCount?: number | null;
  idleBuildCacheGb: number | null;
  candidates: SweeperCandidate[];
  asOfIso: string | null;
}

export type SweeperExecutionMode = "host" | "simulated_preview";

export interface SweeperDryRunPreview {
  previewId: string;
  previewHash: string;
  executionMode: SweeperExecutionMode;
  scannedAtIso: string;
  protectedItems: SweeperCandidate[];
  safeToPruneItems: SweeperCandidate[];
  totalReclaimableGb: number | null;
  junctionsSkipped: number | null;
  activeWorktreesProtected: number;
}

export interface SweeperPruneOutcome {
  executionMode: SweeperExecutionMode;
  previewId: string;
  previewHash: string;
  prunedAtIso: string;
  prunedIds: string[];
  prunedCount: number;
  reclaimedGb: number | null;
  protectedPreservedCount: number;
  junctionGuardPassed: boolean;
}

export type AirGapDispatcherStatus =
  | "disabled"
  | "draft_pending"
  | "enforced"
  | "rejected"
  | "disable_pending"
  | "disable_failed";

export interface AirGapDispatcherReceipt {
  confirmedAtIso: string;
  enforced: boolean;
  dispatcherId: string;
  detail?: string;
}

export interface AutonomyTick {
  id: string;
  label: string;
  cadence: string;
  enabled: boolean;
  description: string;
}

export interface QuietHoursConfig {
  enabled: boolean;
  startTime: string; // HH:MM (24h), default "22:00"
  endTime: string; // HH:MM (24h), default "07:00"
  silentLogOnly: boolean;
}

export interface CircuitBreakerConfig {
  maxConsecutiveFailures: number; // 1..10
  ramAbortCeilingPct: number; // 75..95
  providerWeeklyCapFloorPct: number; // 5..50
}

export interface ProviderBurnSummary {
  provider: "Claude" | "Codex" | "Gemini";
  verified: boolean;
  burnPct: number | null;
  cacheHitPct: number | null;
  tokensSaved: number | null;
  fiveHourResetIso: string | null;
  sevenDayResetIso: string | null;
  note?: string;
}

export interface TokenEfficiencyTelemetry {
  warmCacheHitPct: number | null;
  estimatedTokensSavedCompaction: number | null;
  estimatedTokensSavedLeanMcp: number | null;
  providers: ProviderBurnSummary[];
  asOfIso: string | null;
}

export type RollbackVerificationStatus = "host_verified" | "host_rejected" | "simulation_preview";

export interface RollbackHostVerificationReceipt {
  receiptId: string;
  verifiedAtIso: string;
  targetSnapshotId: string;
  targetBuildSha: string;
  verifiedArchiveSha256: string;
  trustedManifestSha256: string;
  archiveBytesMatchedManifest: boolean;
  stagedBuildConfirmed: boolean;
  issuer: string;
}

export interface RollbackSnapshot {
  id: string;
  buildSha: string;
  archiveTimestampIso: string;
  archiveSha256: string | null;
  verified: boolean;
  source?: "host" | "simulation";
  hostReceipt?: RollbackHostVerificationReceipt | null;
  label: string;
}

export interface RollbackDryRunResult {
  checkedAtIso: string;
  targetSnapshotId: string;
  targetBuildSha: string;
  archiveSha256: string | null;
  verificationStatus: RollbackVerificationStatus;
  integrityVerified: boolean;
  hostReceipt: RollbackHostVerificationReceipt | null;
  steps: string[];
  warning: string;
}

export interface ProPowerPreferences {
  version: 1;
  quietHours: QuietHoursConfig;
  circuitBreaker: CircuitBreakerConfig;
  autonomyTicks: Record<string, boolean>;
  airGapMode: boolean;
}
