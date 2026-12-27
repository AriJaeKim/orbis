import { invoke } from "@tauri-apps/api/core";
import { useEffect, useRef, useState } from "react";
import { isLiveTauri } from "../../api";
import { V1_ROUTES } from "../../generated/v1-client";

// Never fall back to a browser origin: it could be another computer.
function localRequest(method: "GET" | "POST" | "DELETE") {
  const route = V1_ROUTES.getEstop;
  return invoke<{ active: boolean; corrupt?: boolean }>("daemon_panel_request", {
    request: method === "POST" ? { method, route, body: {} } : { method, route },
  });
}

export function LocalEstop({ connected }: { connected: boolean }) {
  return connected && isLiveTauri() ? <ConnectedEstop /> :
    <p className="muted">Emergency stop unavailable. Connect to the local desktop daemon.</p>;
}

function ConnectedEstop() {
  const [active, setActive] = useState<boolean | null>(null);
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState("");
  const [confirming, setConfirming] = useState(false);
  const revision = useRef(0);

  async function check(desired?: boolean) {
    const id = ++revision.current;
    setConfirming(false);
    setBusy(true);
    setError("");
    let failed = false;
    if (desired !== undefined) {
      try {
        await localRequest(desired ? "POST" : "DELETE");
      } catch {
        // A transport failure may come after the daemon committed the change.
        failed = true;
      }
    }
    try {
      const status = await localRequest("GET");
      if (id !== revision.current) return;
      if (typeof status?.active !== "boolean" || (status.corrupt && !status.active)) throw Error();
      setActive(status.active);
      if (status.corrupt) setError("The stop record is unreadable. New work is blocked.");
      else if (failed || (desired !== undefined && desired !== status.active)) {
        setError("Change unconfirmed. Showing the latest daemon reading.");
      }
    } catch {
      if (id !== revision.current) return;
      setActive(null);
      setError("Emergency stop status unknown. Refresh to check again.");
    } finally {
      if (id === revision.current) setBusy(false);
    }
  }

  // eslint-disable-next-line no-restricted-syntax -- Read the local daemon on connection and ignore late replies after disconnect.
  useEffect(() => {
    void check();
    return () => { revision.current++; };
  }, []);

  const action = active ? "Resume new work on this computer" : "Stop new work on this computer";
  return <section aria-label="Emergency stop" className="workbench-estop">
    <strong>Emergency stop</strong>
    <span role="status">{busy ? "Checking local daemon…" : active === null ? "Unknown" :
      active ? "New work stopped on this computer" : "Local stop inactive"}</span>
    {error && <span role="alert">{error}</span>}
    {confirming ? <>
      <span>{action}? Other computers are unaffected.</span>
      <button type="button" className="btn" onClick={() => setConfirming(false)}>Cancel</button>
      <button type="button" className="btn" onClick={() => void check(!active)}>
        {active ? "Confirm resume" : "Confirm stop"}
      </button>
    </> : <>
      {active !== null && !busy &&
        <button type="button" className="btn" onClick={() => setConfirming(true)}>{action}</button>}
      <button type="button" className="btn" disabled={busy} onClick={() => void check()}>Refresh emergency stop</button>
    </>}
  </section>;
}
