import type { OrbisFlowSnapshot } from "../orbis-flowchart/orbisFlowchartState";
import { barWidth, UNAVAILABLE } from "../../format";
import { SkeletonRowList } from "../StateViews";
import type { DashboardSnapshot, ProviderConfig } from "../../types";
import {
  deriveMeterPulses,
  EMPTY_HOME_SIGNALS,
  formatColabReadiness,
  formatCountOrUnknown,
  formatGbOrUnknown,
  formatLocalLlmReadiness,
  formatMeterPctPair,
  formatPctOrUnknown,
  HOME_QUICK_LINKS,
  mergePrGateSummary,
  toneForCpuPct,
  toneForPace,
  toneForResourcePct,
  type HomeCardActionTarget,
  type HomeCockpitSignals,
  type HomeQuickDestination,
  type PulseTone,
} from "./homeCockpitModel";
import "./homeCockpit.css";

export interface HomeCockpitProps {
  snapshot: DashboardSnapshot | null;
  providers: ProviderConfig | null;
  nowMs: number;
  live: boolean;
  signals?: HomeCockpitSignals | null;
  runningWorkers?: number | null;
  totalDelegates?: number | null;
  orbisSnapshot?: OrbisFlowSnapshot | null;
  onNavigate?: (target: HomeCardActionTarget) => void;
}

function worstTone(tones: readonly PulseTone[]): PulseTone {
  if (tones.includes("bad")) return "bad";
  if (tones.includes("warn")) return "warn";
  if (tones.includes("ok")) return "ok";
  return "neutral";
}

function quickBadgeFor(
  id: HomeQuickDestination,
  opts: {
    pendingApprovals: number | null;
    openPrCount: number | null;
    onlinePeers: number | null;
    totalPeers: number | null;
    runningWorkers: number | null;
  },
): { text: string; tone: PulseTone } | null {
  if (id === "approvals" && opts.pendingApprovals !== null && opts.pendingApprovals > 0) {
    return { text: String(opts.pendingApprovals), tone: "warn" };
  }
  if (id === "peers" && opts.onlinePeers !== null && opts.totalPeers !== null) {
    return { text: `${opts.onlinePeers}/${opts.totalPeers}`, tone: opts.onlinePeers > 0 ? "ok" : "neutral" };
  }
  if (id === "backlog" && opts.openPrCount !== null && opts.openPrCount > 0) {
    return { text: `${opts.openPrCount} PR`, tone: "neutral" };
  }
  if (id === "fleet" && opts.runningWorkers !== null && opts.runningWorkers > 0) {
    return { text: `${opts.runningWorkers} run`, tone: "ok" };
  }
  return null;
}

function JumpButton({
  label,
  target,
  onNavigate,
}: {
  label: string;
  target: HomeCardActionTarget;
  onNavigate?: (target: HomeCardActionTarget) => void;
}) {
  if (!onNavigate) return null;
  return (
    <button
      type="button"
      className="home-pulse__jump"
      data-home-jump={target}
      onClick={() => onNavigate(target)}
    >
      {label} →
    </button>
  );
}

export function HomeCockpit({
  snapshot,
  providers,
  nowMs,
  live,
  signals = EMPTY_HOME_SIGNALS,
  runningWorkers = null,
  totalDelegates = null,
  orbisSnapshot = null,
  onNavigate,
}: HomeCockpitProps) {
  const s = signals ?? EMPTY_HOME_SIGNALS;
  // The shell passes `null` until its first live signal request settles; offline it stays `null`.
  const hostLoading = live && signals === null;
  const meterPulses = deriveMeterPulses(snapshot, providers, nowMs);
  const meterTone = meterPulses.length > 0
    ? worstTone(meterPulses.map((m) => toneForPace(m.paceKey)))
    : "neutral";

  const ramPct = s.doctor?.ramPct ?? s.liveSupplement?.ramPct ?? null;
  const cpuPct = s.liveSupplement?.cpuPct ?? null;
  const diskFreeGb = s.doctor?.diskFreeGb ?? null;
  const hostTone = worstTone([
    toneForResourcePct(ramPct),
    toneForCpuPct(cpuPct),
    s.doctor?.diskLevel === "critical" ? "bad" : s.doctor?.diskLevel === "warning" ? "warn" : "neutral",
  ]);

  const pendingApprovals = s.pendingApprovals;
  const workersTone: PulseTone = pendingApprovals !== null && pendingApprovals > 0
    ? "warn"
    : runningWorkers !== null && runningWorkers > 0
      ? "ok"
      : "neutral";

  const prGate = mergePrGateSummary(orbisSnapshot, s.liveSupplement);
  const prTone: PulseTone = prGate?.gateFailed !== null && prGate?.gateFailed !== undefined && prGate.gateFailed > 0
    ? "bad"
    : prGate?.gateRunning !== null && prGate?.gateRunning !== undefined && prGate.gateRunning > 0
      ? "ok"
      : "neutral";

  const colabState = formatColabReadiness(s.colab);
  const localLlmState = formatLocalLlmReadiness(s.localLlm, s.peers);
  const computeTone = worstTone([colabState.tone, localLlmState.tone]);

  const peersLabel = s.peers && s.peers.online !== null && s.peers.total !== null
    ? `${s.peers.online}/${s.peers.total} online`
    : UNAVAILABLE;

  return (
    <div className="home-cockpit" data-testid="home-cockpit">
      {onNavigate && (
        <section className="home-quick" aria-label="Quick access" data-testid="home-quick-access">
          <div className="home-cockpit__head">
            <h2 className="home-cockpit__eyebrow">Quick access</h2>
            <span className="home-cockpit__meta">1-click workspace jump</span>
          </div>
          <div className="home-quick__grid">
            {HOME_QUICK_LINKS.map((link) => {
              const badge = quickBadgeFor(link.id, {
                pendingApprovals,
                openPrCount: prGate?.openPrCount ?? null,
                onlinePeers: s.peers?.online ?? null,
                totalPeers: s.peers?.total ?? null,
                runningWorkers,
              });
              return (
                <button
                  key={link.id}
                  type="button"
                  className="home-quick__btn"
                  data-quick-target={link.id}
                  onClick={() => onNavigate(link.id)}
                >
                  <span className="home-quick__icon" aria-hidden="true">{link.icon}</span>
                  <span className="home-quick__copy">
                    <span className="home-quick__label">{link.label}</span>
                    <span className="home-quick__hint">{link.hint}</span>
                  </span>
                  {badge && (
                    <span className="home-quick__badge" data-tone={badge.tone}>
                      {badge.text}
                    </span>
                  )}
                </button>
              );
            })}
          </div>
        </section>
      )}

      <section className="home-pulse" aria-label="Operational pulse" data-testid="home-operational-pulse">
        <div className="home-cockpit__head">
          <h2 className="home-cockpit__eyebrow">Operational pulse</h2>
          <span className="home-cockpit__meta">
            {live ? "Live daemon signals" : "Snapshot / unverified"}
          </span>
        </div>

        <div className="home-pulse__grid">
          {/* 1. Provider meters / pace / resets */}
          <article className="home-pulse__card" data-tone={meterTone} data-testid="home-pulse-providers">
            <div className="home-pulse__card-head">
              <span className="home-pulse__label">
                <span className="home-pulse__dot" data-tone={meterTone} data-live={live ? "true" : "false"} aria-hidden="true" />
                Providers &amp; pace
              </span>
              <JumpButton label="Usage" target="usage" onNavigate={onNavigate} />
            </div>
            {meterPulses.length === 0 ? (
              <div className="home-pulse__primary" data-state="unknown">{UNAVAILABLE}</div>
            ) : (
              <ul className="home-pulse__rows">
                {meterPulses.slice(0, 4).map((pulse) => {
                  const width = barWidth(pulse.weekPct);
                  const tone = toneForPace(pulse.paceKey);
                  return (
                    <li key={pulse.source} className="stack home-pulse__provider">
                      <div className="home-pulse__row">
                        <strong>{pulse.name}</strong>
                        <span className="home-pulse__pill" data-tone={tone}>{pulse.paceLabel}</span>
                      </div>
                      <div className="home-pulse__row">
                        <span>{formatMeterPctPair(pulse)}</span>
                        <span>rst {pulse.resetIn}</span>
                      </div>
                      {width !== null && (
                        <div className="home-pulse__meter-track" aria-hidden="true">
                          <div className="home-pulse__meter-fill" data-tone={tone} style={{ transform: `scaleX(${width / 100})` }} />
                        </div>
                      )}
                    </li>
                  );
                })}
              </ul>
            )}
          </article>

          {/* 2. Fleet / host load & peer sync */}
          <article className="home-pulse__card" data-tone={hostTone} data-testid="home-pulse-fleet">
            <div className="home-pulse__card-head">
              <span className="home-pulse__label">
                <span className="home-pulse__dot" data-tone={hostTone} data-live={live ? "true" : "false"} aria-hidden="true" />
                Host load &amp; peers
              </span>
              <JumpButton label="Peers" target="peers" onNavigate={onNavigate} />
            </div>
            {hostLoading ? (
              <SkeletonRowList rows={3} showMeta={false} ariaLabel="Loading host load and peers" />
            ) : (
              <>
                <div
                  className="home-pulse__primary"
                  data-state={ramPct === null ? "unknown" : "known"}
                >
                  {ramPct !== null ? `RAM ${formatPctOrUnknown(ramPct)}` : UNAVAILABLE}
                </div>
                <ul className="home-pulse__rows">
                  <li className="home-pulse__row">
                    <span>CPU</span>
                    <strong>{formatPctOrUnknown(cpuPct)}</strong>
                  </li>
                  <li className="home-pulse__row">
                    <span>Disk free</span>
                    <strong>{formatGbOrUnknown(diskFreeGb)}</strong>
                  </li>
                  <li className="home-pulse__row">
                    <span>Peer sync</span>
                    <strong>{peersLabel}</strong>
                  </li>
                </ul>
              </>
            )}
          </article>

          {/* 3. Active workers & pending approvals */}
          <article className="home-pulse__card" data-tone={workersTone} data-testid="home-pulse-workers">
            <div className="home-pulse__card-head">
              <span className="home-pulse__label">
                <span className="home-pulse__dot" data-tone={workersTone} data-live={live ? "true" : "false"} aria-hidden="true" />
                Workers &amp; approvals
              </span>
              <JumpButton label="Approvals" target="approvals" onNavigate={onNavigate} />
            </div>
            <div
              className="home-pulse__primary"
              data-state={runningWorkers === null ? "unknown" : "known"}
            >
              {runningWorkers !== null ? `${runningWorkers} active` : UNAVAILABLE}
            </div>
            <ul className="home-pulse__rows">
              <li className="home-pulse__row">
                <span>Pending approvals</span>
                <strong>{formatCountOrUnknown(pendingApprovals)}</strong>
              </li>
              <li className="home-pulse__row">
                <span>Tracked delegates</span>
                <strong>{formatCountOrUnknown(totalDelegates)}</strong>
              </li>
              {onNavigate && (
                <li className="home-pulse__row">
                  <span>Inspect runs</span>
                  <button
                    type="button"
                    className="home-pulse__jump"
                    data-home-jump="subagents"
                    onClick={() => onNavigate("subagents")}
                  >
                    Subagents →
                  </button>
                </li>
              )}
            </ul>
          </article>

          {/* 4. PR / gate queue status */}
          <article className="home-pulse__card" data-tone={prTone} data-testid="home-pulse-prs">
            <div className="home-pulse__card-head">
              <span className="home-pulse__label">
                <span className="home-pulse__dot" data-tone={prTone} data-live={live ? "true" : "false"} aria-hidden="true" />
                PRs &amp; gate queue
              </span>
              <JumpButton label="Flowchart" target="flowchart" onNavigate={onNavigate} />
            </div>
            <div
              className="home-pulse__primary"
              data-state={prGate?.openPrCount === null || prGate?.openPrCount === undefined ? "unknown" : "known"}
            >
              {prGate?.openPrCount !== null && prGate?.openPrCount !== undefined
                ? `${prGate.openPrCount} open PRs`
                : UNAVAILABLE}
            </div>
            <ul className="home-pulse__rows">
              <li className="home-pulse__row">
                <span>Gate running</span>
                <strong>{formatCountOrUnknown(prGate?.gateRunning ?? null)}</strong>
              </li>
              <li className="home-pulse__row">
                <span>Gate queued</span>
                <strong>{formatCountOrUnknown(prGate?.gateQueued ?? null)}</strong>
              </li>
              <li className="home-pulse__row">
                <span>Gate failed</span>
                <strong>{formatCountOrUnknown(prGate?.gateFailed ?? null)}</strong>
              </li>
            </ul>
          </article>

          {/* 5. Colab & Local LLM readiness */}
          <article className="home-pulse__card" data-tone={computeTone} data-testid="home-pulse-compute">
            <div className="home-pulse__card-head">
              <span className="home-pulse__label">
                <span className="home-pulse__dot" data-tone={computeTone} data-live={live ? "true" : "false"} aria-hidden="true" />
                Colab &amp; local LLM
              </span>
              <JumpButton label="Fleet" target="fleet" onNavigate={onNavigate} />
            </div>
            <ul className="home-pulse__rows">
              <li className="home-pulse__row">
                <span>Colab</span>
                <span className="home-pulse__pill" data-tone={colabState.tone}>{colabState.label}</span>
              </li>
              <li className="home-pulse__row">
                <span className="muted small">{colabState.detail}</span>
              </li>
              <li className="home-pulse__row">
                <span>Local LLM</span>
                <span className="home-pulse__pill" data-tone={localLlmState.tone}>{localLlmState.label}</span>
              </li>
              <li className="home-pulse__row">
                <span className="muted small">{localLlmState.detail}</span>
              </li>
            </ul>
          </article>
        </div>
      </section>
    </div>
  );
}
