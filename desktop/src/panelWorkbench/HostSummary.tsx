import type { SummaryRow } from "../panelS4Feeds";

/// Daemon-read facts shown above a panel that has no matching prop. Renders nothing until the feed answers, so
/// no row ever shows a placeholder value.
export function HostSummary({ label, rows }: { label: string; rows: readonly SummaryRow[] | null }) {
  if (!rows) return null;
  return (
    <dl className="muted small" aria-label={label} data-testid="host-summary">
      {rows.map(([name, value]) => (
        <div key={name}>
          <dt>{name}</dt>
          <dd>{value}</dd>
        </div>
      ))}
    </dl>
  );
}
