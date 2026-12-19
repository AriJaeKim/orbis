import { formatCount, formatGb, isPruneConfirmationValid, isValidHostSweeperPreview } from "./proPowerState";
import type {
  StorageSweeperTelemetry,
  SweeperDryRunPreview,
  SweeperPruneOutcome,
} from "./types";

export interface StorageSweeperCardProps {
  telemetry: StorageSweeperTelemetry;
  dryRunPreview: SweeperDryRunPreview | null;
  confirmedPreviewHash?: string | null;
  lastPruneOutcome: SweeperPruneOutcome | null;
  error?: string | null;
  prunePending?: boolean;
  hasHostSweeper?: boolean;
  previewOnly?: boolean;
  onDryRunScan: () => void;
  onConfirmPreview?: (previewHash: string | null) => void;
  onSafePrune: () => void;
}

export function StorageSweeperCard({
  telemetry,
  dryRunPreview,
  confirmedPreviewHash = null,
  lastPruneOutcome,
  error,
  prunePending = false,
  hasHostSweeper = false,
  previewOnly = false,
  onDryRunScan,
  onConfirmPreview,
  onSafePrune,
}: StorageSweeperCardProps) {
  const safeCount = dryRunPreview ? dryRunPreview.safeToPruneItems.length : 0;
  const canConfirm = !previewOnly && dryRunPreview !== null && !prunePending && (
    hasHostSweeper
      ? dryRunPreview.junctionsSkipped !== null && isValidHostSweeperPreview(dryRunPreview, telemetry.candidates)
      : dryRunPreview.executionMode === "simulated_preview"
  );
  const confirmationValid =
    canConfirm && isPruneConfirmationValid(dryRunPreview, confirmedPreviewHash);
  const pruneError = error ?? (lastPruneOutcome && lastPruneOutcome.junctionGuardPassed !== true
    ? "Safe Prune unverified: junction guard failed."
    : null);

  return (
    <article className="card pp-card" data-testid="storage-sweeper-card" aria-labelledby="pp-sweeper-heading">
      <div className="pp-card-head">
        <div>
          <h2 id="pp-sweeper-heading">Worktree &amp; Cache Sweeper</h2>
          <p className="muted small">
            {previewOnly ? "Preview idle worktrees. Merge status is unknown." :
              <>Reclaim stale merged worktrees and idle build caches (<code>rust/target</code>, temp worktrees).</>}
          </p>
        </div>
        <div className="pp-actions">
          <span
            className={`badge ${hasHostSweeper ? "pp-badge-info" : "pp-badge-warn"}`}
            data-testid="sweeper-mode-badge"
          >
            {previewOnly ? "Daemon dry run" : hasHostSweeper ? "Host Sweeper Connected" : "Simulated Preview"}
          </span>
          {!previewOnly && <span className="badge pp-badge-safe" data-testid="sweeper-safety-badge">
            Junction &amp; Active-Worktree Safe
          </span>}
        </div>
      </div>

      <div className="pp-metrics-grid" role="list" aria-label="Storage telemetry">
        <div className="pp-metric" role="listitem">
          <span className="pp-metric-label">Disk Free</span>
          <span className="pp-metric-value" data-testid="sweeper-disk-free">
            {formatGb(telemetry.diskFreeGb)}
          </span>
          <span className="pp-metric-hint">
            {previewOnly ? "Not reported" : hasHostSweeper ? "Live host volume" : "Simulated Preview volume"}
          </span>
        </div>
        <div className="pp-metric" role="listitem">
          <span className="pp-metric-label">
            {previewOnly ? "Idle Worktrees" : "Stale Merged Worktrees"}
          </span>
          <span className="pp-metric-value" data-testid="sweeper-stale-worktrees">
            {formatCount(previewOnly ? telemetry.idleWorktreesCount ?? null : telemetry.staleMergedWorktreesCount)}
          </span>
          <span className="pp-metric-hint">
            {previewOnly ? "Dry-run candidates" : "Merged branches ready to clean"}
          </span>
        </div>
        <div className="pp-metric" role="listitem">
          <span className="pp-metric-label">Idle Build Cache</span>
          <span className="pp-metric-value" data-testid="sweeper-idle-cache">
            {formatGb(telemetry.idleBuildCacheGb)}
          </span>
          <span className="pp-metric-hint">rust/target &amp; temp worktrees</span>
        </div>
      </div>

      <div className="pp-actions">
        <button
          type="button"
          className="btn pp-btn"
          data-testid="sweeper-dry-run-btn"
          disabled={prunePending}
          onClick={onDryRunScan}
        >
          Dry-Run Scan
        </button>
        <button
          type="button"
          className="btn primary pp-btn"
          data-testid="sweeper-safe-prune-btn"
          disabled={!confirmationValid}
          onClick={onSafePrune}
        >
          {previewOnly ? "Pruning disabled" : hasHostSweeper ? "Safe Prune" : "Safe Prune (Simulated Preview)"}
          {dryRunPreview && safeCount > 0 ? ` (${safeCount})` : ""}
        </button>
        <span className="chip pp-chip-guard">
          {previewOnly ? "The daemon cannot enforce the previewed set during pruning." :
            <>Never traverses junctions · Preserves active PRs &amp; locked runners</>}
        </span>
      </div>

      {!dryRunPreview && (
        <p className="muted small pp-tile-note" data-testid="sweeper-scan-required-hint">
          {previewOnly ? "Run Dry-Run Scan to preview candidates." :
            "Run Dry-Run Scan and confirm the resulting preview ID/hash before pruning."}
        </p>
      )}

      {dryRunPreview && (
        <div className="pp-preview" data-testid="sweeper-dry-run-preview" role="region" aria-label="Dry-run scan preview">
          <div className="pp-preview-head">
            <span className="strong">
              Dry-Run Preview{" "}
              {dryRunPreview.executionMode === "simulated_preview" ? "(Simulated Preview)" : "(Host Scan)"}
            </span>
            <span className="muted small">
              Preview ID <code data-testid="sweeper-preview-id">{dryRunPreview.previewId}</code> · Hash{" "}
              <code data-testid="sweeper-preview-hash">{dryRunPreview.previewHash}</code>
            </span>
            <span className="muted small">
              Reclaimable: <strong>{formatGb(dryRunPreview.totalReclaimableGb)}</strong> ·{" "}
              {formatCount(dryRunPreview.junctionsSkipped)} junction{dryRunPreview.junctionsSkipped === 1 ? "" : "s"} skipped ·{" "}
              {formatCount(dryRunPreview.activeWorktreesProtected)} active worktree
              {dryRunPreview.activeWorktreesProtected === 1 ? "" : "s"} protected
            </span>
          </div>

          <div className="pp-split-lists">
            <div className="pp-list-box">
              <h3 className="pp-subhead">
                {previewOnly ? "Candidates" : "Safe to Prune"} ({dryRunPreview.safeToPruneItems.length})
              </h3>
              {dryRunPreview.safeToPruneItems.length === 0 ? (
                <p className="muted small">
                  {previewOnly ? "No idle candidates." : "No stale items eligible for pruning."}
                </p>
              ) : (
                <ul className="pp-item-list" data-testid="sweeper-safe-list">
                  {dryRunPreview.safeToPruneItems.map((item) => (
                    <li key={item.id} className="pp-item pp-item-safe">
                      <div className="pp-item-main">
                        <span className="strong">{item.label}</span>
                        <code className="pp-path">{item.path}</code>
                      </div>
                      <span className="chip">{formatGb(item.reclaimableGb)}</span>
                    </li>
                  ))}
                </ul>
              )}
            </div>

            <div className="pp-list-box">
              <h3 className="pp-subhead">
                {previewOnly ? "Protected items" : <>Protected ({dryRunPreview.protectedItems.length})</>}
              </h3>
              {dryRunPreview.protectedItems.length === 0 ? (
                <p className="muted small">
                  {previewOnly ? "Individual protected items are not reported." : "No protected items detected."}
                </p>
              ) : (
                <ul className="pp-item-list" data-testid="sweeper-protected-list">
                  {dryRunPreview.protectedItems.map((item) => (
                    <li key={item.id} className="pp-item pp-item-protected">
                      <div className="pp-item-main">
                        <span className="strong">{item.label}</span>
                        <span className="muted small">
                          {item.protectionReason ?? "Protected by safety policy"}
                        </span>
                      </div>
                      <span className="badge pp-badge-protected">Protected</span>
                    </li>
                  ))}
                </ul>
              )}
            </div>
          </div>

          {canConfirm && safeCount > 0 && (
            <label
              className="pp-switch-label pp-confirm-box"
              htmlFor="pp-sweeper-confirm-prune"
              data-testid="sweeper-confirm-label"
            >
              <input
                id="pp-sweeper-confirm-prune"
                type="checkbox"
                data-testid="sweeper-confirm-checkbox"
                checked={confirmationValid}
                onChange={(e) => onConfirmPreview?.(e.target.checked ? dryRunPreview.previewHash : null)}
              />
              <span className="small">
                I confirm pruning {dryRunPreview.safeToPruneItems.length} previewed item
                {dryRunPreview.safeToPruneItems.length === 1 ? "" : "s"} bound to{" "}
                <code>{dryRunPreview.previewId}</code> ({dryRunPreview.previewHash})
                {dryRunPreview.executionMode === "simulated_preview" ? " — Simulated Preview only" : ""}
              </span>
            </label>
          )}
        </div>
      )}

      {pruneError && (
        <div className="pp-status-banner pp-preview-warn" role="alert" data-testid="sweeper-error">
          {pruneError}
        </div>
      )}

      {lastPruneOutcome && !pruneError && (
        <div
          className={`pp-status-banner ${lastPruneOutcome.executionMode === "host" ? "pp-status-ok" : "pp-status-info"}`}
          role="status"
          data-testid="sweeper-prune-outcome"
        >
          {lastPruneOutcome.executionMode === "host" ? (
            <>
              Safe Prune complete ({lastPruneOutcome.previewId}): removed {lastPruneOutcome.prunedCount} item
              {lastPruneOutcome.prunedCount === 1 ? "" : "s"} ({formatGb(lastPruneOutcome.reclaimedGb)} reclaimed).{" "}
              {formatCount(lastPruneOutcome.protectedPreservedCount)} protected item
              {lastPruneOutcome.protectedPreservedCount === 1 ? "" : "s"} preserved (junction guard passed).
            </>
          ) : (
            <>
              Simulated Preview — Safe Prune simulated ({lastPruneOutcome.previewId} / {lastPruneOutcome.previewHash}):
              no host files modified; would remove {lastPruneOutcome.prunedCount} item
              {lastPruneOutcome.prunedCount === 1 ? "" : "s"} ({formatGb(lastPruneOutcome.reclaimedGb)} estimated).{" "}
              {formatCount(lastPruneOutcome.protectedPreservedCount)} protected item
              {lastPruneOutcome.protectedPreservedCount === 1 ? "" : "s"} preserved (junction guard passed).
            </>
          )}
        </div>
      )}
    </article>
  );
}
