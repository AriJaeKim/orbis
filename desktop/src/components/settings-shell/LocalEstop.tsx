import { invoke } from "@tauri-apps/api/core";
import { useEffect, useRef, useState } from "react";
import { isLiveTauri } from "../../api";
import { V1_ROUTES } from "../../generated/v1-client";

type Stop = { active: boolean; corrupt?: boolean; reason?: string | null; activated_at?: string; activated_by?: string };
type StopListener = (status: Stop) => void;
const stopListeners = new Set<StopListener>();
const stopRefreshListeners = new Set<() => void>();

function notifyStopListeners(status: Stop) {
  for (const listener of stopListeners) listener(status);
}

/** Trigger an immediate `/v1/estop` re-read across mounted ESTOP banners and controls. */
export function refreshLocalEstop(): void {
  for (const listener of stopRefreshListeners) listener();
}

// Never fall back to a browser origin. The native bridge only targets this computer.
function localRequest(method: "GET" | "POST" | "DELETE", expected?: Stop) {
  const body = expected ? { activated_at: expected.activated_at, activated_by: expected.activated_by } : {};
  const route = V1_ROUTES.getEstop;
  return invoke<Stop>("daemon_panel_request", {
    request: method === "GET" ? { method, route } : { method, route, body },
  });
}

async function readStop() {
  const status = await localRequest("GET");
  if (typeof status?.active !== "boolean" || (status.corrupt && !status.active)) throw Error();
  return status;
}

/**
 * Persistent host-specific ESTOP banner for the desktop shell outside Settings.
 * Renders nothing when inactive; shows a fail-closed alert when paused or corrupt.
 */
export function useLocalEstopMessage(connected: boolean) {
  const online = connected && isLiveTauri();
  const [status, setStatus] = useState<Stop | null>(null);
  const seq = useRef(0);

  // eslint-disable-next-line no-restricted-syntax -- poll this host's ESTOP state outside Settings on connect and focus.
  useEffect(() => {
    // A disconnect cannot confirm a resume. Keep a known stop until a fresh read clears it.
    if (!online) return;
    let active = true;
    const poll = () => {
      const id = ++seq.current;
      void readStop().then((next) => {
        if (active && id === seq.current) setStatus(next);
      }).catch(() => {
        // Leave last known paused state visible if a refresh fails.
      });
    };
    poll();
    const onStopUpdate: StopListener = (next) => {
      if (!active) return;
      seq.current += 1;
      setStatus(next);
    };
    stopListeners.add(onStopUpdate);
    stopRefreshListeners.add(poll);
    const onFocus = () => poll();
    const onVisibility = () => {
      if (typeof document !== "undefined" && !document.hidden) poll();
    };
    window.addEventListener("focus", onFocus);
    document.addEventListener("visibilitychange", onVisibility);
    return () => {
      active = false;
      stopListeners.delete(onStopUpdate);
      stopRefreshListeners.delete(poll);
      window.removeEventListener("focus", onFocus);
      document.removeEventListener("visibilitychange", onVisibility);
    };
  }, [online]);

  if (!status || (!status.active && !status.corrupt)) return null;
  if (!online) return "Emergency stop last reported on this computer. Reconnect to verify before starting work.";
  const reason = typeof status.reason === "string" && status.reason.trim() ? ` Reason: ${status.reason.trim()}.` : "";
  return status.corrupt
    ? "Emergency stop record unreadable on this computer — new work is paused fail-closed. Other computers are unaffected."
    : `Emergency stop active on this computer — new daemon work is paused.${reason} Other computers are unaffected.`;
}

export function LocalEstopBanner({
  connected,
  onOpenSettings,
}: {
  connected: boolean;
  onOpenSettings?: () => void;
}) {
  const message = useLocalEstopMessage(connected);
  if (!message) return null;
  return (
    <div
      className="banner error fw-estop-banner"
      role="alert"
      aria-live="assertive"
      data-testid="local-estop-banner"
      style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: "12px", flexWrap: "wrap" }}
    >
      <span>{message}</span>
      {onOpenSettings && (
        <button type="button" className="btn" onClick={onOpenSettings}>
          Review in Settings
        </button>
      )}
    </div>
  );
}

// The workbench shell stays mounted even while its directory is hidden.
export function useLocalEstop(connected: boolean, visible: boolean) {
  const online = connected && isLiveTauri();
  const [status, setStatus] = useState<Stop | null>(null);
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState("");
  const [confirmation, confirm] = useState<Stop | null>(null);
  const pending = useRef(false);
  const connection = useRef(0);
  const recheck = useRef(false);
  const desired = useRef<boolean | undefined>(undefined);

  async function check(record?: Stop) {
    if (pending.current) return;
    pending.current = true;
    recheck.current = false;
    const session = connection.current;
    confirm(null);
    setBusy(true);
    let failed = false;
    try {
      if (record) {
        if (record.active) {
          const current = await readStop();
          if (session !== connection.current) return;
          if (!current.active || current.corrupt || current.activated_at !== record.activated_at ||
              current.activated_by !== record.activated_by) {
            setStatus(current);
            notifyStopListeners(current);
            setError("Stop changed. Review the latest record before resuming.");
            return;
          }
        }
        desired.current = !record.active;
        try {
          await (record.active ? localRequest("DELETE", record) : localRequest("POST"));
        } catch {
          // The daemon may have committed even if transport failed.
          failed = true;
        }
      }
      if (session !== connection.current) return;
      const latest = await readStop();
      if (session !== connection.current) return;
      setStatus(latest);
      notifyStopListeners(latest);
      setError(latest.corrupt ? "The stop record is unreadable. New work is blocked." :
        failed || (desired.current !== undefined && desired.current !== latest.active)
          ? "Change unconfirmed. Showing the latest daemon reading." : "");
      desired.current = undefined;
    } catch {
      if (session !== connection.current) return;
      setStatus(null);
      setError("Emergency stop status unknown. Refresh to check again.");
    } finally {
      pending.current = false;
      setBusy(false);
      if (onlineRef.current && (session !== connection.current || recheck.current)) void check();
    }
  }

  const onlineRef = useRef(false);
  // eslint-disable-next-line no-restricted-syntax -- Reconnect only reads, including after an interrupted mutation.
  useEffect(() => {
    onlineRef.current = online;
    confirm(null);
    setStatus(null);
    const onRefresh = () => {
      if (!onlineRef.current) return;
      if (pending.current) recheck.current = true;
      else void check();
    };
    if (online) {
      stopRefreshListeners.add(onRefresh);
      void check();
    } else if (pending.current) {
      setError("Change unconfirmed. Reconnect to check emergency stop.");
    }
    return () => {
      stopRefreshListeners.delete(onRefresh);
      connection.current++;
      onlineRef.current = false;
    };
  }, [online]);
  const wasVisible = useRef(visible);
  // PanelWorkbench stays mounted outside KeepAlive. Its visible prop tracks Settings.
  // eslint-disable-next-line no-restricted-syntax -- Revalidate the local daemon when Settings returns.
  useEffect(() => {
    if (!visible) confirm(null);
    else if (!wasVisible.current && onlineRef.current) {
      if (pending.current) recheck.current = true;
      else void check();
    }
    wasVisible.current = visible;
  }, [visible]);

  const active = status?.active;
  const action = active ? "Resume new work on this computer" : "Stop new work on this computer";
  const identified = typeof status?.activated_at === "string" && status.activated_at.trim() &&
    typeof status.activated_by === "string" && status.activated_by.trim();
  if (!online) return <>
    <p className="muted">Emergency stop unavailable. Connect to the local desktop daemon.</p>
    {error && <span role="alert">{error}</span>}
  </>;
  return <section aria-label="Emergency stop" className="workbench-estop">
    <strong>Emergency stop</strong>
    <span role="status">{busy ? "Checking local daemon…" : !status ? "Unknown" :
      active ? "New work stopped on this computer" : "Local stop inactive"}</span>
    {active && <span>{identified ? `Stopped by ${status.activated_by} at ${status.activated_at}` : "Stop identity unavailable"}</span>}
    {error && <span role="alert">{error}</span>}
    {confirmation ? <>
      <span>{action}? Other computers are unaffected.</span>
      <button type="button" className="btn" onClick={() => confirm(null)}>Cancel</button>
      <button type="button" className="btn" onClick={() => void check(confirmation)}>
        {active ? "Confirm resume" : "Confirm stop"}
      </button>
    </> : <>
      {status && !busy && !status.corrupt && (!active || identified) &&
        <button type="button" className="btn" onClick={() => confirm(status)}>{action}</button>}
      <button type="button" className="btn" disabled={busy} onClick={() => void check()}>Refresh emergency stop</button>
    </>}
  </section>;
}
