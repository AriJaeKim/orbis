// Text-first layout: a delegate/tool event renders as one compact, collapsible activity row
// instead of a full card. Collapsed shows agent, status and a one-line preview; open shows the text.

import { RichText } from "../../RichText";
import { formatCompactThreadLabel, type StreamEntry } from "./orchestratorPageModel";
import "./orchestratorTextLayout.css";

/** Max preview characters shown in the collapsed summary line. */
export const ACTIVITY_PREVIEW_MAX_CHARS = 96;

export function activityPreview(text: string, max = ACTIVITY_PREVIEW_MAX_CHARS): string {
  const line = (text ?? "").split(/\r?\n/).map((part) => part.trim()).find(Boolean) ?? "";
  return line.length > max ? `${line.slice(0, Math.max(0, max - 1))}…` : line;
}

export function DelegateActivityRow({ entry }: { entry: StreamEntry }) {
  const rawAgent = entry.agent ?? "agent";
  const label = formatCompactThreadLabel(rawAgent, { isSubagent: true });
  const preview = activityPreview(entry.text);
  const hasBody = entry.text.trim().length > 0;
  return (
    <li className="orch-entry orch-delegate orch-activity" data-kind="delegate" data-density="text">
      <details className="orch-activity-row" data-status={entry.status || undefined}>
        <summary>
          <span className="orch-activity-dot" aria-hidden="true" />
          <span className="orch-agent" title={rawAgent}>
            {label}{entry.status ? ` (${entry.status})` : ""}:{" "}
          </span>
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
