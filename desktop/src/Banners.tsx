import { createContext, useId, useRef, useState, type ReactNode } from "react";
import { GuideBanner, guideTextFor, type GuideBannerProps } from "./CollapsibleCard";
import { pressureMessage, useMemoryPressure } from "./components/MemoryPressureBanner";
import { useLocalEstopMessage } from "./components/settings-shell/LocalEstop";

// Shared status banners: demo data when truly offline, and a live error that keeps the last live data on screen.

export function OfflineBanner({ reason }: { reason: string | null }) {
  if (!reason) return null;
  return <div className="banner" role="status" aria-live="polite"><strong>Demo data.</strong> {reason}</div>;
}

export function ErrorBanner({ error, hasLiveData, subject }: { error: string | null; hasLiveData: boolean; subject: string }) {
  if (!error) return null;
  return (
    <div className="banner error" role="alert" aria-live="polite">
      <strong>{hasLiveData ? "Refresh failed." : `Could not load ${subject}.`}</strong> {error}
      {hasLiveData ? ` Showing last live ${subject}.` : ""}
    </div>
  );
}

type Reading = { offline: string | null; error: string | null; data: unknown };
type Load = [subject: string, reading: Reading | null];
type Notice = { id: string; text: string; urgent?: boolean; action?: { label: string; run: () => void }; detail?: ReactNode };
type SlotProps = {
  loads: Load[];
  estop?: string | null;
  onOpenSettings?: () => void;
  pressure?: ReturnType<typeof useMemoryPressure>;
  guide?: GuideBannerProps;
};

// In the shell, the snapshot and active provider loads are already in the shared slot.
// A panel rendered independently still reports its own load failures.
export const ShellReportsLoads = createContext(false);
export function LoadNotice({ subject, reading }: { subject: string; reading: Reading | null }) {
  if (!reading?.offline && !reading?.error) return null;
  return <ShellReportsLoads.Consumer>
    {covered => covered ? null : <StatusSlot loads={[[subject, reading]]} />}
  </ShellReportsLoads.Consumer>;
}

export function ShellStatus({ connected, ...props }: SlotProps & { connected: boolean }) {
  const estop = useLocalEstopMessage(connected);
  const pressure = useMemoryPressure();
  return <StatusSlot {...props} estop={estop} pressure={pressure} />;
}

export function StatusSlot({ loads, estop, onOpenSettings, pressure, guide }: SlotProps) {
  const alerts: Notice[] = [];
  if (estop) alerts.push({
    id: "estop", text: estop, urgent: true,
    action: onOpenSettings && { label: "Review in Settings", run: onOpenSettings },
  });
  const host = pressure && {
    id: "pressure", text: pressureMessage(pressure), urgent: pressure.level === "critical",
    action: { label: "Dismiss", run: pressure.dismiss },
  };
  if (host?.urgent) alerts.push(host);
  const offlineReasons = new Set<string>();
  for (const [subject, load] of loads) {
    if (load?.offline && !offlineReasons.has(load.offline)) {
      offlineReasons.add(load.offline);
      alerts.push({ id: "offline-" + subject, text: "Demo data. " + load.offline });
    }
    if (load?.error) {
      const live = load.data != null && !load.offline;
      alerts.push({
        id: "error-" + subject, urgent: true,
        text: live ? `Refresh failed. ${load.error} Showing last live ${subject}.` : `Could not load ${subject}. ${load.error}`,
      });
    }
  }
  if (host && !host.urgent) alerts.push(host);
  if (guide && !guide.dismissed) alerts.push({
    id: "guide", text: guide.minimized ? "Guidance collapsed" : guideTextFor(guide.snap, guide.mode),
    detail: <GuideBanner {...guide} />,
  });
  return alerts.length ? <AlertDisclosure alerts={alerts} /> : null;
}

function AlertDisclosure({ alerts }: { alerts: Notice[] }) {
  const [open, setOpen] = useState(false);
  const listId = useId();
  const toggle = useRef<HTMLButtonElement>(null);
  const actionButton = (action: Notice["action"]) => action && (
    <button type="button" className="btn" onClick={() => { setOpen(false); action.run(); }}>{action.label}</button>
  );
  const first = alerts[0];
  const extra = alerts.length - 1;
  const label = extra ? `+${extra} alert${extra === 1 ? "" : "s"}` : "Details";
  return (
    <div className="shell-status" data-priority={first.id} data-urgent={first.urgent}
      onBlur={event => { if (event.relatedTarget && !event.currentTarget.contains(event.relatedTarget)) setOpen(false); }}
      onKeyDown={event => {
        if (open && event.key === "Escape") {
          event.stopPropagation();
          setOpen(false);
          toggle.current?.focus();
        }
      }}>
      <div className="status-line" data-testid={first.id === "estop" ? "local-estop-banner" : undefined}>
        <span role={first.urgent ? "alert" : "status"} aria-live={first.id === "estop" ? "assertive" : "polite"}
          className="status-summary" title={first.text}>{first.text}</span>
        {actionButton(first.action)}
        <button type="button" ref={toggle} className="btn status-count" aria-expanded={open}
          aria-controls={open ? listId : undefined} onClick={() => setOpen(!open)}>{label}</button>
      </div>
      {open && <ul id={listId} aria-label="All alerts" className="status-list">
        {alerts.map(alert => <li key={alert.id}>
          {alert.detail ?? alert.text}
          {alert !== first && actionButton(alert.action)}
        </li>)}
      </ul>}
    </div>
  );
}
