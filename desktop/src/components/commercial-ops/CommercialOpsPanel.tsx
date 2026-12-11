import { ByokByoSubPanel, type ByokByoSubPanelProps } from "./ByokByoSubPanel";
import {
  HealthProbeAndSupportCard,
  type HealthProbeAndSupportCardProps,
} from "./HealthProbeAndSupportCard";
import {
  Layer3MeterReceiptsCard,
  type Layer3MeterReceiptsCardProps,
} from "./Layer3MeterReceiptsCard";
import "./commercial-ops.css";

export interface CommercialOpsPanelProps {
  demoMode?: boolean;
  layer3Props?: Layer3MeterReceiptsCardProps;
  healthSupportProps?: HealthProbeAndSupportCardProps;
  byokByoSubProps?: ByokByoSubPanelProps;
}

export function CommercialOpsPanel({
  demoMode = false,
  layer3Props,
  healthSupportProps,
  byokByoSubProps,
}: CommercialOpsPanelProps) {
  return (
    <div
      className="commercial-ops-panel"
      role="region"
      aria-label="Commercial Ops: Layer-3 Telemetry, Health Probe, Support Bundle, BYOK and BYO-Sub"
      data-testid="commercial-ops-panel"
    >
      <header className="co-panel-header">
        <h1>Commercial Ops &amp; Layer-3 Controls</h1>
        <p className="co-muted">
          Harness-agnostic turn metering, host-revalidated routing receipts, headless health probe, redacted support bundles, and BYOK / BYO-Sub settings.
        </p>
      </header>

      <Layer3MeterReceiptsCard demoMode={demoMode} {...layer3Props} />
      <HealthProbeAndSupportCard demoMode={demoMode} {...healthSupportProps} />
      <ByokByoSubPanel {...byokByoSubProps} />
    </div>
  );
}
