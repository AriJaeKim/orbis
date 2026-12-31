import { invoke } from "@tauri-apps/api/core";
import { useEffect, useRef, useState } from "react";
import { isLiveTauri } from "../../api";
import { V1_ROUTES } from "../../generated/v1-client";

type Stop = { active: boolean; corrupt?: boolean; activated_at?: string; activated_by?: string };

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
    if (online) void check();
    else if (pending.current) setError("Change unconfirmed. Reconnect to check emergency stop.");
    return () => { connection.current++; onlineRef.current = false; };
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
