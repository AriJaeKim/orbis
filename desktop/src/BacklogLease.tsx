import { useState } from "react";
import type { QueueItemClaim } from "./queueBookmarksModel";

const MINUTE_S = 60;

/** Remaining lease time in words. A passed deadline means Main reopens the task. */
export function leaseRemaining(expiresAtEpochS: number, nowMs: number): string {
  const left = Math.floor(expiresAtEpochS - nowMs / 1000);
  if (left <= 0) return "lease expired";
  const minutes = Math.floor(left / MINUTE_S);
  if (minutes < 1) return "less than 1 min left";
  return minutes < MINUTE_S ? `${minutes} min left` : `${Math.floor(minutes / MINUTE_S)} h ${minutes % MINUTE_S} min left`;
}

export function LeaseBadge({ claim, nowMs = Date.now() }: { claim: QueueItemClaim; nowMs?: number }) {
  return (
    <span className="badge" data-claim-host={claim.host} style={{ border: "1px solid var(--line, currentColor)", padding: "2px 8px" }}>
      Claimed by {claim.host}
      {claim.worker && ` (${claim.worker})`}
      {claim.expiresAtEpochS != null && ` · ${leaseRemaining(claim.expiresAtEpochS, nowMs)}`}
    </span>
  );
}

/** Two clicks, because a release lets another computer start work that may still be running. */
export function ForceReleaseButton({ id, onRelease }: { id: string; onRelease: (id: string) => Promise<unknown> }) {
  const [state, setState] = useState<"idle" | "confirm" | "busy" | "failed">("idle");
  const click = async () => {
    if (state !== "confirm") return setState("confirm");
    setState("busy");
    try {
      await onRelease(id);
      setState("idle");
    } catch {
      setState("failed");
    }
  };
  return (
    <div style={{ marginTop: "6px" }}>
      <button type="button" data-force-release={id} disabled={state === "busy"} onClick={() => void click()}>
        {state === "confirm" ? "Confirm Force Release" : "Force Release"}
      </button>
      {state === "confirm" && <span className="muted small" role="status"> The worker may still be running. Another computer can then claim this task.</span>}
      {state === "failed" && <span role="alert"> Not released. Only the Main computer can force a release.</span>}
    </div>
  );
}
