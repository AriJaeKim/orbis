import { useId } from "react";
import { allowShippedUrl, filterShippedEntries, type ShippedDimension, type ShippedEntry } from "./shippedFeedModel";
import "./dashboardGrid.css";

interface ShippedFeedCardProps {
  entries: readonly ShippedEntry[] | null;
  filters?: Partial<Pick<ShippedEntry, ShippedDimension>>;
}

export function ShippedFeedCard({ entries, filters = {} }: ShippedFeedCardProps) {
  const headingId = useId();
  const filtered = filterShippedEntries(entries, filters);

  return (
    <section className="shipped-feed" aria-labelledby={headingId}>
      <h2 id={headingId}>Merged / Shipped</h2>
      {filtered === null ? <p>Shipped feed unavailable.</p> :
        filtered.length === 0 ? <p>No shipped pull requests.</p> : (
          <ul>
            {filtered.map(entry => {
              const url = allowShippedUrl(entry.url);
              return (
                <li key={entry.prNumber}>
                  <div>
                    {url ? <a href={url}>#{entry.prNumber}</a> : <span>#{entry.prNumber}</span>}
                    {" "}{entry.title}
                  </div>
                  <span className="shipped-feed__goal">Goal: {entry.goal}</span>
                  <span className="shipped-feed__feature">Feature: {entry.feature}</span>
                </li>
              );
            })}
          </ul>
        )}
    </section>
  );
}
