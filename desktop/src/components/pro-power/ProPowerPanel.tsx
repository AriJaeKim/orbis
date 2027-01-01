import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { AirGapAndRollbackCard } from "./AirGapAndRollbackCard";
import {
  buildRollbackDryRun,
  buildSweeperDryRun,
  createNextSnapshot,
  DEMO_ROLLBACK_SNAPSHOT,
  DEMO_SWEEPER_TELEMETRY,
  DEMO_TOKEN_TELEMETRY,
  executeSafePrune,
  isPruneConfirmationValid,
  isValidAirGapReceipt,
  isNonNegativeCount,
  isValidHostSweeperPreview,
  isValidHostSweeperTelemetry,
  isValidRollbackHostReceipt,
  loadProPowerPreferences,
  resolveAirGapStatus,
  rollbackSnapshotsMatchIdentity,
  sanitizePreferences,
  saveProPowerPreferences,
  type StorageLike,
} from "./proPowerState";
import { QuietHoursAutonomyCard } from "./QuietHoursAutonomyCard";
import { StorageSweeperCard } from "./StorageSweeperCard";
import { TokenEfficiencyAndResetsCard } from "./TokenEfficiencyAndResetsCard";
import type {
  AirGapDispatcherReceipt,
  AirGapDispatcherStatus,
  CircuitBreakerConfig,
  ProPowerPreferences,
  QuietHoursConfig,
  RollbackDryRunResult,
  RollbackHostVerificationReceipt,
  RollbackSnapshot,
  StorageSweeperTelemetry,
  SweeperCandidate,
  SweeperDryRunPreview,
  SweeperPruneOutcome,
  TokenEfficiencyTelemetry,
} from "./types";
import "./pro-power.css";
import { startVisibleInterval } from "../../useIdlePreload";
import { api, orbisFromStatus } from "../../api";
import { LiveFeed } from "../../panelWorkbench/LiveFeed";
import { CoreGateWaterfall, type CoreGateRun } from "../CoreGateWaterfall";

const MS_PER_SECOND = 1000;

export interface ProPowerPanelViewProps {
  airGapControl?: ReactNode;
  preferences: ProPowerPreferences;
  airGapReceipt?: AirGapDispatcherReceipt | null;
  airGapStatus?: AirGapDispatcherStatus;
  sweeperTelemetry: StorageSweeperTelemetry;
  dryRunPreview: SweeperDryRunPreview | null;
  confirmedPreviewHash?: string | null;
  lastPruneOutcome: SweeperPruneOutcome | null;
  sweeperError?: string | null;
  sweeperPrunePending?: boolean;
  hasHostSweeper?: boolean;
  scanOnly?: boolean;
  hasHostRollbackVerifier?: boolean;
  hasHostSnapshotCreator?: boolean;
  tokenTelemetry: TokenEfficiencyTelemetry;
  nowMs: number;
  snapshot: RollbackSnapshot | null;
  rollbackDryRun: RollbackDryRunResult | null;
  snapshotStatusMessage: string | null;
  onDryRunScan: () => void;
  onConfirmPreview?: (previewHash: string | null) => void;
  onSafePrune: () => void;
  onUpdateQuietHours: (patch: Partial<QuietHoursConfig>) => void;
  onUpdateCircuitBreaker: (patch: Partial<CircuitBreakerConfig>) => void;
  onToggleAutonomyTick: (tickId: string, enabled: boolean) => void;
  onToggleAirGap: (enabled: boolean) => void;
  onCreateSnapshot: () => void;
  onDryRunRollback: () => void;
}

/// The daemon status `gate_queue` as waterfall rows; `null` when the queue is absent or unavailable.
export function gateRunsFromQueue(queue: unknown): CoreGateRun[] | null {
  const root = queue as Record<string, unknown> | null | undefined;
  if (!root || root.available === false) return null;
  const sections = [["recent_completed", null], ["running", "running"], ["queued", "queued"]] as const;
  if (!sections.some(([name]) => Array.isArray(root[name]))) return null;
  const text = (value: unknown) => (typeof value === "string" && value !== "" ? value : null);
  const count = (value: unknown) => (typeof value === "number" && Number.isFinite(value) ? value : null);
  return sections.flatMap(([name, fixedStatus]) => {
    const entries: unknown = root[name];
    return (Array.isArray(entries) ? entries : []).map((entry, index): CoreGateRun => {
      const raw = (entry ?? {}) as Record<string, unknown>;
      const pr = count(raw.pr);
      const seconds = count(raw.duration_s) ?? count(raw.elapsed_s);
      return {
        id: `${name}:${count(raw.id) ?? index}`,
        label: pr === null ? "CORE gate" : `PR #${pr}`,
        sha: text(raw.head_short) ?? text(raw.head),
        status: fixedStatus ?? text(raw.state) ?? "unknown",
        durationMs: seconds === null ? null : seconds * MS_PER_SECOND,
        testsRan: count(raw.ran),
        testsFailed: count(raw.failed),
        startedAt: text(raw.started_at),
      };
    });
  });
}

async function loadGateRuns(): Promise<CoreGateRun[] | null> {
  return gateRunsFromQueue(orbisFromStatus(await api.orbisSnapshot())?.gate_queue);
}

/// Pure view for deterministic SSR testing and stateful panel rendering.
export function ProPowerPanelView(props: ProPowerPanelViewProps) {
  const hasConfirmedAirGapEnforcement =
    isValidAirGapReceipt(props.airGapReceipt) && props.airGapReceipt.enforced === true;
  const airGapStatus =
    props.airGapStatus ?? resolveAirGapStatus(props.preferences.airGapMode, props.airGapReceipt);

  return (
    <section className="pp-panel" data-testid="pro-power-panel" aria-labelledby="pp-panel-heading">
      <div className="head pp-head">
        <div>
          <h1 id="pp-panel-heading">Pro Operator Power Suite</h1>
          <p className="muted">
            Storage &amp; worktree sweeper, Quiet Hours overnight breaker, token/cache efficiency, and air-gap rollback guard.
          </p>
        </div>
        {airGapStatus === "enforced" && hasConfirmedAirGapEnforcement && (
          <span className="badge pp-badge-airgap" data-testid="panel-airgap-banner-badge">
            AIR-GAPPED · LOCAL ONLY
          </span>
        )}
        {airGapStatus === "enforced" && !hasConfirmedAirGapEnforcement && (
          <span className="badge pp-badge-warn" data-testid="panel-airgap-banner-badge">
            Air-Gap: Draft / Pending Dispatcher Confirmation
          </span>
        )}
        {airGapStatus === "disable_pending" && (
          <span className="badge pp-badge-warn" data-testid="panel-airgap-banner-badge">
            {hasConfirmedAirGapEnforcement
              ? "AIR-GAPPED · Disable Pending Dispatcher Confirmation"
              : "Air-Gap: Disable Pending Dispatcher Confirmation"}
          </span>
        )}
        {airGapStatus === "disable_failed" && (
          <span className="badge pp-badge-warn" data-testid="panel-airgap-banner-badge">
            {hasConfirmedAirGapEnforcement
              ? "AIR-GAPPED · Disable Failed (Still Enforced)"
              : "Air-Gap: Disable Failed"}
          </span>
        )}
        {airGapStatus === "draft_pending" && (
          <span className="badge pp-badge-warn" data-testid="panel-airgap-banner-badge">
            Air-Gap: Draft / Pending Dispatcher Confirmation
          </span>
        )}
        {airGapStatus === "rejected" && (
          <span className="badge pp-badge-warn" data-testid="panel-airgap-banner-badge">
            Air-Gap: Dispatcher Rejected
          </span>
        )}
      </div>

      <div className="pp-stack">
        <StorageSweeperCard
          telemetry={props.sweeperTelemetry}
          dryRunPreview={props.dryRunPreview}
          confirmedPreviewHash={props.confirmedPreviewHash ?? null}
          lastPruneOutcome={props.lastPruneOutcome}
          error={props.sweeperError}
          prunePending={props.sweeperPrunePending}
          hasHostSweeper={props.hasHostSweeper ?? false}
          previewOnly={props.scanOnly}
          onDryRunScan={props.onDryRunScan}
          onConfirmPreview={props.onConfirmPreview}
          onSafePrune={props.onSafePrune}
        />

        <QuietHoursAutonomyCard
          quietHours={props.preferences.quietHours}
          circuitBreaker={props.preferences.circuitBreaker}
          autonomyTicks={props.preferences.autonomyTicks}
          onUpdateQuietHours={props.onUpdateQuietHours}
          onUpdateCircuitBreaker={props.onUpdateCircuitBreaker}
          onToggleAutonomyTick={props.onToggleAutonomyTick}
        />

        <TokenEfficiencyAndResetsCard
          telemetry={props.tokenTelemetry}
          nowMs={props.nowMs}
        />

        <LiveFeed source="CORE gate queue" load={loadGateRuns}
          render={(runs) => <CoreGateWaterfall runs={runs} />} />

        <AirGapAndRollbackCard
          airGapControl={props.airGapControl}
          airGapMode={props.preferences.airGapMode}
          airGapReceipt={props.airGapReceipt ?? null}
          airGapStatus={airGapStatus}
          snapshot={props.snapshot}
          dryRunResult={props.rollbackDryRun}
          snapshotStatusMessage={props.snapshotStatusMessage}
          hasHostRollbackVerifier={props.hasHostRollbackVerifier ?? false}
          hasHostSnapshotCreator={props.hasHostSnapshotCreator ?? false}
          onToggleAirGap={props.onToggleAirGap}
          onCreateSnapshot={props.onCreateSnapshot}
          onDryRunRollback={props.onDryRunRollback}
        />
      </div>
    </section>
  );
}

export interface HostSweeperPruneRequest {
  previewId: string;
  previewHash: string;
  safeItemIds: string[];
}

export interface ProPowerPanelProps {
  airGapControl?: ReactNode;
  initialSweeperTelemetry?: StorageSweeperTelemetry;
  initialTokenTelemetry?: TokenEfficiencyTelemetry;
  initialSnapshot?: RollbackSnapshot | null;
  initialAirGapReceipt?: AirGapDispatcherReceipt | null;
  onHostSweeperScan?: (
    candidates: readonly SweeperCandidate[],
  ) => Promise<SweeperDryRunPreview> | SweeperDryRunPreview;
  onHostSweeperPrune?: (
    request: HostSweeperPruneRequest,
  ) =>
    | Promise<{ nextTelemetry: StorageSweeperTelemetry; outcome: SweeperPruneOutcome }>
    | { nextTelemetry: StorageSweeperTelemetry; outcome: SweeperPruneOutcome };
  onHostAirGapChange?: (
    enabled: boolean,
  ) => Promise<AirGapDispatcherReceipt | null> | AirGapDispatcherReceipt | null;
  onHostCreateSnapshot?: () => Promise<RollbackSnapshot> | RollbackSnapshot;
  onHostVerifyRollback?: (
    snapshot: RollbackSnapshot,
  ) => Promise<RollbackHostVerificationReceipt | null> | RollbackHostVerificationReceipt | null;
  storage?: StorageLike | null;
  nowMs?: number;
}

export function ProPowerPanel({
  initialSweeperTelemetry = DEMO_SWEEPER_TELEMETRY,
  initialTokenTelemetry = DEMO_TOKEN_TELEMETRY,
  initialSnapshot = DEMO_ROLLBACK_SNAPSHOT,
  initialAirGapReceipt = null,
  airGapControl,
  onHostSweeperScan,
  onHostSweeperPrune,
  onHostAirGapChange,
  onHostCreateSnapshot,
  onHostVerifyRollback,
  storage,
  nowMs: fixedNowMs,
}: ProPowerPanelProps) {
  const [preferences, setPreferences] = useState<ProPowerPreferences>(() =>
    loadProPowerPreferences(storage),
  );
  const [airGapReceipt, setAirGapReceipt] = useState<AirGapDispatcherReceipt | null>(
    initialAirGapReceipt,
  );
  const [airGapDisableState, setAirGapDisableState] = useState<"idle" | "pending" | "failed">("idle");
  const [sweeperTelemetry, setSweeperTelemetry] = useState<StorageSweeperTelemetry>(
    initialSweeperTelemetry,
  );
  const [scan, setScan] = useState<{ generation: number; preview: SweeperDryRunPreview } | null>(null);
  const dryRunPreview = scan?.preview ?? null;
  const [confirmedPreviewHash, setConfirmedPreviewHash] = useState<string | null>(null);
  const [lastPruneOutcome, setLastPruneOutcome] = useState<SweeperPruneOutcome | null>(null);
  const [sweeperError, setSweeperError] = useState<string | null>(null);
  const [sweeperPrunePending, setSweeperPrunePending] = useState(false);
  const [snapshot, setSnapshot] = useState<RollbackSnapshot | null>(initialSnapshot);
  const [trackedInitialSnapshot, setTrackedInitialSnapshot] = useState<RollbackSnapshot | null>(
    initialSnapshot,
  );
  const [snapshotSeq, setSnapshotSeq] = useState(1);
  const [rollbackDryRun, setRollbackDryRun] = useState<RollbackDryRunResult | null>(null);
  const [snapshotStatusMessage, setSnapshotStatusMessage] = useState<string | null>(null);
  const [clockMs, setClockMs] = useState<number>(() => Date.now());
  const nowMs = fixedNowMs ?? clockMs;
  const airGapReqSeqRef = useRef(0);
  const sweeperScanReqSeqRef = useRef(0);
  const sweeperConfirmationRef = useRef<string | null>(null);
  const sweeperPrunePendingRef = useRef(false);
  const snapshotCreateReqSeqRef = useRef(0);
  const rollbackVerifyReqSeqRef = useRef(0);
  const activeSnapshotRef = useRef<RollbackSnapshot | null>(snapshot);

  const initialSnapshotChanged =
    trackedInitialSnapshot !== initialSnapshot &&
    !(trackedInitialSnapshot === null && initialSnapshot === null) &&
    !rollbackSnapshotsMatchIdentity(trackedInitialSnapshot, initialSnapshot);
  const snapshotSource = initialSnapshotChanged ? initialSnapshot : trackedInitialSnapshot;

  let effectiveSnapshot = snapshot;
  let effectiveRollbackDryRun = rollbackDryRun;
  if (initialSnapshotChanged) {
    effectiveSnapshot = initialSnapshot;
    effectiveRollbackDryRun = null;
    setTrackedInitialSnapshot(initialSnapshot);
    setSnapshot(initialSnapshot);
    setRollbackDryRun(null);
    setSnapshotStatusMessage(null);
  }

  // eslint-disable-next-line no-restricted-syntax -- invalidate in-flight host checks only after the new snapshot commits.
  useEffect(() => {
    const prevActive = activeSnapshotRef.current;
    const activeIdentityChanged =
      prevActive !== effectiveSnapshot &&
      !(prevActive === null && effectiveSnapshot === null) &&
      !rollbackSnapshotsMatchIdentity(prevActive, effectiveSnapshot);
    activeSnapshotRef.current = effectiveSnapshot;
    if (activeIdentityChanged) {
      rollbackVerifyReqSeqRef.current += 1;
    }
  }, [effectiveSnapshot]);

  // eslint-disable-next-line no-restricted-syntax -- invalidate in-flight host snapshots when the source changes or on unmount.
  useEffect(() => {
    return () => { snapshotCreateReqSeqRef.current += 1; };
  }, [snapshotSource, onHostCreateSnapshot]);

  const hasHostSweeper = Boolean(onHostSweeperScan && onHostSweeperPrune);
  const hasHostRollbackVerifier = Boolean(onHostVerifyRollback);

  // eslint-disable-next-line no-restricted-syntax -- clock timer, stopped on cleanup or when the time is fixed.
  useEffect(() => {
    if (fixedNowMs !== undefined) return;
    return startVisibleInterval(() => setClockMs(Date.now()), 30_000);
  }, [fixedNowMs]);

  const updatePreferences = useCallback(
    (updater: (prev: ProPowerPreferences) => ProPowerPreferences) => {
      setPreferences((prev) => {
        const next = sanitizePreferences(updater(prev));
        saveProPowerPreferences(next, storage);
        return next;
      });
    },
    [storage],
  );

  const handleDryRunScan = useCallback(async () => {
    if (sweeperPrunePendingRef.current) return;
    const nowIso = new Date(nowMs).toISOString();
    const generation = ++sweeperScanReqSeqRef.current;
    sweeperConfirmationRef.current = null;
    setScan(null);
    setConfirmedPreviewHash(null);
    setLastPruneOutcome(null);
    setSweeperError(null);
    if (!onHostSweeperScan) {
      setScan({ generation, preview: buildSweeperDryRun(sweeperTelemetry.candidates, nowIso) });
      return;
    }
    try {
      const preview = await onHostSweeperScan(sweeperTelemetry.candidates);
      if (sweeperScanReqSeqRef.current !== generation) return;
      if (!isValidHostSweeperPreview(preview, sweeperTelemetry.candidates)) {
        setSweeperError("Host scan returned a simulated or inconsistent preview. Run a new scan.");
        return;
      }
      setScan({
        generation,
        preview: {
          ...preview,
          safeToPruneItems: preview.safeToPruneItems.map((item) => ({ ...item })),
          protectedItems: preview.protectedItems.map((item) => ({ ...item })),
        },
      });
    } catch {
      if (sweeperScanReqSeqRef.current === generation) {
        setSweeperError("Host scan failed. Run a new scan.");
      }
    }
  }, [nowMs, onHostSweeperScan, sweeperTelemetry.candidates]);

  const handleConfirmPreview = useCallback((previewHash: string | null) => {
    if (scan?.generation !== sweeperScanReqSeqRef.current) return;
    const confirmed = isPruneConfirmationValid(scan.preview, previewHash) ? previewHash : null;
    sweeperConfirmationRef.current = confirmed;
    setConfirmedPreviewHash(confirmed);
  }, [scan]);

  const handleSafePrune = useCallback(async () => {
    if (
      !scan || scan.generation !== sweeperScanReqSeqRef.current ||
      !isPruneConfirmationValid(scan.preview, confirmedPreviewHash) ||
      confirmedPreviewHash !== sweeperConfirmationRef.current
    ) return;
    const { preview } = scan;
    const hostPreview = preview.executionMode === "host";
    if (hostPreview ? !hasHostSweeper : Boolean(onHostSweeperPrune)) return;

    // Invalidate the generation before invoking any callback, including reentrant host callbacks.
    sweeperScanReqSeqRef.current += 1;
    sweeperConfirmationRef.current = null;
    setScan(null);
    setConfirmedPreviewHash(null);
    if (hostPreview && !isValidHostSweeperPreview(preview, sweeperTelemetry.candidates)) {
      setSweeperError("Candidate protection or identity changed. Run a new scan before pruning.");
      return;
    }
    if (hostPreview && onHostSweeperPrune) {
      const request: HostSweeperPruneRequest = {
        previewId: preview.previewId,
        previewHash: preview.previewHash,
        safeItemIds: preview.safeToPruneItems.map((item) => item.id),
      };
      const approvedIds = new Set(request.safeItemIds);
      sweeperPrunePendingRef.current = true;
      setSweeperPrunePending(true);
      try {
        const { nextTelemetry, outcome } = await onHostSweeperPrune({
          ...request,
          safeItemIds: [...request.safeItemIds],
        });
        if (outcome.junctionGuardPassed !== true) {
          setSweeperError("Host prune unverified: junction guard failed.");
          return;
        }
        if (
          outcome.executionMode !== "host" ||
          outcome.previewId !== request.previewId || outcome.previewHash !== request.previewHash ||
          !isNonNegativeCount(outcome.protectedPreservedCount) ||
          !Array.isArray(outcome.prunedIds) ||
          outcome.prunedCount !== approvedIds.size || outcome.prunedIds.length !== approvedIds.size ||
          new Set(outcome.prunedIds).size !== approvedIds.size ||
          !outcome.prunedIds.every((id) => approvedIds.has(id))
        ) {
          setSweeperError("Host prune unverified: receipt does not match the approved preview and items.");
          return;
        }
        if (!isValidHostSweeperTelemetry(nextTelemetry)) {
          setSweeperError("Host prune unverified: no valid receipt was returned.");
          return;
        }
        setSweeperTelemetry(nextTelemetry);
        setLastPruneOutcome(outcome);
      } catch {
        setSweeperError("Host prune unverified: no valid receipt was returned.");
      } finally {
        sweeperPrunePendingRef.current = false;
        setSweeperPrunePending(false);
      }
      return;
    }
    const res = executeSafePrune(
      sweeperTelemetry,
      new Date(nowMs).toISOString(),
      preview,
      confirmedPreviewHash,
      "simulated_preview",
    );
    if (!res.ok) return;
    setSweeperTelemetry(res.nextTelemetry);
    setLastPruneOutcome(res.outcome);
  }, [confirmedPreviewHash, hasHostSweeper, nowMs, onHostSweeperPrune, scan, sweeperTelemetry]);

  const handleUpdateQuietHours = useCallback(
    (patch: Partial<QuietHoursConfig>) => {
      updatePreferences((prev) => ({
        ...prev,
        quietHours: { ...prev.quietHours, ...patch },
      }));
    },
    [updatePreferences],
  );

  const handleUpdateCircuitBreaker = useCallback(
    (patch: Partial<CircuitBreakerConfig>) => {
      updatePreferences((prev) => ({
        ...prev,
        circuitBreaker: { ...prev.circuitBreaker, ...patch },
      }));
    },
    [updatePreferences],
  );

  const handleToggleAutonomyTick = useCallback(
    (tickId: string, enabled: boolean) => {
      updatePreferences((prev) => ({
        ...prev,
        autonomyTicks: { ...prev.autonomyTicks, [tickId]: enabled },
      }));
    },
    [updatePreferences],
  );

  const handleToggleAirGap = useCallback(
    async (enabled: boolean) => {
      airGapReqSeqRef.current += 1;
      const reqId = airGapReqSeqRef.current;
      if (!enabled) {
        const hasConfirmedEnforcement =
          isValidAirGapReceipt(airGapReceipt) && airGapReceipt.enforced === true;
        if (!onHostAirGapChange && !hasConfirmedEnforcement) {
          setAirGapDisableState("idle");
          setAirGapReceipt(null);
          updatePreferences((prev) => ({ ...prev, airGapMode: false }));
          return;
        }
        // Retain last confirmed Air-Gap enforcement state until host dispatcher confirms disable.
        setAirGapDisableState("pending");
        try {
          const receipt = await onHostAirGapChange?.(false);
          if (airGapReqSeqRef.current !== reqId) return;
          if (isValidAirGapReceipt(receipt) && receipt.enforced === false) {
            setAirGapReceipt(receipt);
            setAirGapDisableState("idle");
            updatePreferences((prev) => ({
              ...prev,
              airGapMode: false,
            }));
          } else {
            if (isValidAirGapReceipt(receipt) && receipt.enforced === true) {
              setAirGapReceipt(receipt);
            }
            setAirGapDisableState("failed");
          }
        } catch {
          if (airGapReqSeqRef.current === reqId) setAirGapDisableState("failed");
        }
        return;
      }

      setAirGapDisableState("idle");
      updatePreferences((prev) => ({ ...prev, airGapMode: true }));
      setAirGapReceipt(null);
      if (onHostAirGapChange) {
        try {
          const receipt = await onHostAirGapChange(true);
          if (airGapReqSeqRef.current === reqId) setAirGapReceipt(receipt ?? null);
        } catch {
          if (airGapReqSeqRef.current === reqId) setAirGapReceipt(null);
        }
      }
    },
    [airGapReceipt, onHostAirGapChange, updatePreferences],
  );

  const handleCreateSnapshot = useCallback(async () => {
    const reqId = ++snapshotCreateReqSeqRef.current;
    if (onHostCreateSnapshot) {
      try {
        const created = await onHostCreateSnapshot();
        if (snapshotCreateReqSeqRef.current !== reqId) return;
        const verified = isValidRollbackHostReceipt(created, created.hostReceipt);
        const normalized: RollbackSnapshot = {
          ...created,
          verified,
          hostReceipt: verified ? created.hostReceipt : null,
          source: "host",
        };
        rollbackVerifyReqSeqRef.current += 1;
        activeSnapshotRef.current = normalized;
        setSnapshot(normalized);
        setRollbackDryRun(null);
        setSnapshotStatusMessage(
          verified
            ? `Host snapshot ${normalized.id} created and receipt-verified for build ${normalized.buildSha}.`
            : `Host snapshot ${normalized.id} created for build ${normalized.buildSha} (awaiting host verification receipt).`,
        );
      } catch {
        if (snapshotCreateReqSeqRef.current === reqId) {
          setSnapshotStatusMessage("Host snapshot creation failed; previous snapshot retained.");
        }
      }
      return;
    }
    const base = effectiveSnapshot ?? DEMO_ROLLBACK_SNAPSHOT;
    const next = createNextSnapshot(base, new Date(nowMs).toISOString(), snapshotSeq);
    rollbackVerifyReqSeqRef.current += 1;
    activeSnapshotRef.current = next;
    setSnapshot(next);
    setSnapshotSeq((n) => n + 1);
    setRollbackDryRun(null);
    setSnapshotStatusMessage(
      `Simulation / Preview Only: draft snapshot ${next.id} created for build ${next.buildSha} (not cryptographically verified; connect host verification callback).`,
    );
  }, [effectiveSnapshot, nowMs, onHostCreateSnapshot, snapshotSeq]);

  const handleDryRunRollback = useCallback(async () => {
    const requestedSnapshot = activeSnapshotRef.current;
    if (!requestedSnapshot) return;
    const nowIso = new Date(nowMs).toISOString();
    const reqId = ++rollbackVerifyReqSeqRef.current;
    if (onHostVerifyRollback) {
      let receipt: RollbackHostVerificationReceipt | null;
      try {
        receipt = await onHostVerifyRollback(requestedSnapshot);
      } catch {
        receipt = null;
      }
      const current = activeSnapshotRef.current;
      if (rollbackVerifyReqSeqRef.current !== reqId ||
          !current || !rollbackSnapshotsMatchIdentity(current, requestedSnapshot)) return;
      const result = buildRollbackDryRun(current, nowIso, receipt ?? null);
      const checkedSnapshot = {
        ...current,
        verified: result.integrityVerified,
        hostReceipt: result.hostReceipt,
      };
      activeSnapshotRef.current = checkedSnapshot;
      setSnapshot(checkedSnapshot);
      setRollbackDryRun(result);
      return;
    }
    setRollbackDryRun(buildRollbackDryRun(requestedSnapshot, nowIso));
  }, [nowMs, onHostVerifyRollback]);

  return (
    <ProPowerPanelView
      preferences={preferences}
      airGapControl={airGapControl}
      airGapReceipt={airGapReceipt}
      airGapStatus={resolveAirGapStatus(preferences.airGapMode, airGapReceipt, airGapDisableState)}
      sweeperTelemetry={sweeperTelemetry}
      dryRunPreview={dryRunPreview}
      confirmedPreviewHash={confirmedPreviewHash}
      lastPruneOutcome={lastPruneOutcome}
      sweeperError={sweeperError}
      sweeperPrunePending={sweeperPrunePending}
      hasHostSweeper={hasHostSweeper}
      scanOnly={Boolean(onHostSweeperScan && !onHostSweeperPrune)}
      hasHostRollbackVerifier={hasHostRollbackVerifier}
      hasHostSnapshotCreator={Boolean(onHostCreateSnapshot)}
      tokenTelemetry={initialTokenTelemetry}
      nowMs={nowMs}
      snapshot={effectiveSnapshot}
      rollbackDryRun={effectiveRollbackDryRun}
      snapshotStatusMessage={snapshotStatusMessage}
      onDryRunScan={handleDryRunScan}
      onConfirmPreview={handleConfirmPreview}
      onSafePrune={handleSafePrune}
      onUpdateQuietHours={handleUpdateQuietHours}
      onUpdateCircuitBreaker={handleUpdateCircuitBreaker}
      onToggleAutonomyTick={handleToggleAutonomyTick}
      onToggleAirGap={handleToggleAirGap}
      onCreateSnapshot={handleCreateSnapshot}
      onDryRunRollback={handleDryRunRollback}
    />
  );
}
