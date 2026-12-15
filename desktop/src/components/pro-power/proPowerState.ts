// Pure state, validation, localStorage persistence, and honest-Unknown formatters
// for Slice 7: Pro Operator Power Suite.

import {
  PRO_POWER_STORAGE_KEY,
  type AirGapDispatcherReceipt,
  type AirGapDispatcherStatus,
  type AutonomyTick,
  type CircuitBreakerConfig,
  type ProPowerPreferences,
  type QuietHoursConfig,
  type RollbackDryRunResult,
  type RollbackHostVerificationReceipt,
  type RollbackSnapshot,
  type StorageSweeperTelemetry,
  type SweeperCandidate,
  type SweeperDryRunPreview,
  type SweeperExecutionMode,
  type SweeperPruneOutcome,
  type TokenEfficiencyTelemetry,
} from "./types";

export const UNKNOWN_LABEL = "Unknown";

export const BREAKER_BOUNDS = {
  minFailures: 1,
  maxFailures: 10,
  minRamPct: 75,
  maxRamPct: 95,
  minWeeklyCapFloorPct: 5,
  maxWeeklyCapFloorPct: 50,
} as const;

export const DEFAULT_AUTONOMY_TICKS: readonly AutonomyTick[] = [
  {
    id: "gate-drain-15m",
    label: "15-min Gate Drain",
    cadence: "Every 15m",
    enabled: true,
    description: "Runs PR checks from the verification queue when RAM and provider caps allow.",
  },
  {
    id: "hourly-research",
    label: "Hourly Research",
    cadence: "Every 1h",
    enabled: true,
    description: "Runs bounded background codebase and dependency triage.",
  },
  {
    id: "field-guide-sync",
    label: "Field Guide Sync",
    cadence: "Every 2h",
    enabled: false,
    description: "Refreshes Fleet Watch Field Guide snapshot after merged waves.",
  },
];

export const DEFAULT_PREFERENCES: ProPowerPreferences = {
  version: 1,
  quietHours: {
    enabled: false,
    startTime: "22:00",
    endTime: "07:00",
    silentLogOnly: true,
  },
  circuitBreaker: {
    maxConsecutiveFailures: 3,
    ramAbortCeilingPct: 90,
    providerWeeklyCapFloorPct: 15,
  },
  autonomyTicks: Object.fromEntries(DEFAULT_AUTONOMY_TICKS.map((t) => [t.id, t.enabled])),
  airGapMode: false,
};

export const DEMO_SWEEPER_TELEMETRY: StorageSweeperTelemetry = {
  diskFreeGb: 84.6,
  staleMergedWorktreesCount: 3,
  idleBuildCacheGb: 11.4,
  asOfIso: "2026-12-06T23:00:00Z",
  candidates: [
    {
      id: "wt-merged-1088",
      label: "Merged worktree: feat/pwa-manifest-1088",
      path: "~/.fleet-watch/worktrees/feat-pwa-manifest-1088",
      kind: "worktree",
      reclaimableGb: 1.8,
      protected: false,
      isJunction: false,
      isActiveWorktree: false,
    },
    {
      id: "cache-rust-target-idle",
      label: "Idle build cache: rust/target (14d unused)",
      path: "~/.fleet-watch/worktrees/old-rust-cache/target",
      kind: "build_cache",
      reclaimableGb: 8.2,
      protected: false,
      isJunction: false,
      isActiveWorktree: false,
    },
    {
      id: "temp-wt-scratch",
      label: "Temp worktree scratch artifacts",
      path: "~/.fleet-watch/worktrees/.tmp-verify-991",
      kind: "temp_dir",
      reclaimableGb: 1.4,
      protected: false,
      isJunction: false,
      isActiveWorktree: false,
    },
    {
      id: "wt-active-pr-1119",
      label: "Active PR #1119 worktree (locked)",
      path: "~/.fleet-watch/worktrees/feat-desktop-pro-power-suite",
      kind: "worktree",
      reclaimableGb: 2.1,
      protected: true,
      protectionReason: "Active PR & current worktree",
      isActiveWorktree: true,
    },
    {
      id: "wt-unmerged-branch",
      label: "Unmerged branch: wip/local-gpu-bench",
      path: "~/.fleet-watch/worktrees/wip-local-gpu-bench",
      kind: "worktree",
      reclaimableGb: 1.9,
      protected: true,
      protectionReason: "Unmerged local commits",
      isActiveWorktree: false,
    },
    {
      id: "runner-lock-junction",
      label: "Locked runner junction: gate-runner-01",
      path: "~/.fleet-watch/worktrees/.runner-link",
      kind: "junction",
      reclaimableGb: 0.4,
      protected: true,
      protectionReason: "Locked runner + Windows directory junction",
      isJunction: true,
    },
  ],
};

export const DEMO_TOKEN_TELEMETRY: TokenEfficiencyTelemetry = {
  warmCacheHitPct: 78.4,
  estimatedTokensSavedCompaction: 412_000,
  estimatedTokensSavedLeanMcp: 168_500,
  asOfIso: "2026-12-06T23:00:00Z",
  providers: [
    {
      provider: "Claude",
      verified: true,
      burnPct: 44,
      cacheHitPct: 82,
      tokensSaved: 310_000,
      fiveHourResetIso: "2026-12-07T02:30:00Z",
      sevenDayResetIso: "2026-12-10T16:00:00Z",
    },
    {
      provider: "Codex",
      verified: true,
      burnPct: 31,
      cacheHitPct: 74,
      tokensSaved: 270_500,
      fiveHourResetIso: "2026-12-07T01:15:00Z",
      sevenDayResetIso: "2026-12-11T09:00:00Z",
    },
    {
      provider: "Gemini",
      verified: false,
      burnPct: null,
      cacheHitPct: null,
      tokensSaved: null,
      fiveHourResetIso: null,
      sevenDayResetIso: null,
      note: "Unverified meter — awaiting live quota header",
    },
  ],
};

export const DEMO_ROLLBACK_SNAPSHOT: RollbackSnapshot = {
  id: "snap-b020b94",
  buildSha: "b020b94",
  archiveTimestampIso: "2026-12-06T22:15:00Z",
  archiveSha256: "9c4f21e8a7d0b6c31f5e8a42d1c9037b6f4e2a18c5d9e0f1a2b3c4d5e6f70819",
  verified: false,
  source: "simulation",
  hostReceipt: null,
  label: "Last-known-good desktop bundle (Simulation / Preview Only)",
};

const TIME_RE = /^([01]\d|2[0-3]):([0-5]\d)$/;

export function clampInt(value: unknown, min: number, max: number, fallback: number): number {
  if (typeof value !== "number" || !Number.isFinite(value)) return fallback;
  const rounded = Math.round(value);
  return Math.min(max, Math.max(min, rounded));
}

export function sanitizeTime(value: unknown, fallback: string): string {
  return typeof value === "string" && TIME_RE.test(value) ? value : fallback;
}

export function sanitizePreferences(raw: unknown): ProPowerPreferences {
  if (!raw || typeof raw !== "object") {
    return cloneDefaultPreferences();
  }
  const obj = raw as Record<string, unknown>;
  const qh = (obj.quietHours && typeof obj.quietHours === "object"
    ? obj.quietHours
    : {}) as Record<string, unknown>;
  const cb = (obj.circuitBreaker && typeof obj.circuitBreaker === "object"
    ? obj.circuitBreaker
    : {}) as Record<string, unknown>;
  const rawTicks = (obj.autonomyTicks && typeof obj.autonomyTicks === "object"
    ? obj.autonomyTicks
    : {}) as Record<string, unknown>;

  const quietHours: QuietHoursConfig = {
    enabled: typeof qh.enabled === "boolean" ? qh.enabled : DEFAULT_PREFERENCES.quietHours.enabled,
    startTime: sanitizeTime(qh.startTime, DEFAULT_PREFERENCES.quietHours.startTime),
    endTime: sanitizeTime(qh.endTime, DEFAULT_PREFERENCES.quietHours.endTime),
    silentLogOnly:
      typeof qh.silentLogOnly === "boolean"
        ? qh.silentLogOnly
        : DEFAULT_PREFERENCES.quietHours.silentLogOnly,
  };

  const circuitBreaker: CircuitBreakerConfig = {
    maxConsecutiveFailures: clampInt(
      cb.maxConsecutiveFailures,
      BREAKER_BOUNDS.minFailures,
      BREAKER_BOUNDS.maxFailures,
      DEFAULT_PREFERENCES.circuitBreaker.maxConsecutiveFailures,
    ),
    ramAbortCeilingPct: clampInt(
      cb.ramAbortCeilingPct,
      BREAKER_BOUNDS.minRamPct,
      BREAKER_BOUNDS.maxRamPct,
      DEFAULT_PREFERENCES.circuitBreaker.ramAbortCeilingPct,
    ),
    providerWeeklyCapFloorPct: clampInt(
      cb.providerWeeklyCapFloorPct,
      BREAKER_BOUNDS.minWeeklyCapFloorPct,
      BREAKER_BOUNDS.maxWeeklyCapFloorPct,
      DEFAULT_PREFERENCES.circuitBreaker.providerWeeklyCapFloorPct,
    ),
  };

  const autonomyTicks: Record<string, boolean> = {};
  for (const tick of DEFAULT_AUTONOMY_TICKS) {
    autonomyTicks[tick.id] =
      typeof rawTicks[tick.id] === "boolean" ? (rawTicks[tick.id] as boolean) : tick.enabled;
  }

  return {
    version: 1,
    quietHours,
    circuitBreaker,
    autonomyTicks,
    airGapMode: typeof obj.airGapMode === "boolean" ? obj.airGapMode : DEFAULT_PREFERENCES.airGapMode,
  };
}

export function cloneDefaultPreferences(): ProPowerPreferences {
  return {
    version: 1,
    quietHours: { ...DEFAULT_PREFERENCES.quietHours },
    circuitBreaker: { ...DEFAULT_PREFERENCES.circuitBreaker },
    autonomyTicks: { ...DEFAULT_PREFERENCES.autonomyTicks },
    airGapMode: DEFAULT_PREFERENCES.airGapMode,
  };
}

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

function defaultStorage(): StorageLike | null {
  try {
    if (typeof globalThis !== "undefined" && "localStorage" in globalThis && globalThis.localStorage) {
      return globalThis.localStorage;
    }
  } catch {
    return null;
  }
  return null;
}

export function loadProPowerPreferences(storage: StorageLike | null = defaultStorage()): ProPowerPreferences {
  if (!storage) return cloneDefaultPreferences();
  try {
    const raw = storage.getItem(PRO_POWER_STORAGE_KEY);
    if (!raw) return cloneDefaultPreferences();
    return sanitizePreferences(JSON.parse(raw));
  } catch {
    return cloneDefaultPreferences();
  }
}

export function saveProPowerPreferences(
  prefs: ProPowerPreferences,
  storage: StorageLike | null = defaultStorage(),
): boolean {
  if (!storage) return false;
  try {
    const clean = sanitizePreferences(prefs);
    storage.setItem(PRO_POWER_STORAGE_KEY, JSON.stringify(clean));
    return true;
  } catch {
    return false;
  }
}

// --- Storage Sweeper pure safety logic ---

function fnv1a32(input: string, seed: number): string {
  let hash = seed >>> 0;
  for (let i = 0; i < input.length; i += 1) {
    hash ^= input.charCodeAt(i);
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hash.toString(16).padStart(8, "0");
}

export function computeSweeperPreviewHash(
  safeToPruneItems: readonly SweeperCandidate[],
  protectedItems: readonly SweeperCandidate[],
  scannedAtIso: string,
): string {
  const canonical = JSON.stringify({
    scannedAtIso,
    safe: safeToPruneItems.map((c) => [c.id, c.path, c.kind, c.reclaimableGb ?? null]),
    protected: protectedItems.map((c) => [c.id, c.path, c.kind]),
  });
  return `${fnv1a32(canonical, 0x811c9dc5)}${fnv1a32(canonical, 0x9e3779b1)}`;
}

export function isCandidateSafeToPrune(candidate: SweeperCandidate): boolean {
  if (candidate.protected) return false;
  if (candidate.isJunction || candidate.kind === "junction") return false;
  if (candidate.isActiveWorktree) return false;
  return true;
}

export function isNonNegativeCount(value: unknown): value is number {
  return typeof value === "number" && Number.isInteger(value) && value >= 0;
}

function isNullableSize(value: unknown): value is number | null {
  return value === null || (typeof value === "number" && Number.isFinite(value) && value >= 0);
}

export function isValidHostSweeperTelemetry(
  telemetry: StorageSweeperTelemetry | null | undefined,
): telemetry is StorageSweeperTelemetry {
  return !!telemetry &&
    isNullableSize(telemetry.diskFreeGb) &&
    isNullableSize(telemetry.idleBuildCacheGb) &&
    (telemetry.staleMergedWorktreesCount === null || isNonNegativeCount(telemetry.staleMergedWorktreesCount)) &&
    (telemetry.asOfIso === null || typeof telemetry.asOfIso === "string") &&
    Array.isArray(telemetry.candidates) &&
    telemetry.candidates.every((item) => item &&
      typeof item.id === "string" && typeof item.label === "string" && typeof item.path === "string" &&
      (item.kind === "worktree" || item.kind === "build_cache" || item.kind === "temp_dir" || item.kind === "junction") &&
      isNullableSize(item.reclaimableGb) && typeof item.protected === "boolean" &&
      (item.protectionReason === undefined || typeof item.protectionReason === "string") &&
      (item.isJunction === undefined || typeof item.isJunction === "boolean") &&
      (item.isActiveWorktree === undefined || typeof item.isActiveWorktree === "boolean")
    );
}

export function isValidHostSweeperPreview(
  preview: SweeperDryRunPreview,
  candidates: readonly SweeperCandidate[],
): boolean {
  if (
    preview.executionMode !== "host" ||
    (preview.junctionsSkipped !== null && !isNonNegativeCount(preview.junctionsSkipped)) || !isNonNegativeCount(preview.activeWorktreesProtected) ||
    typeof preview.previewId !== "string" || !preview.previewId.trim() ||
    typeof preview.previewHash !== "string" || !preview.previewHash.trim() ||
    !Array.isArray(preview.safeToPruneItems) || !Array.isArray(preview.protectedItems)
  ) return false;

  const previewItems = [...preview.safeToPruneItems, ...preview.protectedItems];
  const previewIds = new Set(previewItems.map((item) => item?.id));
  const candidatesById = new Map(candidates.map((item) => [item.id, item]));
  return (
    previewIds.size === previewItems.length &&
    [...previewIds].every((id) => typeof id === "string" && id.trim().length > 0) &&
    candidatesById.size === candidates.length &&
    preview.safeToPruneItems.every((item) => {
      const current = candidatesById.get(item.id);
      return current && typeof item.path === "string" && item.path.trim().length > 0 &&
        current.path === item.path && current.kind === item.kind &&
        item.protected === false && current.protected === false &&
        isCandidateSafeToPrune(item) && isCandidateSafeToPrune(current);
    })
  );
}

function totalReclaimableGb(items: readonly SweeperCandidate[]): number | null {
  let total = 0;
  for (const { reclaimableGb } of items) {
    if (typeof reclaimableGb !== "number" || !Number.isFinite(reclaimableGb) || reclaimableGb < 0) {
      return null;
    }
    total += reclaimableGb;
  }
  return Number.isFinite(total) ? total : null;
}

export function buildSweeperDryRun(
  candidates: readonly SweeperCandidate[],
  nowIso: string,
  executionMode: SweeperExecutionMode = "simulated_preview",
): SweeperDryRunPreview {
  const protectedItems: SweeperCandidate[] = [];
  const safeToPruneItems: SweeperCandidate[] = [];
  let junctionsSkipped = 0;
  let activeWorktreesProtected = 0;

  for (const item of candidates) {
    if (item.isJunction || item.kind === "junction") junctionsSkipped += 1;
    if (item.isActiveWorktree) activeWorktreesProtected += 1;
    if (isCandidateSafeToPrune(item)) {
      safeToPruneItems.push(item);
    } else {
      protectedItems.push(item);
    }
  }

  const reclaimableGb = totalReclaimableGb(safeToPruneItems);

  const previewHash = computeSweeperPreviewHash(safeToPruneItems, protectedItems, nowIso);

  return {
    previewId: `sweep-${previewHash.slice(0, 8)}`,
    previewHash,
    executionMode,
    scannedAtIso: nowIso,
    protectedItems,
    safeToPruneItems,
    totalReclaimableGb: reclaimableGb === null ? null : Number(reclaimableGb.toFixed(2)),
    junctionsSkipped,
    activeWorktreesProtected,
  };
}

export function isPruneConfirmationValid(
  preview: SweeperDryRunPreview | null,
  confirmedPreviewHash: string | null,
): boolean {
  if (!preview || preview.junctionsSkipped === null || preview.safeToPruneItems.length === 0) return false;
  if (typeof preview.previewId !== "string" || preview.previewId.trim().length === 0) return false;
  if (typeof confirmedPreviewHash !== "string" || confirmedPreviewHash.length === 0) return false;
  return confirmedPreviewHash === preview.previewHash;
}

export type ExecuteSafePruneResult =
  | { ok: true; nextTelemetry: StorageSweeperTelemetry; outcome: SweeperPruneOutcome }
  | { ok: false; error: string };

export function executeSafePrune(
  telemetry: StorageSweeperTelemetry,
  nowIso: string,
  preview: SweeperDryRunPreview | null,
  confirmedPreviewHash: string | null,
  executionMode: SweeperExecutionMode = "simulated_preview",
): ExecuteSafePruneResult {
  if (!preview) {
    return { ok: false, error: "Run Dry-Run Scan first before pruning." };
  }
  if (!isPruneConfirmationValid(preview, confirmedPreviewHash)) {
    return {
      ok: false,
      error: "Explicit confirmation bound to the current scan preview ID/hash is required before pruning.",
    };
  }

  const previewSafeIds = new Set(preview.safeToPruneItems.map((item) => item.id));
  const safeItems = telemetry.candidates.filter(
    (c) => previewSafeIds.has(c.id) && isCandidateSafeToPrune(c),
  );
  const prunedIdSet = new Set(safeItems.map((c) => c.id));
  const remaining = telemetry.candidates.filter((c) => !prunedIdSet.has(c.id));
  const prunedIds = safeItems.map((c) => c.id);
  const totalGb = totalReclaimableGb(safeItems);
  const reclaimedGb = totalGb === null ? null : Number(totalGb.toFixed(2));
  const prunedWorktrees = safeItems.filter((c) => c.kind === "worktree").length;
  const prunedCacheGb = totalReclaimableGb(
    safeItems.filter((c) => c.kind === "build_cache" || c.kind === "temp_dir"),
  );

  const nextTelemetry: StorageSweeperTelemetry = {
    ...telemetry,
    diskFreeGb:
      reclaimedGb !== null && typeof telemetry.diskFreeGb === "number" && Number.isFinite(telemetry.diskFreeGb)
        ? Number((telemetry.diskFreeGb + reclaimedGb).toFixed(2))
        : null,
    staleMergedWorktreesCount:
      typeof telemetry.staleMergedWorktreesCount === "number" && Number.isFinite(telemetry.staleMergedWorktreesCount)
        ? Math.max(0, telemetry.staleMergedWorktreesCount - prunedWorktrees)
        : null,
    idleBuildCacheGb:
      prunedCacheGb !== null && typeof telemetry.idleBuildCacheGb === "number" && Number.isFinite(telemetry.idleBuildCacheGb)
        ? Number(Math.max(0, telemetry.idleBuildCacheGb - prunedCacheGb).toFixed(2))
        : null,
    candidates: remaining,
    asOfIso: nowIso,
  };

  return {
    ok: true,
    nextTelemetry,
    outcome: {
      executionMode,
      previewId: preview.previewId,
      previewHash: preview.previewHash,
      prunedAtIso: nowIso,
      prunedIds,
      prunedCount: safeItems.length,
      reclaimedGb,
      protectedPreservedCount: remaining.length,
      junctionGuardPassed: true,
    },
  };
}

// --- Air-Gap dispatcher enforcement status ---

export function isValidAirGapReceipt(
  receipt: AirGapDispatcherReceipt | null | undefined,
): receipt is AirGapDispatcherReceipt {
  if (!receipt) return false;
  const hasValidTime =
    typeof receipt.confirmedAtIso === "string" && !Number.isNaN(Date.parse(receipt.confirmedAtIso));
  const hasDispatcherId =
    typeof receipt.dispatcherId === "string" && receipt.dispatcherId.trim().length > 0;
  return hasValidTime && hasDispatcherId;
}

export function resolveAirGapStatus(
  requestedEnabled: boolean,
  receipt: AirGapDispatcherReceipt | null | undefined,
  disableState: "idle" | "pending" | "failed" = "idle",
): AirGapDispatcherStatus {
  const validReceipt = isValidAirGapReceipt(receipt) ? receipt : null;
  if (disableState === "pending") return "disable_pending";
  if (disableState === "failed") return "disable_failed";
  if (!requestedEnabled) {
    if (validReceipt && validReceipt.enforced === true) {
      return "disable_pending";
    }
    return "disabled";
  }
  if (!validReceipt) return "draft_pending";
  if (validReceipt.enforced === true) {
    return "enforced";
  }
  if (validReceipt.enforced === false) {
    return "rejected";
  }
  return "draft_pending";
}

// --- Rollback Snapshot Guard pure helpers ---

const SHA256_HEX_RE = /^[0-9a-fA-F]{64}$/;

export function isValidRollbackHostReceipt(
  snapshot: RollbackSnapshot | null | undefined,
  receipt: RollbackHostVerificationReceipt | null | undefined,
): receipt is RollbackHostVerificationReceipt {
  if (!snapshot || !receipt) return false;
  if (typeof receipt.receiptId !== "string" || receipt.receiptId.trim().length === 0) return false;
  if (typeof receipt.issuer !== "string" || receipt.issuer.trim().length === 0) return false;
  if (typeof receipt.verifiedAtIso !== "string" || Number.isNaN(Date.parse(receipt.verifiedAtIso))) return false;
  if (!snapshot.id || receipt.targetSnapshotId !== snapshot.id) return false;
  if (!snapshot.buildSha || receipt.targetBuildSha !== snapshot.buildSha) return false;
  if (typeof snapshot.archiveSha256 !== "string" || !SHA256_HEX_RE.test(snapshot.archiveSha256)) return false;
  if (!SHA256_HEX_RE.test(receipt.verifiedArchiveSha256)) return false;
  if (!SHA256_HEX_RE.test(receipt.trustedManifestSha256)) return false;
  if (snapshot.archiveSha256.toLowerCase() !== receipt.verifiedArchiveSha256.toLowerCase()) return false;
  if (receipt.archiveBytesMatchedManifest !== true) return false;
  if (receipt.stagedBuildConfirmed !== true) return false;
  return true;
}

export function rollbackSnapshotsMatchIdentity(
  a: RollbackSnapshot | null | undefined,
  b: RollbackSnapshot | null | undefined,
): boolean {
  if (!a || !b) return false;
  if (a.id !== b.id) return false;
  if (a.buildSha !== b.buildSha) return false;
  const digestA = typeof a.archiveSha256 === "string" ? a.archiveSha256.toLowerCase() : null;
  const digestB = typeof b.archiveSha256 === "string" ? b.archiveSha256.toLowerCase() : null;
  return digestA === digestB;
}

export function isSnapshotCryptographicallyVerified(snapshot: RollbackSnapshot | null | undefined): boolean {
  if (!snapshot) return false;
  return isValidRollbackHostReceipt(snapshot, snapshot.hostReceipt);
}

export function createNextSnapshot(
  current: RollbackSnapshot,
  nowIso: string,
  seq: number,
): RollbackSnapshot {
  return {
    id: `sim-snap-${current.buildSha}-${seq}`,
    buildSha: current.buildSha,
    archiveTimestampIso: nowIso,
    archiveSha256: null,
    verified: false,
    source: "simulation",
    hostReceipt: null,
    label: `Simulated snapshot preview #${seq} (Simulation / Preview Only)`,
  };
}

export function buildRollbackDryRun(
  snapshot: RollbackSnapshot,
  nowIso: string,
  hostReceipt?: RollbackHostVerificationReceipt | null,
): RollbackDryRunResult {
  const hasExplicitHostCall = hostReceipt !== undefined;
  const effectiveReceipt = hasExplicitHostCall ? hostReceipt : (snapshot.hostReceipt ?? null);

  if (isValidRollbackHostReceipt(snapshot, effectiveReceipt)) {
    return {
      checkedAtIso: nowIso,
      targetSnapshotId: snapshot.id,
      targetBuildSha: snapshot.buildSha,
      archiveSha256: effectiveReceipt.verifiedArchiveSha256,
      verificationStatus: "host_verified",
      integrityVerified: true,
      hostReceipt: effectiveReceipt,
      steps: [
        `Host receipt ${effectiveReceipt.receiptId} verified archive bytes (${effectiveReceipt.verifiedArchiveSha256.slice(0, 12)}…) against trusted manifest (${effectiveReceipt.trustedManifestSha256.slice(0, 12)}…)`,
        `Host (${effectiveReceipt.issuer}) confirmed build SHA ${snapshot.buildSha} binary is staged in rollback slot`,
        "Quiesce active background runners without killing active PR locks",
        "Dry-run only: no files modified and no process restarted",
      ],
      warning: `Host-verified dry-run passed (receipt ${effectiveReceipt.receiptId}). Live rollback requires explicit operator CLI confirmation.`,
    };
  }

  if (hasExplicitHostCall || snapshot.hostReceipt) {
    return {
      checkedAtIso: nowIso,
      targetSnapshotId: snapshot.id,
      targetBuildSha: snapshot.buildSha,
      archiveSha256: snapshot.archiveSha256,
      verificationStatus: "host_rejected",
      integrityVerified: false,
      hostReceipt: null,
      steps: [
        "Host verification did not return a valid receipt confirming archive bytes against the trusted manifest",
        `Staged rollback slot confirmation for build SHA ${snapshot.buildSha} could not be established`,
        "Dry-run only: no files modified and no process restarted",
      ],
      warning:
        "Host verification failed: archive bytes or staged build could not be verified against a trusted manifest. Live rollback blocked.",
    };
  }

  return {
    checkedAtIso: nowIso,
    targetSnapshotId: snapshot.id,
    targetBuildSha: snapshot.buildSha,
    archiveSha256: snapshot.archiveSha256,
    verificationStatus: "simulation_preview",
    integrityVerified: false,
    hostReceipt: null,
    steps: [
      "Simulation / Preview Only: no host verification callback or receipt connected",
      "Real verification requires a host-returned receipt matching archive bytes against a trusted manifest",
      `Real verification requires host confirmation that build SHA ${snapshot.buildSha} is staged in rollback slot`,
      "Dry-run only: no files modified and no process restarted",
    ],
    warning:
      "Simulation / Preview Only — snapshot is NOT cryptographically verified without a host receipt. Live rollback blocked.",
  };
}

// --- Honest Unknown formatters (never report unknown as 0 or 0%) ---

export function formatGb(value: number | null | undefined): string {
  if (typeof value !== "number" || !Number.isFinite(value) || value < 0) return UNKNOWN_LABEL;
  return `${value.toFixed(1)} GB`;
}

export function formatCount(value: number | null | undefined): string {
  return isNonNegativeCount(value) ? String(value) : UNKNOWN_LABEL;
}

export function formatPercentHonest(value: number | null | undefined, verified = true): string {
  if (!verified || typeof value !== "number" || !Number.isFinite(value) || value < 0) return UNKNOWN_LABEL;
  return `${Math.round(value)}%`;
}

export function formatTokensCompact(value: number | null | undefined, verified = true): string {
  if (!verified || typeof value !== "number" || !Number.isFinite(value) || value < 0) {
    return UNKNOWN_LABEL;
  }
  if (value >= 1_000_000) return `${(value / 1_000_000).toFixed(2)}M`;
  if (value >= 1_000) return `${(value / 1_000).toFixed(1)}K`;
  return String(Math.round(value));
}

export function formatTotalTokensSaved(
  compaction: number | null | undefined,
  leanMcp: number | null | undefined,
): string {
  const hasCompaction = typeof compaction === "number" && Number.isFinite(compaction) && compaction >= 0;
  const hasLean = typeof leanMcp === "number" && Number.isFinite(leanMcp) && leanMcp >= 0;
  if (!hasCompaction || !hasLean) return UNKNOWN_LABEL;
  return formatTokensCompact(compaction + leanMcp);
}

export function formatResetCountdown(iso: string | null | undefined, nowMs: number): string {
  if (!iso) return UNKNOWN_LABEL;
  const target = Date.parse(iso);
  if (Number.isNaN(target)) return UNKNOWN_LABEL;
  const diffSec = Math.floor((target - nowMs) / 1000);
  if (diffSec <= 0) return "Resetting now";
  const days = Math.floor(diffSec / 86_400);
  const hours = Math.floor((diffSec % 86_400) / 3_600);
  const mins = Math.floor((diffSec % 3_600) / 60);
  if (days > 0) return `${days}d ${hours}h`;
  if (hours > 0) return `${hours}h ${String(mins).padStart(2, "0")}m`;
  return mins > 0 ? `${mins}m` : "<1m";
}
