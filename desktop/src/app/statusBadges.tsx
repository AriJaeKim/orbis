import { describeCatchingUpStatus } from "../cachedSnapshot";
import {
  connectionStatusText,
  FRESHNESS_LABEL,
  TRANSPORT_LABEL,
  type ConnectionStatus,
} from "../connectionRuntime";
import { liveSourceText, SOURCE_LABEL, type DataSource } from "../daemonApi";
import { UNAVAILABLE } from "../format";
import { PUBLIC_BRAND_TITLE } from "../releaseUx";
import type { DashboardSnapshot } from "../types";

/// The polite live region that carries the data-source reason.
const SOURCE_REASON_ID = "data-source-reason";
/// Source badge text when the source was live but the connection runtime says the data is not fresh now.
export const NOT_LIVE_SOURCE_LABEL = "Not live";
/// Overview subtitle in place of LIVE_SNAPSHOT_TEXT when the connection runtime says the data is not live.
export const NOT_LIVE_SNAPSHOT_TEXT = "Daemon data";

/// Where the Overview numbers came from. The reason is fixed text from daemonApi (never a token, path or raw
/// error); it is a tooltip on the badge and is announced politely when the source changes.
export function SourceBadge({ source, connection = null }: { source: DataSource | null; connection?: ConnectionStatus | null }) {
  // A live source whose data the connection runtime no longer counts as fresh must not read "Live API".
  const notLive = source?.kind === "live" && connection !== null && !connection.live;
  const label = source ? (notLive ? NOT_LIVE_SOURCE_LABEL : SOURCE_LABEL[source.kind]) : null;
  const detail = source
    ? notLive && connection
      ? connectionStatusText(connection)
      : (source.reason ?? liveSourceText({ source: "live", fallback_reason: null }))
    : "";
  const kindClass = notLive ? "snapshot" : source?.kind;
  return (
    <>
      {source && label && (
        <span className={`badge source-${kindClass}`} title={detail} aria-describedby={SOURCE_REASON_ID}>
          {label}
        </span>
      )}
      <span id={SOURCE_REASON_ID} className="sr-only" role="status" aria-live="polite">
        {source && label ? `Data source: ${label}. ${detail}` : ""}
      </span>
    </>
  );
}

/// Transport state and data freshness, shown side by side and never merged: "Connected" alone does not mean fresh.
export function ConnectionBadge({ status }: { status: ConnectionStatus | null }) {
  if (status === null) return null;
  const text = status.live ? TRANSPORT_LABEL.connected : `${TRANSPORT_LABEL[status.transport]} · ${FRESHNESS_LABEL[status.freshness]}`;
  return (
    <span className={`badge conn-${status.transport} fresh-${status.freshness}`} title={connectionStatusText(status)}>
      {text}
    </span>
  );
}

/// Calm, honest indicator rendered when displaying a cached/stale snapshot while the daemon poll is catching up.
export function CachedSnapshotStatusPill({
  snapshot,
  source,
  connection,
  busy,
  cachedAtMs = null,
  nowMs,
}: {
  snapshot: DashboardSnapshot | null;
  source: DataSource | null;
  connection: ConnectionStatus | null;
  busy: boolean;
  cachedAtMs?: number | null;
  nowMs: number;
}) {
  const status = describeCatchingUpStatus({ snapshot, source, connection, busy, cachedAtMs, nowMs });
  if (!status.visible) return null;
  return (
    <div className="cached-pill-bar">
      <div
        className={`cached-snapshot-pill is-${status.variant}`}
        role="status"
        aria-live="polite"
        data-testid="cached-snapshot-pill"
        data-status-variant={status.variant}
      >
        <span className="cached-snapshot-dot" aria-hidden="true" />
        <span className="cached-snapshot-label">{status.label}</span>
        <span className="cached-snapshot-detail">{status.detail}</span>
      </div>
    </div>
  );
}

/// Neutral fail-closed placeholder for a panel with no data at all: every metric reads Unavailable, never 0.
export function UnavailableState({ subject }: { subject: string }) {
  return (
    <div className="empty" role="status" aria-live="polite">
      <strong>{subject} {UNAVAILABLE.toLowerCase()}.</strong> Values stay hidden until {PUBLIC_BRAND_TITLE} can read them again.
    </div>
  );
}
