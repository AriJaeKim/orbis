import { useOnReshow } from "../../KeepAlive";
import { useCallback, useEffect, useRef, useState } from "react";
import { isLiveTauri } from "../../api";
import { isBrowserDaemonActive } from "../../browserDaemonTransport";
import { CollapsibleCard } from "../../CollapsibleCard";
import {
  COLAB_CONTROLS_CARD_ID,
  COLAB_GPU_TIERS,
  COLAB_GPU_TIER_LABELS,
  DEFAULT_COLAB_GPU_TIER,
  UNKNOWN_COLAB_STATUS,
  fetchColabStatus,
  startColabRuntime,
  stopColabRuntime,
  unwrapDaemonError,
  updateColabAlwaysActive,
  type ColabGpuTier,
  type ColabStatusSnapshot,
  type FetchLike,
} from "./colabControlsApi";
import "./colabControls.css";

export interface ColabControlsCardProps {
  minimized?: boolean;
  onToggleMinimize?: (id: string) => void;
  initialStatus?: ColabStatusSnapshot;
  fetchImpl?: FetchLike;
}

type Action = "refresh" | "start" | "stop" | "settings";

function formatCu(value: number | null): string {
  return value === null ? "Unknown" : `${value.toFixed(1)} CU`;
}

export function ColabControlsCard({
  minimized: controlledMinimized,
  onToggleMinimize,
  initialStatus,
  fetchImpl,
}: ColabControlsCardProps) {
  const [uncontrolledMinimized, setUncontrolledMinimized] = useState(false);
  const minimized = controlledMinimized ?? uncontrolledMinimized;
  const handleToggleMinimize = useCallback(
    (id: string) => {
      if (onToggleMinimize) {
        onToggleMinimize(id);
      } else {
        setUncontrolledMinimized((prev) => !prev);
      }
    },
    [onToggleMinimize],
  );

  const [status, setStatus] = useState<ColabStatusSnapshot>(() => initialStatus ?? { ...UNKNOWN_COLAB_STATUS });
  const [selectedTier, setSelectedTier] = useState<ColabGpuTier>(
    initialStatus?.gpu_tier ?? DEFAULT_COLAB_GPU_TIER,
  );
  const [busy, setBusy] = useState<Action | null>(null);
  const pending = useRef<{ action: Action } | null>(null);
  const [error, setError] = useState<string | null>(null);

  const run = useCallback(async (action: Action, request: () => Promise<ColabStatusSnapshot>) => {
    // A mutation returns its own snapshot. Only reads may be superseded on reshow.
    if (pending.current && pending.current.action !== "refresh") return;
    const owner = { action };
    pending.current = owner;
    setBusy(action);
    setError(null);
    try {
      const next = await request();
      if (pending.current !== owner) return;
      setStatus(next);
      if (action === "refresh" && next.gpu_tier) setSelectedTier(next.gpu_tier);
    } catch (err) {
      if (pending.current === owner) setError(unwrapDaemonError(err));
    } finally {
      if (pending.current === owner) {
        pending.current = null;
        setBusy(null);
      }
    }
  }, []);

  const refresh = useCallback(() => run("refresh", () => fetchColabStatus(fetchImpl)), [fetchImpl, run]);

  // eslint-disable-next-line no-restricted-syntax -- read Colab status from the daemon on mount.
  useEffect(() => {
    if (initialStatus) return;
    if (!fetchImpl && !isLiveTauri() && !isBrowserDaemonActive()) return;
    if (!fetchImpl && !isLiveTauri() && typeof fetch !== "function") return;
    void refresh();
  }, [fetchImpl, initialStatus, refresh]);
  useOnReshow(() => {
    if (!initialStatus && (fetchImpl || isLiveTauri() || isBrowserDaemonActive())) void refresh();
  });

  const stateBadgeClass =
    status.status === "running"
      ? "badge health-running"
      : status.status === "starting" || status.status === "stopping"
        ? "badge health-degraded"
        : "badge health-unknown";

  const activeTierLabel = status.gpu_tier ? COLAB_GPU_TIER_LABELS[status.gpu_tier] : "Unknown";
  const alwaysActiveLabel = status.always_active === null ? "Unknown" : status.always_active ? "On" : "Off";
  const summary = `${status.status.toUpperCase()} · GPU ${activeTierLabel} · 24/7 ${alwaysActiveLabel}`;

  return (
    <CollapsibleCard
      id={COLAB_CONTROLS_CARD_ID}
      title="Colab GPU Controls"
      summary={summary}
      headerExtra={<span className={stateBadgeClass}>{status.status}</span>}
      minimized={minimized}
      onToggleMinimize={handleToggleMinimize}
    >
      <div className="fw-colab-controls" data-testid="colab-controls-card">
        <div className="fw-colab-row">
          <label className="fw-colab-tier-field">
            <span className="muted small">GPU Tier</span>
            <select
              aria-label="Colab GPU Tier"
              value={selectedTier}
              disabled={busy !== null}
              onChange={(e) => setSelectedTier(e.target.value as ColabGpuTier)}
            >
              {COLAB_GPU_TIERS.map((tier) => (
                <option key={tier} value={tier}>
                  {COLAB_GPU_TIER_LABELS[tier]}
                </option>
              ))}
            </select>
          </label>

          <div className="fw-colab-actions">
            <button
              type="button"
              className="btn"
              disabled={busy !== null}
              onClick={() => void run("start", () => startColabRuntime(selectedTier, fetchImpl))}
            >
              {busy === "start" ? "Starting…" : "Start"}
            </button>
            <button
              type="button"
              className="btn"
              disabled={busy !== null}
              onClick={() => void run("stop", () => stopColabRuntime(fetchImpl))}
            >
              {busy === "stop" ? "Stopping…" : "Stop"}
            </button>
            <button
              type="button"
              className="btn"
              disabled={busy !== null}
              onClick={() => void refresh()}
            >
              {busy === "refresh" ? "Refreshing…" : "Refresh"}
            </button>
          </div>
        </div>

        <label className="fw-colab-toggle">
          <input
            type="checkbox"
            checked={status.always_active === true}
            ref={(node) => {
              if (node) node.indeterminate = status.always_active === null;
            }}
            disabled={busy !== null}
            onChange={(e) => void run("settings", () => updateColabAlwaysActive(e.target.checked, fetchImpl))}
          />
          <span>24/7 Always Active{status.always_active === null ? " (Unknown)" : ""}</span>
          <span className="muted small">(keeps runtime warm while under daily CU cap)</span>
        </label>

        <dl className="facts fw-colab-facts">
          <dt>Active GPU tier</dt>
          <dd className="mono">{activeTierLabel}</dd>
          <dt>Model</dt>
          <dd className="mono">{status.model ?? "Unknown"}</dd>
          <dt>Daily CU</dt>
          <dd className="mono">
            {formatCu(status.daily_settled_cu)} / {formatCu(status.daily_cu_cap)}
          </dd>
          <dt>Session CU</dt>
          <dd className="mono">
            {formatCu(status.settled_cu)} / {formatCu(status.cap_cu)}
          </dd>
        </dl>

        {error && (
          <div className="banner error fw-colab-error" role="alert" data-testid="colab-error">
            {error}
          </div>
        )}
      </div>
    </CollapsibleCard>
  );
}
