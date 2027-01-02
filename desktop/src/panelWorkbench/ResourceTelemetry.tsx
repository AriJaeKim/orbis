import { V1_CLIENT } from "../generated/v1-client";
import {
  LiveFeed,
  buildChartGapSegments,
  type TelemetryEnvelopeSnapshot,
} from "./LiveFeed";
import { object } from "./panelFeedModels";
import { apiJson } from "./panelFeeds";

const TELEMETRY_POLL_MS = 15_000;
const BYTES_PER_MIB = 1_048_576;

export interface ResourceProcessSample {
  sampledAtMs: number | null;
  pid: number | null;
  cpuPercent: number | null;
  residentMiB: number | null;
}

export interface ResourceTelemetryView extends TelemetryEnvelopeSnapshot {
  samples: ResourceProcessSample[];
}

function finiteNonNeg(raw: unknown): number | null {
  return typeof raw === "number" && Number.isFinite(raw) && raw >= 0 ? raw : null;
}

export function mapResourceTelemetry(reply: unknown): ResourceTelemetryView {
  const root = object(reply);
  if (!Array.isArray(root.samples)) {
    throw new Error("Invalid resource telemetry payload");
  }
  const samples = root.samples.map((entry): ResourceProcessSample => {
    const row = typeof entry === "object" && entry !== null
      ? (entry as Record<string, unknown>)
      : {};
    const residentBytes = finiteNonNeg(row.resident_bytes);
    return {
      sampledAtMs: finiteNonNeg(row.sampled_at_ms),
      pid: finiteNonNeg(row.pid),
      cpuPercent: finiteNonNeg(row.cpu_percent),
      residentMiB: residentBytes === null ? null : residentBytes / BYTES_PER_MIB,
    };
  });
  const sensors = typeof root.sensors === "object" && root.sensors !== null
    ? (root.sensors as TelemetryEnvelopeSnapshot["sensors"])
    : undefined;
  return {
    wave_inhibit: root.wave_inhibit === true,
    sensors,
    samples,
  };
}

export async function loadResourceTelemetry(): Promise<ResourceTelemetryView> {
  return mapResourceTelemetry(await V1_CLIENT.getTelemetryResources(apiJson));
}

export default function ResourceTelemetry() {
  return (
    <section className="monitor-panel" data-testid="resource-telemetry-panel">
      <LiveFeed
        telemetryEnvelopes
        source="Resource telemetry"
        load={loadResourceTelemetry}
        pollMs={TELEMETRY_POLL_MS}
        render={(data) => {
          if (!data) {
            return <p className="muted">Resource telemetry unavailable.</p>;
          }
          const latest = data.samples.length > 0 ? data.samples[data.samples.length - 1] : null;
          const cpuSeries = data.samples.map((row) =>
            row.cpuPercent === null ? Number.NaN : row.cpuPercent,
          );
          const segments = buildChartGapSegments(cpuSeries);
          return (
            <div className="stack">
              <p className="muted small" data-testid="resource-telemetry-summary">
                {`${data.samples.length} daemon samples`
                  + (latest
                    ? ` · Latest CPU ${latest.cpuPercent === null ? "—" : `${latest.cpuPercent.toFixed(1)}%`}`
                      + ` · Resident ${latest.residentMiB === null ? "—" : `${latest.residentMiB.toFixed(1)} MiB`}`
                      + ` · PID ${latest.pid ?? "—"}`
                    : " · No daemon samples recorded yet")}
              </p>
              {segments.length > 0 && (
                <svg
                  role="img"
                  aria-label="Daemon CPU history"
                  data-testid="resource-telemetry-sparkline"
                  viewBox="0 0 160 28"
                  width={160}
                  height={28}
                >
                  <path
                    data-testid="resource-telemetry-sparkline-path"
                    d={segments.join(" ")}
                    fill="none"
                    stroke="currentColor"
                    strokeWidth={1.5}
                  />
                </svg>
              )}
            </div>
          );
        }}
      />
    </section>
  );
}
