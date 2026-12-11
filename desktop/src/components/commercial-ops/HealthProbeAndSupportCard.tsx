import { useRef, useState } from "react";
import {
  containsRawSecret,
  requestSupportBundle,
  evaluateHealthProbeReadiness,
  formatOptionalMs,
} from "./storage";
import {
  DAEMON_IPC_FAILURE_COPY,
  DEFAULT_HEALTH_PROBE_STATE,
  DEFAULT_SUPPORT_ARTIFACTS,
  DEFAULT_SUBSYSTEM_CHECKS,
  type DaemonIpcFailure,
  type DaemonIpcFailureKind,
  type HealthProbeState,
  type ProbeReadiness,
  type SubsystemCheck,
  type SubsystemStatus,
  type SupportBundleArtifact,
  type SupportBundleExportFailure,
  type SupportBundleExportResult,
} from "./types";

export interface HealthProbeAndSupportCardProps {
  initialProbe?: HealthProbeState;
  initialArtifacts?: SupportBundleArtifact[];
  demoMode?: boolean;
  onRunHealthProbe?: (maxSnapshotAgeS: number) => Promise<Partial<HealthProbeState>> | Partial<HealthProbeState>;
  onExportSupportBundle?: (
    artifacts: SupportBundleArtifact[],
  ) => Promise<SupportBundleExportResult | SupportBundleExportFailure> | SupportBundleExportResult | SupportBundleExportFailure;
}

export type ProbeTelemetry = Pick<
  HealthProbeState,
  "snapshotAgeS" | "subsystems" | "lastProbedAt" | "ipcFailure"
>;

const VALID_IPC_FAILURE_KINDS: ReadonlySet<DaemonIpcFailureKind> = new Set([
  "timeout",
  "auth_refused",
  "unreachable",
]);

const VALID_SUBSYSTEM_STATUSES: ReadonlySet<SubsystemStatus> = new Set([
  "ok",
  "warn",
  "fail",
  "blocked",
  "unknown",
]);

const BUILTIN_SUBSYSTEM_DEPENDS_ON_DAEMON: Readonly<Record<string, boolean>> = {
  "daemon-ipc": false,
  "usage-ledger": true,
  "gate-runner": true,
  tailscale: true,
  "disk-headroom": false,
};

const REDACTED_SUBSYSTEM_DETAIL = "Subsystem diagnostic detail redacted.";

const UNKNOWN_TELEMETRY: ProbeTelemetry = {
  snapshotAgeS: null,
  lastProbedAt: null,
  ipcFailure: null,
  subsystems: DEFAULT_SUBSYSTEM_CHECKS.map(({ id, name, dependsOnDaemon }) => ({
    id,
    name,
    status: "unknown",
    detail: "Awaiting host probe.",
    latencyMs: null,
    dependsOnDaemon: Boolean(dependsOnDaemon),
  })),
};

function isSafeOperatorCopy(text: unknown): text is string {
  if (typeof text !== "string") return false;
  const trimmed = text.trim();
  if (!trimmed || trimmed.length > 240) return false;
  if (/[\r\n]/.test(trimmed)) return false;
  if (containsRawSecret(trimmed)) return false;
  if (
    /\b(?:at\s+\S+\s*\(|stack\s*:|traceback|bearer\s+\S+|authorization\s*:|password\s*=|token\s*=|secret\s*=)/i.test(
      trimmed,
    ) ||
    /(?:[A-Za-z]:\\|\\\\[A-Za-z0-9._-]+\\|file:\/\/|\/(?:[A-Za-z0-9._-]+\/)+[A-Za-z0-9._-]+|\/(?:Users|home|var|etc|tmp|opt)\/)/i.test(
      trimmed,
    ) ||
    /(?:^|[\s("'`\[{=<,:;])\/[A-Za-z0-9._-]+\.[A-Za-z0-9_-]+(?=$|[\s)"'`\]}>.,:;!?])/.test(trimmed)
  ) {
    return false;
  }
  return true;
}

function sanitizeSubsystemDetail(detail: unknown, fallback: string): string {
  if (isSafeOperatorCopy(detail)) return detail.trim();
  if (typeof detail === "string" && detail.trim().length > 0) {
    return REDACTED_SUBSYSTEM_DETAIL;
  }
  return fallback;
}

export function createDaemonIpcFailure(kind: DaemonIpcFailureKind): DaemonIpcFailure {
  const copy = DAEMON_IPC_FAILURE_COPY[kind];
  return {
    kind,
    summary: copy.summary,
    remediation: copy.remediation,
  };
}

export function sanitizeIpcFailure(
  input: Partial<DaemonIpcFailure> | null | undefined,
): DaemonIpcFailure | null {
  if (!input || typeof input !== "object") return null;
  if (!input.kind || !VALID_IPC_FAILURE_KINDS.has(input.kind)) return null;
  const fallback = DAEMON_IPC_FAILURE_COPY[input.kind];
  return {
    kind: input.kind,
    summary: isSafeOperatorCopy(input.summary) ? input.summary.trim() : fallback.summary,
    remediation: isSafeOperatorCopy(input.remediation)
      ? input.remediation.trim()
      : fallback.remediation,
  };
}

function inferIpcFailureKind(detail: unknown): DaemonIpcFailureKind {
  if (typeof detail === "string") {
    if (/\b(?:timeout|timed?\s*out|deadline|etimedout)\b/i.test(detail)) {
      return "timeout";
    }
    if (
      /\b(?:auth(?:_refused|\s+refused|\s+failed|\s+rejected)?|unauthori[sz]ed|forbidden|401|403|credential|permission\s+denied)\b/i.test(
        detail,
      )
    ) {
      return "auth_refused";
    }
  }
  return "unreachable";
}

export function normalizeHealthProbeTelemetry(raw: Partial<ProbeTelemetry>): ProbeTelemetry {
  const reported = Array.isArray(raw.subsystems) ? raw.subsystems : [];
  const daemonSub = reported.find((candidate) => candidate?.id === "daemon-ipc");
  const explicitIpcFailure = sanitizeIpcFailure(raw.ipcFailure);
  const ipcFailure: DaemonIpcFailure | null =
    explicitIpcFailure ??
    (daemonSub?.status === "fail"
      ? createDaemonIpcFailure(inferIpcFailureKind(daemonSub.detail))
      : null);

  const subsystems: SubsystemCheck[] = UNKNOWN_TELEMETRY.subsystems.map((expected) => {
    const sub = reported.find((candidate) => candidate?.id === expected.id);
    const dependsOnDaemon = Object.prototype.hasOwnProperty.call(
      BUILTIN_SUBSYSTEM_DEPENDS_ON_DAEMON,
      expected.id,
    )
      ? BUILTIN_SUBSYSTEM_DEPENDS_ON_DAEMON[expected.id]
      : typeof sub?.dependsOnDaemon === "boolean"
        ? sub.dependsOnDaemon
        : Boolean(expected.dependsOnDaemon);

    if (ipcFailure) {
      if (expected.id === "daemon-ipc") {
        return {
          ...expected,
          dependsOnDaemon: false,
          status: "fail",
          detail: ipcFailure.summary,
          latencyMs: null,
        };
      }
      if (dependsOnDaemon) {
        return {
          ...expected,
          dependsOnDaemon: true,
          status: "blocked",
          detail: "Blocked until Daemon IPC is restored.",
          latencyMs: null,
        };
      }
    }

    if (!sub || !VALID_SUBSYSTEM_STATUSES.has(sub.status)) {
      return { ...expected, dependsOnDaemon };
    }
    const status: SubsystemStatus =
      !ipcFailure && sub.status === "blocked" ? "unknown" : sub.status;
    return {
      ...expected,
      dependsOnDaemon,
      status,
      detail: sanitizeSubsystemDetail(sub.detail, expected.detail),
      latencyMs:
        typeof sub.latencyMs === "number" && Number.isFinite(sub.latencyMs)
          ? sub.latencyMs
          : null,
    };
  });

  return {
    snapshotAgeS:
      !ipcFailure &&
      typeof raw.snapshotAgeS === "number" &&
      Number.isFinite(raw.snapshotAgeS) &&
      raw.snapshotAgeS >= 0
        ? raw.snapshotAgeS
        : null,
    subsystems,
    lastProbedAt: typeof raw.lastProbedAt === "string" ? raw.lastProbedAt : null,
    ipcFailure,
  };
}

export async function requestHealthProbe(
  maxAge: number,
  runProbe: HealthProbeAndSupportCardProps["onRunHealthProbe"],
): Promise<{ probe: ProbeTelemetry } | { error: string }> {
  if (!runProbe) return { error: "Host backend unavailable for the health probe." };
  try {
    const response = await runProbe(maxAge);
    const explicitIpcFailure = sanitizeIpcFailure(response?.ipcFailure);
    const reported = Array.isArray(response?.subsystems) ? response.subsystems : [];
    const hasValidDaemonSub = reported.some(
      (sub) => sub?.id === "daemon-ipc" && ["ok", "warn", "fail"].includes(sub.status),
    );
    if (!explicitIpcFailure && !hasValidDaemonSub) {
      return { error: "The host did not return a daemon health result." };
    }
    return {
      probe: normalizeHealthProbeTelemetry({
        snapshotAgeS: response.snapshotAgeS,
        subsystems: reported,
        lastProbedAt: response.lastProbedAt,
        ipcFailure: explicitIpcFailure,
      }),
    };
  } catch {
    return { error: "Health probe failed to reach daemon." };
  }
}

const AGE_PRESETS = [30, 60, 120] as const;

function readinessClass(readiness: ProbeReadiness): string {
  switch (readiness) {
    case "READY":
      return "co-status-ok";
    case "DEGRADED":
      return "co-status-warn";
    case "STALE":
      return "co-status-bad";
    case "UNKNOWN":
      return "co-status-muted";
  }
}

function subsystemClass(status: SubsystemStatus): string {
  switch (status) {
    case "ok":
      return "co-status-ok";
    case "warn":
      return "co-status-warn";
    case "fail":
      return "co-status-bad";
    case "blocked":
      return "co-status-blocked";
    case "unknown":
      return "co-status-muted";
  }
}

export function HealthProbeAndSupportCard({
  initialProbe = DEFAULT_HEALTH_PROBE_STATE,
  initialArtifacts = DEFAULT_SUPPORT_ARTIFACTS,
  demoMode = false,
  onRunHealthProbe,
  onExportSupportBundle,
}: HealthProbeAndSupportCardProps) {
  const [maxSnapshotAgeS, setMaxSnapshotAgeS] = useState(initialProbe.maxSnapshotAgeS);
  const [customAgeInput, setCustomAgeInput] = useState(String(initialProbe.maxSnapshotAgeS));
  const [probeStatusNote, setProbeStatusNote] = useState<string | null>(null);
  const [probeData, setProbeData] = useState<ProbeTelemetry | null>(null);
  const [probing, setProbing] = useState(false);
  const probeInFlight = useRef(false);

  const [artifacts, setArtifacts] = useState<SupportBundleArtifact[]>(initialArtifacts);
  const [exporting, setExporting] = useState(false);
  const exportInFlight = useRef(false);
  const [exportResult, setExportResult] = useState<SupportBundleExportResult | null>(null);
  const [exportError, setExportError] = useState<string | null>(null);

  const normalizedTelemetry = normalizeHealthProbeTelemetry(
    demoMode ? initialProbe : probeData ?? UNKNOWN_TELEMETRY,
  );
  const probe = {
    ...normalizedTelemetry,
    maxSnapshotAgeS,
    probing,
  };
  const readiness = evaluateHealthProbeReadiness(probe);
  const visibleSubsystems = probe.ipcFailure
    ? probe.subsystems.filter((sub) => sub.id !== "daemon-ipc")
    : probe.subsystems;
  const selectedArtifacts = artifacts.filter((a) => a.included);
  const totalEstimatedKb = selectedArtifacts.reduce((sum, a) => sum + a.estimatedKb, 0);

  function setMaxAge(seconds: number) {
    const clamped = Math.max(1, Math.min(86400, Math.round(seconds)));
    setMaxSnapshotAgeS(clamped);
    setCustomAgeInput(String(clamped));
  }

  function handleCustomAgeChange(raw: string) {
    setCustomAgeInput(raw);
    const parsed = Number(raw);
    if (Number.isFinite(parsed) && parsed >= 1) {
      setMaxSnapshotAgeS(Math.min(86400, Math.round(parsed)));
    }
  }

  async function handleRunProbe() {
    if (probeInFlight.current || demoMode) return;
    probeInFlight.current = true;
    setProbing(true);
    setProbeData(null);
    setProbeStatusNote(null);
    try {
      const result = await requestHealthProbe(maxSnapshotAgeS, onRunHealthProbe);
      if ("probe" in result) {
        setProbeData(result.probe);
        setProbeStatusNote(
          result.probe.ipcFailure
            ? result.probe.ipcFailure.summary
            : "Host health probe completed.",
        );
      } else {
        setProbeStatusNote(result.error);
      }
    } finally {
      probeInFlight.current = false;
      setProbing(false);
    }
  }

  function toggleArtifact(id: string) {
    setArtifacts((prev) =>
      prev.map((item) => (item.id === id ? { ...item, included: !item.included } : item)),
    );
  }

  async function handleExportBundle() {
    if (selectedArtifacts.length === 0 || exportInFlight.current) return;
    exportInFlight.current = true;
    setExporting(true);
    setExportResult(null);
    setExportError(null);
    try {
      const result = await requestSupportBundle(artifacts, onExportSupportBundle);
      if ("receipt" in result) setExportResult(result.receipt);
      else setExportError(result.error);
    } finally {
      exportInFlight.current = false;
      setExporting(false);
    }
  }

  return (
    <section
      className="co-card"
      aria-labelledby="co-health-support-heading"
      data-testid="health-probe-support-card"
    >
      <div className="co-card-head">
        <div className="co-card-title-group">
          <h2 id="co-health-support-heading">Headless Health Probe &amp; Support Bundle</h2>
          <p className="co-muted co-small">
            Snapshot freshness gate, subsystem readiness checks, and redacted diagnostics export.
          </p>
        </div>
        <span
          className={`co-badge co-badge-lg ${readinessClass(readiness)}`}
          data-testid="health-readiness-badge"
        >
          {demoMode ? `Demo · ${readiness}` : readiness}
        </span>
      </div>

      {/* Headless Health Probe */}
      <div className="co-subsection" aria-label="Headless Health Probe">
        <div className="co-subhead">
          <div>
            <h3>Headless Health Probe</h3>
            <p className="co-muted co-small co-mono">
              Snapshot age:{" "}
              {probe.snapshotAgeS === null ? "Unknown" : `${probe.snapshotAgeS}s`} · threshold{" "}
              --max-snapshot-age={probe.maxSnapshotAgeS}s
              {probe.lastProbedAt ? ` · probed ${probe.lastProbedAt}` : ""}
            </p>
          </div>
          <button
            type="button"
            className="co-btn co-btn-primary"
            disabled={probe.probing || demoMode}
            onClick={() => void handleRunProbe()}
          >
            {probe.probing ? "Probing…" : "Run Health Probe"}
          </button>
        </div>

        <div className="co-threshold-row">
          <span className="co-small co-muted co-mono">--max-snapshot-age</span>
          <div className="co-filter-bar" role="group" aria-label="Max snapshot age presets">
            {AGE_PRESETS.map((preset) => (
              <button
                key={preset}
                type="button"
                aria-pressed={probe.maxSnapshotAgeS === preset}
                className={`co-filter-btn${probe.maxSnapshotAgeS === preset ? " active" : ""}`}
                onClick={() => setMaxAge(preset)}
              >
                {preset}s
              </button>
            ))}
          </div>
          <label className="co-inline-field" htmlFor="co-custom-max-age">
            <span className="co-small co-muted">Custom (s)</span>
            <input
              id="co-custom-max-age"
              type="number"
              min={1}
              max={86400}
              value={customAgeInput}
              onChange={(e) => handleCustomAgeChange(e.target.value)}
              className="co-input co-input-sm co-mono"
            />
          </label>
        </div>

        {!demoMode && (probeStatusNote || !onRunHealthProbe) && (
          <p className="co-small co-muted" role="status" aria-live="polite">
            {probeStatusNote ?? "Host backend unavailable for the health probe."}
          </p>
        )}

        {probe.ipcFailure && (
          <div
            className="co-ipc-blocker"
            role="alert"
            data-testid="health-ipc-blocker"
            data-ipc-failure-kind={probe.ipcFailure.kind}
          >
            <div className="co-ipc-blocker-head">
              <span className="co-strong">
                {DAEMON_IPC_FAILURE_COPY[probe.ipcFailure.kind].title}
              </span>
              <span className="co-badge co-status-bad">
                IPC BLOCKER · {probe.ipcFailure.kind.toUpperCase()}
              </span>
            </div>
            <p className="co-small">{probe.ipcFailure.summary}</p>
            <p className="co-small co-muted">{probe.ipcFailure.remediation}</p>
          </div>
        )}

        <ul className="co-subsystem-list" aria-label="Subsystem health checks">
          {visibleSubsystems.map((sub) => (
            <li
              key={sub.id}
              className="co-subsystem-row"
              data-subsystem-id={sub.id}
              data-subsystem-status={sub.status}
            >
              <div className="co-subsystem-main">
                <span className="co-strong">{sub.name}</span>
                <span className="co-small co-muted">{sub.detail}</span>
              </div>
              <div className="co-subsystem-meta">
                <span className="co-mono co-small co-muted">
                  {sub.status === "blocked" ? "Blocked" : formatOptionalMs(sub.latencyMs)}
                </span>
                <span className={`co-badge ${subsystemClass(sub.status)}`}>
                  {sub.status.toUpperCase()}
                </span>
              </div>
            </li>
          ))}
        </ul>
      </div>

      {/* Support Bundle Exporter */}
      <div className="co-subsection" aria-label="Support Bundle Exporter">
        <div className="co-subhead">
          <div>
            <h3>Support Bundle Exporter</h3>
            <p className="co-muted co-small">
              Select sanitized diagnostic artifacts for support escalation.
            </p>
          </div>
        </div>

        <ul className="co-checklist" aria-label="Support bundle included artifacts">
          {artifacts.map((artifact) => (
            <li key={artifact.id} className="co-checklist-item">
              <label className="co-checkbox-label">
                <input
                  type="checkbox"
                  checked={artifact.included}
                  onChange={() => toggleArtifact(artifact.id)}
                />
                <span className="co-checklist-text">
                  <span className="co-mono co-strong">{artifact.filename}</span>
                  <span className="co-small co-muted">{artifact.description}</span>
                </span>
              </label>
              <span className="co-mono co-small co-muted">{artifact.estimatedKb} KB</span>
            </li>
          ))}
        </ul>

        <div className="co-bundle-summary" aria-label="Support bundle preview summary">
          <div className="co-bundle-summary-text">
            <span className="co-strong">
              Preview: {selectedArtifacts.length} of {artifacts.length} artifacts (~{totalEstimatedKb} KB)
            </span>
            <span className="co-small co-muted">
              The host exporter must confirm redaction and provide the archive SHA-256.
            </span>
          </div>
          <button
            type="button"
            className="co-btn co-btn-primary"
            disabled={exporting || selectedArtifacts.length === 0}
            onClick={() => void handleExportBundle()}
          >
            {exporting ? "Exporting…" : "Export Support Bundle"}
          </button>
        </div>

        {(exportError || !onExportSupportBundle) && (
          <p className="co-small co-muted" role="alert">
            {exportError ?? "Host backend required for redacted archive export."}
          </p>
        )}
        {exportResult && (
          <div className="co-export-receipt" role="status" aria-live="polite">
            <div className="co-export-receipt-head">
              <span className="co-strong co-mono">{exportResult.bundleName}</span>
              {exportResult.status === "partial" && <span className="co-badge co-status-warn">Partial export</span>}
              <span className="co-badge co-status-ok">Secrets &amp; PII Redacted</span>
            </div>
            <p className="co-small co-muted co-mono">
              {exportResult.includedFiles.length} files · {exportResult.totalEstimatedKb} KB ·{" "}
              SHA-256: {exportResult.sha256} · exported {exportResult.exportedAt}
            </p>
            {exportResult.manifest && (
              <ul aria-label="Exported artifact dispositions">
                {exportResult.manifest.map(({ id, filename, disposition }) => (
                  <li key={id}>{filename} · {disposition.replace("_", " ")}</li>
                ))}
              </ul>
            )}
          </div>
        )}
      </div>
    </section>
  );
}
