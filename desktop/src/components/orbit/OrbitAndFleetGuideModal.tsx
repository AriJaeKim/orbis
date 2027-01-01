// Reusable tabbed modal explaining Orbit controls/gestures and the Fleet Nodes Legend.
// Can be opened from either Orbit `? Guide` (default tab: "controls") or Fleet `? Guide` (default tab: "legend").

import { useEffect, useRef, useState, type Ref } from "react";
import type { OrbitGuideTab, OrbitNodeRole, OrbitNodeStatus } from "./types";
import "./orbit.css";

export interface OrbitControlGuideEntry {
  control: string;
  summary: string;
}

export interface FleetRoleLegendEntry {
  role: OrbitNodeRole;
  title: string;
  ring: string;
  colorHint: string;
  description: string;
}

export interface FleetStateLegendEntry {
  status: OrbitNodeStatus;
  label: string;
  colorToken: string;
  description: string;
}

export const ORBIT_CONTROLS_GUIDE: readonly OrbitControlGuideEntry[] = [
  {
    control: "2D",
    summary:
      "Fast 2D SVG orbital projection (<16ms render, zero WebGL overhead) for Tauri desktop and mobile PWA.",
  },
  {
    control: "Labels: Compact / Full / Off",
    summary:
      "Cycles node label detail. Screen-space collision avoidance prioritizes Selected -> Active -> Hub/Providers -> Machines/Workers, nudging or suppressing lower-priority labels so zero labels overlap on 360px–430px screens.",
  },
  {
    control: "− / + / Reset",
    summary:
      "Zooms the visualizer out or in (60%–240%) or resets zoom and pan back to the centered default view.",
  },
  {
    control: "Click / Tap Node",
    summary:
      "Opens the Node Inspector with role, live status, honest utilization (Unknown is never shown as 0%), and recent route activity.",
  },
  {
    control: "Directional Routes & Flow Dots",
    summary:
      "Active routes display directional arrowheads and animated trailing flow dots; idle routes recess softly; blocked routes show dashed alerts.",
  },
  {
    control: "? Guide",
    summary:
      "Opens this tabbed reference from either the Orbit view or the Fleet view. Press Escape or click Close to dismiss.",
  },
];

export const FLEET_ROLES_LEGEND: readonly FleetRoleLegendEntry[] = [
  {
    role: "hub",
    title: "Hub",
    ring: "Ring 0 (Center)",
    colorHint: "Core anchor — status-colored ring & solid core",
    description: "Primary Fleet Watch coordinator and telemetry router at the center of the visualizer.",
  },
  {
    role: "provider",
    title: "Provider",
    ring: "Ring 1 (Inner Orbit)",
    colorHint: "Inner orbital nodes — emerald / blue / amber by live state",
    description: "AI model and quota providers (Claude, Codex, Gemini, API keys, local runtimes).",
  },
  {
    role: "machine",
    title: "Machine",
    ring: "Ring 2 (Middle Orbit)",
    colorHint: "Middle orbital nodes — diamond-accented host markers",
    description: "Workstations, remote runners, and compute hosts executing fleet workloads.",
  },
  {
    role: "harness",
    title: "Harness",
    ring: "Ring 3 (Outer Orbit)",
    colorHint: "Outer orbital worker nodes",
    description: "Agent harnesses, CLI sessions, and autonomous worker processes connected to machines and providers.",
  },
  {
    role: "safety",
    title: "Safety",
    ring: "Ring 3 (Outer Guard)",
    colorHint: "Outer shield-accented guard nodes",
    description: "Watchers, pace gates, license checks, and safety interlocks guarding routing and quotas.",
  },
];

export const FLEET_STATES_LEGEND: readonly FleetStateLegendEntry[] = [
  {
    status: "active",
    label: "Active / Routing",
    colorToken: "Emerald",
    description: "Healthy and actively carrying requests, telemetry, or live route flow.",
  },
  {
    status: "standby",
    label: "Standby / Ready",
    colorToken: "Blue",
    description: "Connected and available for dispatch, currently without active route traffic.",
  },
  {
    status: "capped",
    label: "Capped / Paced",
    colorToken: "Amber",
    description: "Approaching or at quota/pacing cap; routing is throttled or held back.",
  },
  {
    status: "offline",
    label: "Offline",
    colorToken: "Crimson",
    description: "Disconnected, unreachable, or stopped; cannot accept routed traffic.",
  },
  {
    status: "unknown",
    label: "Unknown ≠ 0%",
    colorToken: "Muted Slate",
    description:
      "Telemetry has not arrived or could not be verified. Unknown is shown explicitly and is NEVER coerced to 0%.",
  },
];

export interface OrbitAndFleetGuideModalProps {
  open: boolean;
  initialTab?: OrbitGuideTab;
  activeTab?: OrbitGuideTab;
  onTabChange?: (tab: OrbitGuideTab) => void;
  onClose: () => void;
  title?: string;
}

export interface OrbitAndFleetGuideModalViewProps {
  open: boolean;
  activeTab: OrbitGuideTab;
  onTabChange: (tab: OrbitGuideTab) => void;
  onClose: () => void;
  title?: string;
  dialogRef?: Ref<HTMLDialogElement>;
}

/**
 * Pure stateless view for OrbitAndFleetGuideModal (hook-free so Node/Vitest tests can expand handlers directly).
 */
export function OrbitAndFleetGuideModalView({
  open,
  activeTab,
  onTabChange,
  onClose,
  title = "Orbit & Fleet Guide",
  dialogRef,
}: OrbitAndFleetGuideModalViewProps) {
  if (!open) return null;

  return (
    <dialog
      ref={dialogRef}
      className="orbit-modal-backdrop"
      role="dialog"
      aria-modal="true"
      aria-labelledby="orbit-guide-title"
      data-testid="orbit-guide-backdrop"
      onCancel={(e) => {
        e.preventDefault();
        onClose();
      }}
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        className="orbit-modal"
        data-testid="orbit-guide-modal"
      >
        <div className="orbit-modal-head">
          <h2 id="orbit-guide-title">{title}</h2>
          <button
            type="button"
            className="orbit-btn"
            aria-label="Close guide"
            data-testid="orbit-guide-close"
            onClick={onClose}
          >
            Close
          </button>
        </div>

        <div className="orbit-modal-tabs" role="tablist" aria-label="Guide sections">
          <button
            type="button"
            role="tab"
            id="orbit-guide-tab-controls"
            aria-selected={activeTab === "controls"}
            aria-controls="orbit-guide-panel-controls"
            className="orbit-tab-btn"
            data-testid="orbit-tab-controls"
            onClick={() => onTabChange("controls")}
          >
            Orbit Controls
          </button>
          <button
            type="button"
            role="tab"
            id="orbit-guide-tab-legend"
            aria-selected={activeTab === "legend"}
            aria-controls="orbit-guide-panel-legend"
            className="orbit-tab-btn"
            data-testid="orbit-tab-legend"
            onClick={() => onTabChange("legend")}
          >
            Fleet Nodes Legend
          </button>
        </div>

        {activeTab === "controls" && (
          <div
            role="tabpanel"
            id="orbit-guide-panel-controls"
            aria-labelledby="orbit-guide-tab-controls"
            data-testid="orbit-panel-controls"
          >
            <p className="orbit-guide-section-title">Buttons &amp; Gestures</p>
            <ul className="orbit-guide-list">
              {ORBIT_CONTROLS_GUIDE.map((item) => (
                <li key={item.control} className="orbit-guide-item">
                  <strong>{item.control}</strong>
                  <span className="muted small">{item.summary}</span>
                </li>
              ))}
            </ul>
          </div>
        )}

        {activeTab === "legend" && (
          <div
            role="tabpanel"
            id="orbit-guide-panel-legend"
            aria-labelledby="orbit-guide-tab-legend"
            data-testid="orbit-panel-legend"
          >
            <p className="orbit-guide-section-title">Node Roles &amp; Orbital Rings</p>
            <ul className="orbit-guide-list">
              {FLEET_ROLES_LEGEND.map((entry) => (
                <li key={entry.role} className="orbit-guide-item" data-role-legend={entry.role}>
                  <div className="orbit-guide-item-head">
                    <strong>{entry.title}</strong>
                    <span className="orbit-pill">{entry.ring}</span>
                  </div>
                  <span className="small muted">{entry.colorHint}</span>
                  <span className="small">{entry.description}</span>
                </li>
              ))}
            </ul>

            <p className="orbit-guide-section-title">Live States</p>
            <ul className="orbit-guide-list">
              {FLEET_STATES_LEGEND.map((entry) => (
                <li
                  key={entry.status}
                  className={`orbit-guide-item orbit-status-${entry.status}`}
                  data-status-legend={entry.status}
                >
                  <div className="orbit-guide-item-head">
                    <span className="orbit-pill">
                      <span className="orbit-pill-dot" aria-hidden="true" />
                      {entry.label}
                    </span>
                    <span className="small muted">{entry.colorToken}</span>
                  </div>
                  <span className="small">{entry.description}</span>
                </li>
              ))}
            </ul>
          </div>
        )}
      </div>
    </dialog>
  );
}

/**
 * Shared Graph and Fleet modal. The native dialog moves focus inside and makes
 * the rest of the document inert while open.
 */
export function OrbitAndFleetGuideModal({
  open,
  initialTab = "controls",
  activeTab: controlledTab,
  onTabChange,
  onClose,
  title,
}: OrbitAndFleetGuideModalProps) {
  const [activeTab, setActiveTab] = useState<OrbitGuideTab>(initialTab);
  const dialogRef = useRef<HTMLDialogElement>(null);

  // Opening, or a new initial tab while open, selects the initial tab.
  const [synced, setSynced] = useState({ open, initialTab });
  if (synced.open !== open || synced.initialTab !== initialTab) {
    setSynced({ open, initialTab });
    if (open) setActiveTab(initialTab);
  }

  // eslint-disable-next-line no-restricted-syntax -- open the native dialog and restore focus on close.
  useEffect(() => {
    const dialog = dialogRef.current;
    if (!open || !dialog) return;
    const opener = dialog.ownerDocument.activeElement;
    dialog.showModal();
    return () => {
      dialog.close();
      // React can detach the dialog before effect cleanup, so restore explicitly.
      if (opener instanceof HTMLElement && opener.isConnected) opener.focus();
    };
  }, [open]);

  return (
    <OrbitAndFleetGuideModalView
      open={open}
      activeTab={controlledTab ?? activeTab}
      onTabChange={onTabChange ?? setActiveTab}
      onClose={onClose}
      title={title}
      dialogRef={dialogRef}
    />
  );
}
