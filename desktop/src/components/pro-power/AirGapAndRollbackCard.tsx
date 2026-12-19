import type { ReactNode } from "react";
import {
  isSnapshotCryptographicallyVerified,
  isValidAirGapReceipt,
  resolveAirGapStatus,
  UNKNOWN_LABEL,
} from "./proPowerState";
import type {
  AirGapDispatcherReceipt,
  AirGapDispatcherStatus,
  RollbackDryRunResult,
  RollbackSnapshot,
} from "./types";

export interface AirGapAndRollbackCardProps {
  airGapControl?: ReactNode;
  airGapMode: boolean;
  airGapReceipt?: AirGapDispatcherReceipt | null;
  airGapStatus?: AirGapDispatcherStatus;
  snapshot: RollbackSnapshot | null;
  dryRunResult: RollbackDryRunResult | null;
  snapshotStatusMessage: string | null;
  hasHostRollbackVerifier?: boolean;
  hasHostSnapshotCreator?: boolean;
  onToggleAirGap: (enabled: boolean) => void;
  onCreateSnapshot: () => void;
  onDryRunRollback: () => void;
}

export function AirGapAndRollbackCard({
  airGapMode,
  airGapControl,
  airGapReceipt = null,
  airGapStatus: explicitAirGapStatus,
  snapshot,
  dryRunResult,
  snapshotStatusMessage,
  hasHostRollbackVerifier = false,
  hasHostSnapshotCreator = false,
  onToggleAirGap,
  onCreateSnapshot,
  onDryRunRollback,
}: AirGapAndRollbackCardProps) {
  const hasConfirmedEnforcement =
    isValidAirGapReceipt(airGapReceipt) && airGapReceipt.enforced === true;
  const airGapStatus = explicitAirGapStatus ?? resolveAirGapStatus(airGapMode, airGapReceipt);
  const snapshotVerified = dryRunResult?.verificationStatus !== "host_rejected" &&
    isSnapshotCryptographicallyVerified(snapshot);

  return (
    <article className="card pp-card" data-testid="airgap-rollback-card" aria-labelledby="pp-airgap-heading">
      <div className="pp-card-head">
        <div>
          <h2 id="pp-airgap-heading">Offline Air-Gap &amp; Rollback Snapshot Guard</h2>
          <p className="muted small">
            {airGapControl ? "Save a local-only routing preference. Cloud dispatch may still be active."
              : "Request local-only GPU and local model dispatch enforcement and verify last-known-good rollback backups via host receipts."}
          </p>
        </div>
        {airGapControl ? null : airGapStatus === "enforced" && hasConfirmedEnforcement ? (
          <span
            className="badge pp-badge-airgap"
            role="status"
            data-testid="airgap-status-badge"
          >
            AIR-GAPPED · LOCAL ONLY
          </span>
        ) : airGapStatus === "disable_pending" ? (
          <span
            className="badge pp-badge-warn"
            role="status"
            data-testid="airgap-status-badge"
          >
            {hasConfirmedEnforcement
              ? "Air-Gap Enforced · Disable Pending Dispatcher Confirmation"
              : "Air-Gap Disable Pending Dispatcher Confirmation"}
          </span>
        ) : airGapStatus === "disable_failed" ? (
          <span
            className="badge pp-badge-warn"
            role="status"
            data-testid="airgap-status-badge"
          >
            {hasConfirmedEnforcement
              ? "Air-Gap Enforced · Disable Failed"
              : "Air-Gap Disable Failed"}
          </span>
        ) : airGapStatus === "draft_pending" || (airGapStatus === "enforced" && !hasConfirmedEnforcement) ? (
          <span
            className="badge pp-badge-warn"
            role="status"
            data-testid="airgap-status-badge"
          >
            Draft / Pending Dispatcher Confirmation
          </span>
        ) : airGapStatus === "rejected" ? (
          <span
            className="badge pp-badge-warn"
            role="status"
            data-testid="airgap-status-badge"
          >
            Air-Gap Rejected by Dispatcher
          </span>
        ) : (
          <span className="badge pp-badge-neutral" data-testid="airgap-status-badge">
            Cloud + Local Routing
          </span>
        )}
      </div>

      {airGapControl ?? <div
        className={`pp-airgap-box ${
          hasConfirmedEnforcement &&
          (airGapStatus === "enforced" ||
            airGapStatus === "disable_pending" ||
            airGapStatus === "disable_failed")
            ? "pp-airgap-active"
            : ""
        }`}
      >
        <label className="pp-switch-label" htmlFor="pp-airgap-toggle">
          <input
            id="pp-airgap-toggle"
            type="checkbox"
            checked={airGapMode}
            onChange={(e) => onToggleAirGap(e.target.checked)}
          />
          <span className="strong">Offline Air-Gap Mode</span>
        </label>
        <p className="muted small pp-airgap-desc" data-testid="airgap-status-desc">
          {airGapStatus === "enforced" && hasConfirmedEnforcement
            ? `Dispatcher (${airGapReceipt.dispatcherId}) confirmed enforcement. External cloud dispatch is BLOCKED; routing strictly to local GPUs, local models, and offline test runners.`
            : airGapStatus === "disable_pending"
              ? hasConfirmedEnforcement
                ? `Air-Gap remains enforced by dispatcher (${airGapReceipt.dispatcherId}). Disable request is pending dispatcher confirmation.`
                : "Air-Gap disable request is pending dispatcher confirmation."
              : airGapStatus === "disable_failed"
                ? hasConfirmedEnforcement
                  ? `Dispatcher (${airGapReceipt.dispatcherId}) failed to confirm Air-Gap disable. Air-Gap enforcement remains active.`
                  : "Dispatcher failed to confirm Air-Gap disable. Retry or check host dispatcher status."
                : airGapStatus === "draft_pending" || (airGapStatus === "enforced" && !hasConfirmedEnforcement)
                  ? "Draft / Pending Dispatcher Confirmation: local preference saved, awaiting host dispatcher confirmation before external cloud dispatch is enforced as blocked."
                  : airGapStatus === "rejected"
                    ? "Dispatcher rejected Air-Gap enforcement. External cloud dispatch may still be active."
                    : "External cloud providers permitted within pacing caps. Enable Air-Gap to request local-only compute isolation."}
        </p>
      </div>}

      <div className="pp-section-block">
        <div className="pp-card-head">
          <h3 className="pp-subhead">Rollback Snapshot Guard</h3>
          <span
            className={`badge ${hasHostRollbackVerifier ? "pp-badge-info" : "pp-badge-warn"}`}
            data-testid="rollback-mode-badge"
          >
            {hasHostRollbackVerifier ? "Host Verification Connected" : "Simulation / Preview Only"}
          </span>
        </div>

        <dl className="facts pp-facts">
          <dt>Last-known-good SHA</dt>
          <dd className="mono" data-testid="rollback-build-sha">
            {snapshot?.buildSha || UNKNOWN_LABEL}
          </dd>
          <dt>Backup timestamp</dt>
          <dd className="mono" data-testid="rollback-archive-time">
            {snapshot?.archiveTimestampIso || UNKNOWN_LABEL}
          </dd>
          <dt>Archive SHA-256</dt>
          <dd className="mono hash" data-testid="rollback-archive-hash">
            {snapshot?.archiveSha256 || UNKNOWN_LABEL}
          </dd>
          <dt>Integrity</dt>
          <dd data-testid="rollback-integrity-cell">
            {snapshot ? (
              <span className={`badge ${snapshotVerified ? "pp-badge-safe" : "pp-badge-warn"}`}>
                {snapshotVerified
                  ? `Host-Verified (${snapshot.hostReceipt?.receiptId})`
                  : hasHostRollbackVerifier
                    ? "Unverified — Awaiting Host Receipt"
                    : "Unverified (Simulation / Preview Only)"}
              </span>
            ) : (
              UNKNOWN_LABEL
            )}
          </dd>
        </dl>

        <div className="pp-actions">
          <button
            type="button"
            className="btn pp-btn"
            data-testid="rollback-create-snapshot-btn"
            onClick={onCreateSnapshot}
          >
            {hasHostSnapshotCreator ? "Create Snapshot" : "Create Snapshot (Simulation / Preview Only)"}
          </button>
          <button
            type="button"
            className="btn primary pp-btn"
            data-testid="rollback-dry-run-btn"
            disabled={!snapshot}
            onClick={onDryRunRollback}
          >
            Dry-Run Rollback
          </button>
        </div>

        {snapshotStatusMessage && (
          <div className="pp-status-banner pp-status-info" role="status" data-testid="snapshot-created-banner">
            {snapshotStatusMessage}
          </div>
        )}

        {dryRunResult && (
          <div
            className={`pp-preview ${dryRunResult.integrityVerified ? "" : "pp-preview-warn"}`}
            role="status"
            data-testid="rollback-dry-run-result"
          >
            <div className="pp-preview-head">
              <span className="strong">
                Dry-Run Rollback ({dryRunResult.targetBuildSha})
              </span>
              <span className={`badge ${dryRunResult.integrityVerified ? "pp-badge-safe" : "pp-badge-warn"}`}>
                {dryRunResult.verificationStatus === "host_verified"
                  ? "Host-Verified (Dry-Run Only)"
                  : dryRunResult.verificationStatus === "host_rejected"
                    ? "Blocked — Host Verification Failed"
                    : "Simulation / Preview Only — Unverified"}
              </span>
            </div>
            <p className="small muted">{dryRunResult.warning}</p>
            <ol className="pp-steps-list">
              {dryRunResult.steps.map((step) => (
                <li key={step} className="small">
                  {step}
                </li>
              ))}
            </ol>
          </div>
        )}
      </div>
    </article>
  );
}
