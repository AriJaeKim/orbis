// Text-first layout: a delegate/tool event renders as one compact, collapsible activity row
// instead of a full card. Collapsed shows agent, status and a one-line preview; open shows the text.

import { useState } from "react";
import { RichText } from "../../RichText";
import { formatCompactThreadLabel, type StreamEntry } from "./orchestratorPageModel";
import "./orchestratorTextLayout.css";

/** Max preview characters shown in the collapsed summary line. */
export const ACTIVITY_PREVIEW_MAX_CHARS = 96;

export function activityPreview(text: string, max = ACTIVITY_PREVIEW_MAX_CHARS): string {
  const line = (text ?? "").split(/\r?\n/).map((part) => part.trim()).find(Boolean) ?? "";
  return line.length > max ? `${line.slice(0, Math.max(0, max - 1))}…` : line;
}

/** Delegates the reader expanded; survives live updates and list remounts. */
const openRows = new Set<string>();
const ACTIVE_STATUSES = new Set(["queued", "starting", "working", "running"]);

export function DelegateActivityRow({ entry }: { entry: StreamEntry }) {
  const rawAgent = entry.agent ?? "agent";
  const label = formatCompactThreadLabel(rawAgent, { isSubagent: true });
  const preview = activityPreview(entry.text);
  const hasBody = entry.text.trim().length > 0;
  const [open, setOpen] = useState(() => openRows.has(rawAgent));
  const active = ACTIVE_STATUSES.has(entry.status ?? "");
  return (
    <li className="orch-entry orch-delegate orch-activity" data-kind="delegate">
      <details className="orch-activity-row" data-status={entry.status || undefined} open={open}
        onToggle={(event) => {
          const next = event.currentTarget.open;
          if (next) openRows.add(rawAgent);
          else openRows.delete(rawAgent);
          setOpen(next);
        }}>
        <summary>
          <span className={`orch-activity-dot${active ? " is-spinning" : ""}`} aria-hidden="true" />
          <span className="orch-agent" title={rawAgent}>
            {label}{entry.status ? ` (${entry.status})` : ""}:{" "}
          </span>
          {entry.model && <span className="orch-activity-model">{entry.model}</span>}
          {preview && <span className="orch-activity-preview">{preview}</span>}
        </summary>
        {hasBody && (
          <div className="orch-activity-body">
            <RichText text={entry.text} />
          </div>
        )}
      </details>
    </li>
  );
}
