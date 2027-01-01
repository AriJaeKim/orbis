import type { TokenEconomicsPayload } from "../api";
import { LoadNotice } from "../Banners";
import { computeSnapshotAgeLabel } from "../cachedSnapshot";
import { CollapsibleCard } from "../CollapsibleCard";
import { HomeCockpit, type HomeCardActionTarget, type HomeCockpitSignals } from "../components/home";
import type { OrbisFlowSnapshot } from "../components/orbis-flowchart/orbisFlowchartState";
import type { CreatedProjectPayload } from "../components/project-create";
import { TokenEconomicsCard } from "../components/token-economics";
import { FRESHNESS_LABEL, type ConnectionStatus } from "../connectionRuntime";
import {
  LIVE_METERS_UNAVAILABLE_TEXT,
  LIVE_SNAPSHOT_TEXT,
  metersUnavailable,
  type DataSource,
} from "../daemonApi";
import { countdown, HEALTH_LABEL, millions, PACE_LABEL, paceOf, pct, UNKNOWN } from "../format";
import { preloadNewProject } from "../lazyPanels";
import { isDefaultUiMode } from "../releaseUx";
import type { ExperienceMode } from "../shellState";
import type { BurnPolicy, DashboardSnapshot, MeterRow, ProviderConfig } from "../types";
import { intentProps } from "../useIdlePreload";
import type { LoadState } from "./loadState";
import { StableMeterCard, Stat } from "./meterCards";
import { ProjectThreads } from "./ProjectThreads";
import {
  CachedSnapshotStatusPill,
  ConnectionBadge,
  NOT_LIVE_SNAPSHOT_TEXT,
  SourceBadge,
  UnavailableState,
} from "./statusBadges";

export function Overview(props: {
  activity?: React.ReactNode;
  snap: LoadState<DashboardSnapshot> | null;
  providers: ProviderConfig | null;
  now: number;
  busy: boolean;
  onRefresh: () => void;
  source?: DataSource | null;
  /// Step 13: transport + freshness from the connection runtime; when given, stale or cached data is never "Live".
  connection?: ConnectionStatus | null;
  mode?: ExperienceMode;
  minimized?: Record<string, boolean>;
  onToggleMinimize?: (id: string) => void;
  onRestoreGuide?: () => void;
  /// Live token-economics payload; absent or null renders the card's fail-closed Unknown state.
  tokenEconomics?: TokenEconomicsPayload;
  /// Epoch ms when a localStorage-cached live snapshot was saved (null when live or uncached).
  cachedSnapshotAtMs?: number | null;
  onNewProject?: () => void;
  onNewProjectIntent?: () => void;
  projectNotice?: string | null;
  onDismissProjectNotice?: () => void;
  createdProjects?: readonly CreatedProjectPayload[];
  onOpenProject?: (id: string) => void;
  live?: boolean;
  homeSignals?: HomeCockpitSignals | null;
  runningWorkers?: number | null;
  totalDelegates?: number | null;
  orbisSnapshot?: OrbisFlowSnapshot | null;
  onHomeNavigate?: (target: HomeCardActionTarget) => void;
}) {
  const {
    snap,
    providers,
    now,
    busy,
    onRefresh,
    source = null,
    connection = null,
    mode = "pro",
    minimized = {},
    onToggleMinimize = () => undefined,
    onRestoreGuide,
    tokenEconomics = null,
    cachedSnapshotAtMs = null,
    onNewProject,
    onNewProjectIntent = preloadNewProject,
    projectNotice = null,
    onDismissProjectNotice,
    createdProjects = [],
    onOpenProject,
    live = false,
    homeSignals = null,
    runningWorkers = null,
    totalDelegates = null,
    orbisSnapshot = null,
    onHomeNavigate,
  } = props;
  const s = snap?.data ?? null;
  const ageLabel = computeSnapshotAgeLabel(s, cachedSnapshotAtMs, now);
  const liveWithoutAge = s && source?.kind === "live" && ageLabel === null;
  // Step 13: once the connection runtime says the data is not live, the subtitle must never claim "Live daemon data".
  const notLive = connection !== null && !connection.live;
  const snapshotText = (fallback: string): string => {
    const text = s?.snapshot_text ?? fallback;
    return notLive && text === LIVE_SNAPSHOT_TEXT ? NOT_LIVE_SNAPSHOT_TEXT : text;
  };
  const subtitle = s
    ? liveWithoutAge
      ? notLive && connection
        ? `${snapshotText(LIVE_SNAPSHOT_TEXT)} · ${FRESHNESS_LABEL[connection.freshness]}`
        : snapshotText(LIVE_SNAPSHOT_TEXT)
      : `${snapshotText("Snapshot")} · updated ${ageLabel ?? UNKNOWN}`
    : snap?.error
      ? "Live data unavailable"
      : "Loading…";
  const burnFor = (row: MeterRow): BurnPolicy | null =>
    providers?.providers.find((p) => p.meter_source === row.source)?.burn_policy ?? null;
  const telemetrySummary = s ? `Weekly ${pct(s.weekly_pct)} · 5h ${pct(s.session_pct)}` : undefined;
  return (
    <section className="stack">
      <header className="head">
        <div>
          <h1>Now</h1>
          <p className="muted">{subtitle}</p>
        </div>
        <div className="head-actions">
          {onRestoreGuide && <button type="button" className="btn" onClick={onRestoreGuide}>Show GUIDE</button>}
          <ConnectionBadge status={connection} />
          <SourceBadge source={source} connection={connection} />
          {s && <span className={`badge health-${s.health}`}>{HEALTH_LABEL[s.health]}</span>}
          {onNewProject && (
            <button
              type="button"
              className={`btn primary np-cta-btn${isDefaultUiMode(mode) ? " is-prominent" : ""}`}
              data-testid="new-project-btn"
              data-prominent={isDefaultUiMode(mode) ? "true" : "false"}
              onClick={onNewProject}
              {...intentProps(onNewProjectIntent)}
            >
              + New Project
            </button>
          )}
          <button type="button" className="btn" onClick={onRefresh} disabled={busy} aria-busy={busy}
                  aria-label={busy ? "Refreshing usage data" : "Refresh usage data now"}>
            {busy ? "Refreshing…" : "Refresh"}
          </button>
        </div>
      </header>
      <CachedSnapshotStatusPill
        snapshot={s}
        source={source}
        connection={connection}
        busy={busy}
        cachedAtMs={cachedSnapshotAtMs}
        nowMs={now}
      />
      <LoadNotice subject="snapshot" reading={snap} />
      {projectNotice && (
        <div className="banner" role="status" data-testid="created-project-notice">
          <span>{projectNotice}</span>
          {onDismissProjectNotice && (
            <button
              type="button"
              className="btn"
              onClick={onDismissProjectNotice}
              aria-label="Dismiss project notice"
            >
              Dismiss
            </button>
          )}
        </div>
      )}
      <HomeCockpit
        snapshot={s}
        providers={providers}
        nowMs={now}
        live={live}
        signals={homeSignals}
        runningWorkers={runningWorkers}
        totalDelegates={totalDelegates}
        orbisSnapshot={orbisSnapshot}
        onNavigate={onHomeNavigate}
      />
      {props.activity}
      <ProjectThreads projects={createdProjects} mode={mode} onOpen={onOpenProject} />

      {!s && snap?.error && <UnavailableState subject="Usage" />}
      {s && (
        <>
          <CollapsibleCard
            id="overview-telemetry"
            title="Live Telemetry"
            summary={telemetrySummary}
            minimized={Boolean(minimized["overview-telemetry"])}
            onToggleMinimize={onToggleMinimize}
          >
            <div className="summary">
              <Stat
                label="Weekly used"
                value={pct(s.weekly_pct)}
                hint={mode === "pro" ? `Even pace ${pct(s.weekly_elapsed_pct)}` : `Resets ${s.reset ?? UNKNOWN}`}
              />
              {mode !== "new" && (
                <Stat label="Weekly left" value={millions(s.weekly_left_m)} hint={`Resets ${s.reset ?? UNKNOWN}`} />
              )}
              <Stat
                label="5h window"
                value={pct(s.session_pct)}
                hint={`${millions(s.session_left_m)} of ${millions(s.session_budget_m)} left`}
              />
              {mode === "pro" && (
                <Stat label="Pace" value={PACE_LABEL[paceOf(s.weekly_pct, s.weekly_elapsed_pct)]} hint={s.advice ?? ""} />
              )}
            </div>
          </CollapsibleCard>
          {s.error && <div className="banner warn">{s.error}</div>}
          <div className="grid">
            {s.meters.map((m) => (
              <StableMeterCard
                key={m.source}
                row={m}
                even={s.weekly_elapsed_pct}
                burn={burnFor(m)}
                resetIn={countdown(m.resets_at, now)}
                mode={mode}
                minimized={Boolean(minimized[`meter-${m.source}`])}
                onToggleMinimize={onToggleMinimize}
              />
            ))}
            {s.meters.length === 0 && (
              <p className="muted">{metersUnavailable(s) ? LIVE_METERS_UNAVAILABLE_TEXT : "No live meters are configured."}</p>
            )}
          </div>
        </>
      )}
      <TokenEconomicsCard payload={tokenEconomics} nowMs={now} />
    </section>
  );
}
