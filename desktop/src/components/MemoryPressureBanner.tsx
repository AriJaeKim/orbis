import { useEffect, useState } from "react";
import { V1_ROUTES } from "../generated/v1-client";
import { apiJson } from "../panelWorkbench/panelFeeds";

// One banner for host memory or disk pressure, from GET /v1/doctor. Unknown readings never raise it.
// Mirrors web/assets/memory_pressure_banner.js.

const POLL_MS = 60_000;
const SEVERITY = { critical: 0, warning: 1 } as const;
const DISMISS_KEY = "fwPressureDismissed:";

export type Pressure = { kind: "memory" | "disk"; level: keyof typeof SEVERITY; key: string };
type Doctor = { memory?: { level?: unknown }; disk?: { level?: unknown }; daemon?: { started_at_ms?: unknown } } | null;

/** The worst pressure in one doctor reply, or null. Memory wins a tie. */
export function worstPressure(doctor: Doctor): Omit<Pressure, "key"> | null {
  const found = (["memory", "disk"] as const).flatMap(kind => {
    const level = doctor?.[kind]?.level;
    return level === "warning" || level === "critical" ? [{ kind, level } as const] : [];
  });
  return found.sort((a, b) => SEVERITY[a.level] - SEVERITY[b.level])[0] ?? null;
}

/** Changes what is shown only after two samples in a row agree. */
export function createPressureTracker() {
  let last: string | undefined;
  let shown: Pressure | null = null;
  return (doctor: Doctor): Pressure | null => {
    const pressure = worstPressure(doctor);
    const trigger = pressure ? `${pressure.kind}:${pressure.level}` : "";
    if (trigger === last) {
      shown = pressure && { ...pressure, key: `${trigger}:${doctor?.daemon?.started_at_ms ?? "unknown"}` };
    }
    last = trigger;
    return shown;
  };
}

export function pressureMessage({ kind, level }: Pick<Pressure, "kind" | "level">): string {
  const what = kind === "memory" ? "Host memory" : "Daemon disk space";
  return level === "critical" ? `${what} is critically low. New work may fail.` : `${what} is running low.`;
}

function wasDismissed(key: string): boolean {
  try { return sessionStorage.getItem(DISMISS_KEY + key) === "1"; } catch { return false; }
}

const loadDoctor = async () => (await apiJson("GET", V1_ROUTES.getDoctor)) as Doctor;

export function MemoryPressureBanner({ load = loadDoctor }: { load?: () => Promise<Doctor> }) {
  const [pressure, setPressure] = useState<Pressure | null>(null);
  const [dismissed, setDismissed] = useState<string | null>(null);

  // eslint-disable-next-line no-restricted-syntax -- subscribes to a timed poll of the daemon and to tab visibility
  useEffect(() => {
    const sample = createPressureTracker();
    let live = true;
    let busy = false;
    async function poll() {
      if (document.hidden || busy) return;
      busy = true;
      const doctor = await load().catch(() => null);
      busy = false;
      if (live) setPressure(sample(doctor));
    }
    void poll();
    const timer = setInterval(poll, POLL_MS);
    document.addEventListener("visibilitychange", poll);
    return () => {
      live = false;
      clearInterval(timer);
      document.removeEventListener("visibilitychange", poll);
    };
  }, [load]);

  if (!pressure || dismissed === pressure.key || wasDismissed(pressure.key)) return null;
  return (
    <div role="status" className={`banner ${pressure.level === "critical" ? "error" : "warn"}`}
      style={{ position: "fixed", left: "50%", bottom: 16, transform: "translateX(-50%)", zIndex: 60, margin: 0 }}>
      {`${pressureMessage(pressure)} `}
      <button type="button" onClick={() => {
        try { sessionStorage.setItem(DISMISS_KEY + pressure.key, "1"); } catch { /* dismissed for this view only */ }
        setDismissed(pressure.key);
      }}>Dismiss</button>
    </div>
  );
}
