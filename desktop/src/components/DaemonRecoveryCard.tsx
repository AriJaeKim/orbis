import { useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { errorText } from "../format";

/// Outcomes of the single-flight `start_local_daemon` command.
type StartOutcome = "ready" | "already_running" | "pending_heartbeat" | "in_flight";

const OUTCOME_TEXT: Record<StartOutcome, string> = {
  ready: "The daemon started. Reconnecting…",
  already_running: "The daemon is already running. Reconnecting…",
  pending_heartbeat: "The daemon is starting but has not reported yet.",
  in_flight: "A start is already in progress.",
};

/// Shown in the Tauri shell while the daemon link is down.
export function DaemonRecoveryCard({ onStarted }: { onStarted: () => void }) {
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<string | null>(null);
  const inFlight = useRef(false);

  const start = async () => {
    if (inFlight.current) return;
    inFlight.current = true;
    setBusy(true);
    setMessage(null);
    try {
      const { outcome } = await invoke<{ outcome: StartOutcome }>("start_local_daemon");
      setMessage(OUTCOME_TEXT[outcome]);
      if (outcome === "ready" || outcome === "already_running") onStarted();
    } catch (error) {
      setMessage(errorText(error));
    } finally {
      inFlight.current = false;
      setBusy(false);
    }
  };

  return (
    <div className="banner" data-testid="daemon-recovery-card">
      <strong>The local daemon is not connected.</strong>{" "}
      <button type="button" className="btn" onClick={() => void start()} disabled={busy} aria-busy={busy}>
        {busy ? "Starting…" : "Start local daemon"}
      </button>
      {message && <span role="status"> {message}</span>}
    </div>
  );
}
