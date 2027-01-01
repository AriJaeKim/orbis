import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { AirGapAndRollbackCard } from "./AirGapAndRollbackCard";
import {
  buildRollbackDryRun,
  buildSweeperDryRun,
  cloneDefaultPreferences,
  createNextSnapshot,
  DEFAULT_AUTONOMY_TICKS,
  DEMO_ROLLBACK_SNAPSHOT,
  DEMO_SWEEPER_TELEMETRY,
  DEMO_TOKEN_TELEMETRY,
  executeSafePrune,
  formatGb,
  formatPercentHonest,
  formatCount,
  formatResetCountdown,
  formatTokensCompact,
  formatTotalTokensSaved,
  isCandidateSafeToPrune,
  isPruneConfirmationValid,
  isSnapshotCryptographicallyVerified,
  isValidRollbackHostReceipt,
  loadProPowerPreferences,
  resolveAirGapStatus,
  sanitizePreferences,
  saveProPowerPreferences,
  type StorageLike,
} from "./proPowerState";
import {
  PRO_POWER_STORAGE_KEY,
  type AirGapDispatcherReceipt,
  type ProPowerPreferences,
  type RollbackHostVerificationReceipt,
  type RollbackSnapshot,
  type StorageSweeperTelemetry,
  type TokenEfficiencyTelemetry,
} from "./types";
import { ProPowerPanel, ProPowerPanelView } from "./ProPowerPanel";
import { QuietHoursAutonomyCard } from "./QuietHoursAutonomyCard";
import { StorageSweeperCard } from "./StorageSweeperCard";
import { TokenEfficiencyAndResetsCard } from "./TokenEfficiencyAndResetsCard";

const FIXED_NOW_ISO = "2026-12-06T23:00:00Z";
const FIXED_NOW_MS = Date.parse(FIXED_NOW_ISO);
const VALID_ARCHIVE_SHA256 = "a1b2c3d4e5f60718293a4b5c6d7e8f90123456789abcdef0123456789abcdef0";
const VALID_MANIFEST_SHA256 = "f0e1d2c3b4a5968778695a4b3c2d1e0f102132435465768798a9bacbdcedfe01";

function createMemoryStorage(): StorageLike & { store: Map<string, string> } {
  const store = new Map<string, string>();
  return {
    store,
    getItem: (key: string) => store.get(key) ?? null,
    setItem: (key: string, value: string) => {
      store.set(key, value);
    },
  };
}

function makeValidHostReceipt(
  snapshot: RollbackSnapshot,
  overrides: Partial<RollbackHostVerificationReceipt> = {},
): RollbackHostVerificationReceipt {
  return {
    receiptId: "rcpt-host-9001",
    verifiedAtIso: FIXED_NOW_ISO,
    targetSnapshotId: snapshot.id,
    targetBuildSha: snapshot.buildSha,
    verifiedArchiveSha256: snapshot.archiveSha256 ?? VALID_ARCHIVE_SHA256,
    trustedManifestSha256: VALID_MANIFEST_SHA256,
    archiveBytesMatchedManifest: true,
    stagedBuildConfirmed: true,
    issuer: "fw-daemon-local",
    ...overrides,
  };
}

const noop = () => undefined;

describe("Slice 7: StorageSweeperCard & sweeper safety", () => {
  it("disables Safe Prune before a Dry-Run Scan preview completes and labels unwired sweeper as Simulated Preview", () => {
    const html = renderToStaticMarkup(
      <StorageSweeperCard
        telemetry={DEMO_SWEEPER_TELEMETRY}
        dryRunPreview={null}
        confirmedPreviewHash={null}
        lastPruneOutcome={null}
        onDryRunScan={noop}
        onConfirmPreview={noop}
        onSafePrune={noop}
      />,
    );
    expect(html).toContain("Worktree &amp; Cache Sweeper");
    expect(html).toContain("84.6 GB");
    expect(html).toContain("3");
    expect(html).toContain("11.4 GB");
    expect(html).toContain("Simulated Preview");
    expect(html).toContain("Junction &amp; Active-Worktree Safe");
    expect(html).toContain("Dry-Run Scan");
    expect(html).toMatch(/data-testid="sweeper-safe-prune-btn"[^>]*disabled=""/);
    expect(html).toContain("Run Dry-Run Scan and confirm the resulting preview ID/hash before pruning.");
  });

  it("keeps Safe Prune disabled after scan until explicit confirmation matches the exact preview ID/hash", () => {
    const preview = buildSweeperDryRun(DEMO_SWEEPER_TELEMETRY.candidates, FIXED_NOW_ISO);
    expect(preview.executionMode).toBe("simulated_preview");
    expect(preview.previewId).toMatch(/^sweep-[0-9a-f]{8}$/);
    expect(preview.previewHash).toMatch(/^[0-9a-f]{16}$/);
    expect(preview.safeToPruneItems.map((i) => i.id)).toEqual([
      "wt-merged-1088",
      "cache-rust-target-idle",
      "temp-wt-scratch",
    ]);
    expect(preview.protectedItems.map((i) => i.id)).toEqual([
      "wt-active-pr-1119",
      "wt-unmerged-branch",
      "runner-lock-junction",
    ]);
    expect(preview.totalReclaimableGb).toBe(11.4);
    expect(preview.junctionsSkipped).toBe(1);
    expect(preview.activeWorktreesProtected).toBe(1);

    // Unconfirmed -> Prune remains disabled
    expect(isPruneConfirmationValid(preview, null)).toBe(false);
    expect(isPruneConfirmationValid(preview, "stale-hash-00000000")).toBe(false);
    const unconfirmedHtml = renderToStaticMarkup(
      <StorageSweeperCard
        telemetry={DEMO_SWEEPER_TELEMETRY}
        dryRunPreview={preview}
        confirmedPreviewHash={null}
        lastPruneOutcome={null}
        onDryRunScan={noop}
        onConfirmPreview={noop}
        onSafePrune={noop}
      />,
    );
    expect(unconfirmedHtml).toContain("Dry-Run Preview (Simulated Preview)");
    expect(unconfirmedHtml).toContain(preview.previewId);
    expect(unconfirmedHtml).toContain(preview.previewHash);
    expect(unconfirmedHtml).toContain("Safe to Prune (3)");
    expect(unconfirmedHtml).toContain("Protected (3)");
    expect(unconfirmedHtml).toContain("Active PR &amp; current worktree");
    expect(unconfirmedHtml).toContain("Unmerged local commits");
    expect(unconfirmedHtml).toContain("Locked runner + Windows directory junction");
    expect(unconfirmedHtml).toContain("1 junction skipped");
    expect(unconfirmedHtml).toContain("1 active worktree protected");
    expect(unconfirmedHtml).toMatch(/data-testid="sweeper-safe-prune-btn"[^>]*disabled=""/);

    // Confirmed with stale hash -> still disabled
    const staleConfirmedHtml = renderToStaticMarkup(
      <StorageSweeperCard
        telemetry={DEMO_SWEEPER_TELEMETRY}
        dryRunPreview={preview}
        confirmedPreviewHash="deadbeefdeadbeef"
        lastPruneOutcome={null}
        onDryRunScan={noop}
        onConfirmPreview={noop}
        onSafePrune={noop}
      />,
    );
    expect(staleConfirmedHtml).toMatch(/data-testid="sweeper-safe-prune-btn"[^>]*disabled=""/);

    // Confirmed with matching preview hash -> enabled
    expect(isPruneConfirmationValid(preview, preview.previewHash)).toBe(true);
    const confirmedHtml = renderToStaticMarkup(
      <StorageSweeperCard
        telemetry={DEMO_SWEEPER_TELEMETRY}
        dryRunPreview={preview}
        confirmedPreviewHash={preview.previewHash}
        lastPruneOutcome={null}
        onDryRunScan={noop}
        onConfirmPreview={noop}
        onSafePrune={noop}
      />,
    );
    expect(confirmedHtml).not.toMatch(/data-testid="sweeper-safe-prune-btn"[^>]*disabled=""/);
    expect(confirmedHtml).toContain("Safe Prune (Simulated Preview) (3)");
  });

  it("never marks junctions or active worktrees safe even if protected flag is false", () => {
    expect(
      isCandidateSafeToPrune({
        id: "j1",
        label: "Junction",
        path: "C:/wt/link",
        kind: "junction",
        reclaimableGb: 1,
        protected: false,
        isJunction: true,
      }),
    ).toBe(false);
    expect(
      isCandidateSafeToPrune({
        id: "a1",
        label: "Active",
        path: "C:/wt/active",
        kind: "worktree",
        reclaimableGb: 1,
        protected: false,
        isActiveWorktree: true,
      }),
    ).toBe(false);
  });

  it("refuses executeSafePrune without a preview or matching preview hash, and labels simulated vs host outcomes honestly", () => {
    const noPreview = executeSafePrune(DEMO_SWEEPER_TELEMETRY, FIXED_NOW_ISO, null, null);
    expect(noPreview.ok).toBe(false);

    const preview = buildSweeperDryRun(DEMO_SWEEPER_TELEMETRY.candidates, FIXED_NOW_ISO);
    const unconfirmed = executeSafePrune(DEMO_SWEEPER_TELEMETRY, FIXED_NOW_ISO, preview, null);
    expect(unconfirmed.ok).toBe(false);

    const wrongHash = executeSafePrune(
      DEMO_SWEEPER_TELEMETRY,
      FIXED_NOW_ISO,
      preview,
      "0000000000000000",
    );
    expect(wrongHash.ok).toBe(false);

    const res = executeSafePrune(
      DEMO_SWEEPER_TELEMETRY,
      FIXED_NOW_ISO,
      preview,
      preview.previewHash,
      "simulated_preview",
    );
    expect(res.ok).toBe(true);
    if (!res.ok) return;

    const { nextTelemetry, outcome } = res;
    expect(outcome.executionMode).toBe("simulated_preview");
    expect(outcome.previewId).toBe(preview.previewId);
    expect(outcome.previewHash).toBe(preview.previewHash);
    expect(outcome.prunedCount).toBe(3);
    expect(outcome.reclaimedGb).toBe(11.4);
    expect(outcome.protectedPreservedCount).toBe(3);
    expect(outcome.junctionGuardPassed).toBe(true);
    expect(nextTelemetry.diskFreeGb).toBe(96);
    expect(nextTelemetry.staleMergedWorktreesCount).toBe(2);
    expect(nextTelemetry.candidates).toHaveLength(3);
    expect(nextTelemetry.candidates.every((c) => c.protected)).toBe(true);

    const simHtml = renderToStaticMarkup(
      <StorageSweeperCard
        telemetry={nextTelemetry}
        dryRunPreview={buildSweeperDryRun(nextTelemetry.candidates, FIXED_NOW_ISO)}
        confirmedPreviewHash={null}
        lastPruneOutcome={outcome}
        onDryRunScan={noop}
        onConfirmPreview={noop}
        onSafePrune={noop}
      />,
    );
    expect(simHtml).toContain("Simulated Preview — Safe Prune simulated");
    expect(simHtml).toContain("no host files modified");
    expect(simHtml).toContain("3 protected items preserved");
    expect(simHtml).toMatch(/data-testid="sweeper-safe-prune-btn"[^>]*disabled=""/);

    const hostHtml = renderToStaticMarkup(
      <StorageSweeperCard
        telemetry={nextTelemetry}
        dryRunPreview={buildSweeperDryRun(nextTelemetry.candidates, FIXED_NOW_ISO, "host")}
        confirmedPreviewHash={null}
        lastPruneOutcome={{ ...outcome, executionMode: "host" }}
        hasHostSweeper={true}
        onDryRunScan={noop}
        onConfirmPreview={noop}
        onSafePrune={noop}
      />,
    );
    expect(hostHtml).toContain("Host Sweeper Connected");
    expect(hostHtml).toContain("Dry-Run Preview (Host Scan)");
    expect(hostHtml).toContain(`Safe Prune complete (${outcome.previewId}): removed 3 items (11.4 GB reclaimed).`);
  });

  it("shows honest Unknown instead of 0 when storage telemetry is null", () => {
    const unknownTelemetry: StorageSweeperTelemetry = {
      diskFreeGb: null,
      staleMergedWorktreesCount: null,
      idleBuildCacheGb: null,
      candidates: [],
      asOfIso: null,
    };
    const html = renderToStaticMarkup(
      <StorageSweeperCard
        telemetry={unknownTelemetry}
        dryRunPreview={null}
        confirmedPreviewHash={null}
        lastPruneOutcome={null}
        onDryRunScan={noop}
        onConfirmPreview={noop}
        onSafePrune={noop}
      />,
    );
    expect(html).toContain("Unknown");
    expect(html).not.toContain("0.0 GB");
  });
});

describe("Slice 7: QuietHoursAutonomyCard & localStorage persistence", () => {
  it("renders Quiet Hours defaults (22:00-07:00), circuit breaker bounds, and recurring autonomy ticks", () => {
    const prefs = cloneDefaultPreferences();
    const html = renderToStaticMarkup(
      <QuietHoursAutonomyCard
        quietHours={prefs.quietHours}
        circuitBreaker={prefs.circuitBreaker}
        autonomyTicks={prefs.autonomyTicks}
        onUpdateQuietHours={noop}
        onUpdateCircuitBreaker={noop}
        onToggleAutonomyTick={noop}
      />,
    );
    expect(html).toContain("Quiet Hours &amp; Overnight Autonomy Breaker");
    expect(html).toContain("Local draft preferences. Scheduler enforcement is pending.");
    expect(html).toContain('value="22:00"');
    expect(html).toContain('value="07:00"');
    expect(html).toContain("Silent log-only mode");
    expect(html).toContain("Max consecutive failures (1–10)");
    expect(html).toContain("RAM abort ceiling (75–95%)");
    expect(html).toContain("Provider weekly cap floor (5–50%)");
    for (const tick of DEFAULT_AUTONOMY_TICKS) {
      expect(html).toContain(tick.label);
    }
    expect(html).toContain('role="switch"');
  });

  it("persists and reloads preferences under fw_desktop_pro_power_v1", () => {
    const storage = createMemoryStorage();
    const custom: ProPowerPreferences = {
      version: 1,
      quietHours: {
        enabled: true,
        startTime: "23:30",
        endTime: "06:30",
        silentLogOnly: true,
      },
      circuitBreaker: {
        maxConsecutiveFailures: 5,
        ramAbortCeilingPct: 88,
        providerWeeklyCapFloorPct: 20,
      },
      autonomyTicks: {
        "gate-drain-15m": true,
        "hourly-research": false,
        "field-guide-sync": true,
      },
      airGapMode: true,
    };

    expect(saveProPowerPreferences(custom, storage)).toBe(true);
    expect(storage.store.has(PRO_POWER_STORAGE_KEY)).toBe(true);
    expect(PRO_POWER_STORAGE_KEY).toBe("fw_desktop_pro_power_v1");

    const loaded = loadProPowerPreferences(storage);
    expect(loaded).toEqual(custom);
  });

  it("sanitizes out-of-range breaker values, invalid times, and corrupted JSON safely", () => {
    const sanitized = sanitizePreferences({
      quietHours: { enabled: true, startTime: "99:99", endTime: "bad", silentLogOnly: "yes" },
      circuitBreaker: {
        maxConsecutiveFailures: 42,
        ramAbortCeilingPct: 50,
        providerWeeklyCapFloorPct: 99,
      },
      autonomyTicks: { "gate-drain-15m": false },
      airGapMode: "invalid",
    });
    expect(sanitized.quietHours.startTime).toBe("22:00");
    expect(sanitized.quietHours.endTime).toBe("07:00");
    expect(sanitized.quietHours.silentLogOnly).toBe(true);
    expect(sanitized.circuitBreaker.maxConsecutiveFailures).toBe(10);
    expect(sanitized.circuitBreaker.ramAbortCeilingPct).toBe(75);
    expect(sanitized.circuitBreaker.providerWeeklyCapFloorPct).toBe(50);
    expect(sanitized.autonomyTicks["gate-drain-15m"]).toBe(false);
    expect(sanitized.airGapMode).toBe(false);

    const corruptStorage = createMemoryStorage();
    corruptStorage.setItem(PRO_POWER_STORAGE_KEY, "{not-valid-json");
    expect(loadProPowerPreferences(corruptStorage)).toEqual(cloneDefaultPreferences());
  });
});

it("preserves measured zero and propagates incomplete storage and token totals as Unknown", () => {
  const cache = DEMO_SWEEPER_TELEMETRY.candidates.find((item) => item.kind === "build_cache")!;
  for (const size of [null, 0] as const) {
    const telemetry = { ...DEMO_SWEEPER_TELEMETRY, candidates: [{ ...cache, reclaimableGb: size }] };
    const preview = buildSweeperDryRun(telemetry.candidates, FIXED_NOW_ISO);
    const result = executeSafePrune(telemetry, FIXED_NOW_ISO, preview, preview.previewHash);
    expect(result.ok).toBe(true);
    if (!result.ok) throw new Error(result.error);
    const expected = size === null ? "Unknown" : "0.0 GB";
    expect(formatGb(result.outcome.reclaimedGb)).toBe(expected);
    expect(formatGb(preview.totalReclaimableGb)).toBe(expected);
    expect(result.nextTelemetry.diskFreeGb).toBe(size === null ? null : telemetry.diskFreeGb);
    expect(result.nextTelemetry.idleBuildCacheGb).toBe(size === null ? null : telemetry.idleBuildCacheGb);
  }
  expect(formatTotalTokensSaved(0, null)).toBe("Unknown");
  expect(formatTotalTokensSaved(null, 1_000)).toBe("Unknown");
  expect(formatTotalTokensSaved(0, 0)).toBe("0");
});

describe("Slice 7: TokenEfficiencyAndResetsCard & honest Unknown semantics", () => {
  it("renders warm-cache hit %, tokens saved breakdown, verified provider metrics, and honest Unknown for unverified Gemini", () => {
    const html = renderToStaticMarkup(
      <TokenEfficiencyAndResetsCard telemetry={DEMO_TOKEN_TELEMETRY} nowMs={FIXED_NOW_MS} />,
    );
    expect(html).toContain("78%");
    expect(html).toContain("580.5K");
    expect(html).toContain("Compaction 412.0K");
    expect(html).toContain("Lean MCP 168.5K");
    expect(html).toContain("Claude");
    expect(html).toContain("Codex");
    expect(html).toContain("Gemini");
    expect(html).toContain("3h 30m");
    expect(html).toContain("2h 15m");
    expect(html).toMatch(/data-testid="burn-gemini">Unknown</);
    expect(html).toMatch(/data-testid="cache-gemini">Unknown</);
    expect(html).toMatch(/data-testid="reset-5h-gemini">Unknown</);
    expect(html).toMatch(/data-testid="reset-7d-gemini">Unknown</);
    expect(html).not.toMatch(/data-testid="burn-gemini">0%</);
  });

  it("never reports 0% when all token telemetry is null or unverified", () => {
    const empty: TokenEfficiencyTelemetry = {
      warmCacheHitPct: null,
      estimatedTokensSavedCompaction: null,
      estimatedTokensSavedLeanMcp: null,
      asOfIso: null,
      providers: [
        {
          provider: "Claude",
          verified: false,
          burnPct: 0,
          cacheHitPct: 0,
          tokensSaved: 0,
          fiveHourResetIso: "2026-12-07T02:00:00Z",
          sevenDayResetIso: "2026-12-10T02:00:00Z",
        },
      ],
    };
    const html = renderToStaticMarkup(
      <TokenEfficiencyAndResetsCard telemetry={empty} nowMs={FIXED_NOW_MS} />,
    );
    expect(html).toMatch(/data-testid="token-warm-cache-hit">Unknown</);
    expect(html).toMatch(/data-testid="token-total-saved">Unknown</);
    expect(html).toMatch(/data-testid="burn-claude">Unknown</);
    expect(html).toMatch(/data-testid="reset-5h-claude">Unknown</);
    expect(html).not.toContain("0%");
    expect(formatPercentHonest(null)).toBe("Unknown");
    expect(formatPercentHonest(NaN)).toBe("Unknown");
    expect(formatPercentHonest(-5)).toBe("Unknown");
    expect(formatCount(undefined)).toBe("Unknown");
    expect(formatCount(0.1)).toBe("Unknown");
    expect(formatCount(0)).toBe("0");
    expect(formatPercentHonest(50, false)).toBe("Unknown");
    expect(formatTokensCompact(null)).toBe("Unknown");
    expect(formatResetCountdown(null, FIXED_NOW_MS)).toBe("Unknown");
    expect(formatResetCountdown("not-a-date", FIXED_NOW_MS)).toBe("Unknown");
  });
});

describe("Slice 7: AirGapAndRollbackCard & ProPowerPanel", () => {
  it("shows Air-Gap as Draft / Pending Dispatcher Confirmation until a host dispatcher receipt confirms enforcement", () => {
    expect(resolveAirGapStatus(false, null)).toBe("disabled");
    expect(resolveAirGapStatus(true, null)).toBe("draft_pending");
    expect(
      resolveAirGapStatus(true, {
        confirmedAtIso: FIXED_NOW_ISO,
        enforced: false,
        dispatcherId: "fw-dispatcher-1",
        detail: "Cloud job still draining",
      }),
    ).toBe("rejected");

    const draftHtml = renderToStaticMarkup(
      <AirGapAndRollbackCard
        airGapMode={true}
        airGapReceipt={null}
        snapshot={DEMO_ROLLBACK_SNAPSHOT}
        dryRunResult={null}
        snapshotStatusMessage={null}
        onToggleAirGap={noop}
        onCreateSnapshot={noop}
        onDryRunRollback={noop}
      />,
    );
    expect(draftHtml).toContain("Draft / Pending Dispatcher Confirmation");
    expect(draftHtml).not.toContain("AIR-GAPPED · LOCAL ONLY");
    expect(draftHtml).not.toContain("External cloud dispatch is BLOCKED");

    const confirmedReceipt: AirGapDispatcherReceipt = {
      confirmedAtIso: FIXED_NOW_ISO,
      enforced: true,
      dispatcherId: "fw-dispatcher-local",
    };
    expect(resolveAirGapStatus(true, confirmedReceipt)).toBe("enforced");

    const enforcedHtml = renderToStaticMarkup(
      <AirGapAndRollbackCard
        airGapMode={true}
        airGapReceipt={confirmedReceipt}
        snapshot={DEMO_ROLLBACK_SNAPSHOT}
        dryRunResult={null}
        snapshotStatusMessage={null}
        onToggleAirGap={noop}
        onCreateSnapshot={noop}
        onDryRunRollback={noop}
      />,
    );
    expect(enforcedHtml).toContain("AIR-GAPPED · LOCAL ONLY");
    expect(enforcedHtml).toContain("External cloud dispatch is BLOCKED");
    expect(enforcedHtml).toContain("fw-dispatcher-local");

    expect(resolveAirGapStatus(true, confirmedReceipt, "pending")).toBe("disable_pending");
    expect(resolveAirGapStatus(true, confirmedReceipt, "failed")).toBe("disable_failed");
    expect(resolveAirGapStatus(false, confirmedReceipt, "idle")).toBe("disable_pending");

    const disablePendingHtml = renderToStaticMarkup(
      <AirGapAndRollbackCard
        airGapMode={true}
        airGapReceipt={confirmedReceipt}
        airGapStatus="disable_pending"
        snapshot={DEMO_ROLLBACK_SNAPSHOT}
        dryRunResult={null}
        snapshotStatusMessage={null}
        onToggleAirGap={noop}
        onCreateSnapshot={noop}
        onDryRunRollback={noop}
      />,
    );
    expect(disablePendingHtml).toContain("Air-Gap Enforced · Disable Pending Dispatcher Confirmation");
    expect(disablePendingHtml).toContain("Air-Gap remains enforced by dispatcher (fw-dispatcher-local)");
    expect(disablePendingHtml).not.toContain("Cloud + Local Routing");

    const disableFailedHtml = renderToStaticMarkup(
      <AirGapAndRollbackCard
        airGapMode={true}
        airGapReceipt={{ ...confirmedReceipt, detail: "active offline lock" }}
        airGapStatus="disable_failed"
        snapshot={DEMO_ROLLBACK_SNAPSHOT}
        dryRunResult={null}
        snapshotStatusMessage={null}
        onToggleAirGap={noop}
        onCreateSnapshot={noop}
        onDryRunRollback={noop}
      />,
    );
    expect(disableFailedHtml).toContain("Air-Gap Enforced · Disable Failed");
    expect(disableFailedHtml).toContain("failed to confirm Air-Gap disable.");
    expect(disableFailedHtml).not.toContain("active offline lock");
    expect(disableFailedHtml).toContain("pp-airgap-active");
    expect(disableFailedHtml).not.toContain("Cloud + Local Routing");

    // Without a valid enforced receipt, disable_pending / disable_failed must NOT claim Air-Gap Enforced or apply pp-airgap-active
    const unconfirmedDisablePendingHtml = renderToStaticMarkup(
      <AirGapAndRollbackCard
        airGapMode={true}
        airGapReceipt={null}
        airGapStatus="disable_pending"
        snapshot={DEMO_ROLLBACK_SNAPSHOT}
        dryRunResult={null}
        snapshotStatusMessage={null}
        onToggleAirGap={noop}
        onCreateSnapshot={noop}
        onDryRunRollback={noop}
      />,
    );
    expect(unconfirmedDisablePendingHtml).toContain("Air-Gap Disable Pending Dispatcher Confirmation");
    expect(unconfirmedDisablePendingHtml).not.toContain("Air-Gap Enforced");
    expect(unconfirmedDisablePendingHtml).not.toContain("pp-airgap-active");

    const invalidReceiptDisableFailedHtml = renderToStaticMarkup(
      <AirGapAndRollbackCard
        airGapMode={true}
        airGapReceipt={{ confirmedAtIso: "not-a-date", enforced: true, dispatcherId: "" }}
        airGapStatus="disable_failed"
        snapshot={DEMO_ROLLBACK_SNAPSHOT}
        dryRunResult={null}
        snapshotStatusMessage={null}
        onToggleAirGap={noop}
        onCreateSnapshot={noop}
        onDryRunRollback={noop}
      />,
    );
    expect(invalidReceiptDisableFailedHtml).toContain("Air-Gap Disable Failed");
    expect(invalidReceiptDisableFailedHtml).not.toContain("Air-Gap Enforced");
    expect(invalidReceiptDisableFailedHtml).not.toContain("pp-airgap-active");
  });

  it("shows Cloud + Local Routing when Air-Gap is disabled", () => {
    const html = renderToStaticMarkup(
      <AirGapAndRollbackCard
        airGapMode={false}
        snapshot={DEMO_ROLLBACK_SNAPSHOT}
        dryRunResult={null}
        snapshotStatusMessage={null}
        onToggleAirGap={noop}
        onCreateSnapshot={noop}
        onDryRunRollback={noop}
      />,
    );
    expect(html).toContain("Cloud + Local Routing");
    expect(html).not.toContain("AIR-GAPPED · LOCAL ONLY");
    expect(html).not.toContain("Draft / Pending Dispatcher Confirmation");
  });

  it("never fabricates snapshot digests or cryptographic verification without a valid host receipt", () => {
    const simSnap = createNextSnapshot(DEMO_ROLLBACK_SNAPSHOT, FIXED_NOW_ISO, 2);
    expect(simSnap.id).toBe("sim-snap-b020b94-2");
    expect(simSnap.buildSha).toBe(DEMO_ROLLBACK_SNAPSHOT.buildSha);
    expect(simSnap.archiveTimestampIso).toBe(FIXED_NOW_ISO);
    expect(simSnap.archiveSha256).toBeNull();
    expect(simSnap.verified).toBe(false);
    expect(simSnap.source).toBe("simulation");
    expect(isSnapshotCryptographicallyVerified(simSnap)).toBe(false);

    // Even if a snapshot claims verified=true with a >=16-char string, without a host receipt it is NOT verified.
    const spoofedSnap: RollbackSnapshot = {
      id: "snap-spoof",
      buildSha: "b020b94",
      archiveTimestampIso: FIXED_NOW_ISO,
      archiveSha256: "0123456789abcdef",
      verified: true,
      label: "Spoofed",
    };
    expect(isSnapshotCryptographicallyVerified(spoofedSnap)).toBe(false);
    const simDryRun = buildRollbackDryRun(spoofedSnap, FIXED_NOW_ISO);
    expect(simDryRun.verificationStatus).toBe("simulation_preview");
    expect(simDryRun.integrityVerified).toBe(false);
    expect(simDryRun.warning).toContain("Simulation / Preview Only");
    expect(simDryRun.warning).toContain("NOT cryptographically verified");

    const simHtml = renderToStaticMarkup(
      <AirGapAndRollbackCard
        airGapMode={false}
        snapshot={spoofedSnap}
        dryRunResult={simDryRun}
        snapshotStatusMessage={null}
        hasHostRollbackVerifier={false}
        onToggleAirGap={noop}
        onCreateSnapshot={noop}
        onDryRunRollback={noop}
      />,
    );
    expect(simHtml).toContain("Simulation / Preview Only");
    expect(simHtml).toContain("Unverified (Simulation / Preview Only)");
    expect(simHtml).toContain("Simulation / Preview Only — Unverified");
    expect(simHtml).not.toContain("Host-Verified");
  });

  it("requires a valid host receipt verifying archive bytes against trusted manifest and confirming staged build", () => {
    const hostSnap: RollbackSnapshot = {
      id: "snap-b020b94-host",
      buildSha: "b020b94",
      archiveTimestampIso: FIXED_NOW_ISO,
      archiveSha256: VALID_ARCHIVE_SHA256,
      verified: false,
      source: "host",
      hostReceipt: null,
      label: "Host backup",
    };

    const validReceipt = makeValidHostReceipt(hostSnap);
    expect(isValidRollbackHostReceipt(hostSnap, validReceipt)).toBe(true);

    // Rejects short/non-64-hex digest, mismatched archive digest, unconfirmed manifest match, or unconfirmed staged build
    expect(
      isValidRollbackHostReceipt(hostSnap, makeValidHostReceipt(hostSnap, { verifiedArchiveSha256: "0123456789abcdef" })),
    ).toBe(false);
    expect(
      isValidRollbackHostReceipt(hostSnap, makeValidHostReceipt(hostSnap, { verifiedArchiveSha256: "b".repeat(64) })),
    ).toBe(false);
    expect(
      isValidRollbackHostReceipt(hostSnap, makeValidHostReceipt(hostSnap, { archiveBytesMatchedManifest: false })),
    ).toBe(false);
    expect(
      isValidRollbackHostReceipt(hostSnap, makeValidHostReceipt(hostSnap, { stagedBuildConfirmed: false })),
    ).toBe(false);
    expect(
      isValidRollbackHostReceipt(hostSnap, makeValidHostReceipt(hostSnap, { targetBuildSha: "other99" })),
    ).toBe(false);

    const rejectedRun = buildRollbackDryRun(
      hostSnap,
      FIXED_NOW_ISO,
      makeValidHostReceipt(hostSnap, { stagedBuildConfirmed: false }),
    );
    expect(rejectedRun.verificationStatus).toBe("host_rejected");
    expect(rejectedRun.integrityVerified).toBe(false);
    expect(rejectedRun.warning).toContain("Live rollback blocked");

    const verifiedRun = buildRollbackDryRun(hostSnap, FIXED_NOW_ISO, validReceipt);
    expect(verifiedRun.verificationStatus).toBe("host_verified");
    expect(verifiedRun.integrityVerified).toBe(true);
    expect(verifiedRun.warning).toContain("Host-verified dry-run passed");

    const verifiedSnap: RollbackSnapshot = { ...hostSnap, verified: true, hostReceipt: validReceipt };
    const html = renderToStaticMarkup(
      <AirGapAndRollbackCard
        airGapMode={false}
        snapshot={verifiedSnap}
        dryRunResult={verifiedRun}
        snapshotStatusMessage="Host snapshot snap-b020b94-host created and receipt-verified."
        hasHostRollbackVerifier={true}
        onToggleAirGap={noop}
        onCreateSnapshot={noop}
        onDryRunRollback={noop}
      />,
    );
    expect(html).toContain("Host Verification Connected");
    expect(html).toContain("Host-Verified (rcpt-host-9001)");
    expect(html).toContain("Host-Verified (Dry-Run Only)");
    expect(html).toContain("no files modified");
  });

  it("renders ProPowerPanel with persisted Air-Gap preference as Draft / Pending Dispatcher Confirmation when no receipt is present", () => {
    const storage = createMemoryStorage();
    const prefs = cloneDefaultPreferences();
    prefs.airGapMode = true;
    prefs.quietHours.enabled = true;
    saveProPowerPreferences(prefs, storage);

    const html = renderToStaticMarkup(
      <ProPowerPanel storage={storage} nowMs={FIXED_NOW_MS} />,
    );
    expect(html).toContain("Pro Operator Power Suite");
    expect(html).toContain("Draft / Pending Dispatcher Confirmation");
    expect(html).not.toContain("AIR-GAPPED · LOCAL ONLY");
    expect(html).toContain("Quiet Hours 22:00–07:00");
    expect(html).toContain("Worktree &amp; Cache Sweeper");
    expect(html).toContain("Token Efficiency &amp; Live Reset Countdowns");
  });

  it("renders pure ProPowerPanelView with all 4 cards", () => {
    const html = renderToStaticMarkup(
      <ProPowerPanelView
        preferences={cloneDefaultPreferences()}
        sweeperTelemetry={DEMO_SWEEPER_TELEMETRY}
        dryRunPreview={null}
        confirmedPreviewHash={null}
        lastPruneOutcome={null}
        tokenTelemetry={DEMO_TOKEN_TELEMETRY}
        nowMs={FIXED_NOW_MS}
        snapshot={DEMO_ROLLBACK_SNAPSHOT}
        rollbackDryRun={null}
        snapshotStatusMessage={null}
        onDryRunScan={noop}
        onConfirmPreview={noop}
        onSafePrune={noop}
        onUpdateQuietHours={noop}
        onUpdateCircuitBreaker={noop}
        onToggleAutonomyTick={noop}
        onToggleAirGap={noop}
        onCreateSnapshot={noop}
        onDryRunRollback={noop}
      />,
    );
    expect(html).toContain('data-testid="storage-sweeper-card"');
    expect(html).toContain('data-testid="quiet-hours-card"');
    expect(html).toContain('data-testid="token-efficiency-card"');
    expect(html).toContain('data-testid="airgap-rollback-card"');
  });
});

describe("Slice 7: pro-power.css mobile-first and forced-colors invariants", () => {
  it("enforces stacked column layout, min-width: 0, and forced-colors rules", async () => {
    const mod = "node:fs";
    const fs = (await import(/* @vite-ignore */ mod)) as {
      readFileSync: (path: URL, encoding: "utf8") => string;
    };
    const css = fs.readFileSync(new URL("./pro-power.css", import.meta.url), "utf8");
    expect(css).toContain("flex-direction: column;");
    expect(css).toContain("min-width: 0;");
    expect(css).toContain("@media (forced-colors: active)");
    expect(css).toContain("forced-color-adjust: auto;");
    expect(css).toContain("2px solid Highlight");
    expect(css).toContain("2px solid CanvasText");
  });
});
