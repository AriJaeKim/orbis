// Consolidated provider pacing, custom provider connections, and cloud compute controls
// rendered below the Timeline in the Providers view.
import type { ReactNode } from "react";
import { SettingsGroup, SettingsPage } from "../SettingsPrimitives";

export interface ProvidersSettingsSectionProps {
  pacingCard: ReactNode;
  burnModeCard: ReactNode;
  detectedProvidersCard: ReactNode;
  savedProvidersCount: number;
  savedProviderNotice: string | null;
  onAddProvider: () => void;
  onDismissProviderNotice: () => void;
  colabCard: ReactNode;
}

export function ProvidersSettingsSection(props: ProvidersSettingsSectionProps) {
  const {
    pacingCard,
    burnModeCard,
    detectedProvidersCard,
    savedProvidersCount,
    savedProviderNotice,
    onAddProvider,
    onDismissProviderNotice,
    colabCard,
  } = props;

  return (
    <SettingsPage className="fw-providers-settings">
      <SettingsGroup
        id="provider-pacing"
        title="Pacing & Burn Mode"
        description="Control how each provider paces quota usage and choose which models are allowed in burn mode."
        tier="everyday"
      >
        {pacingCard}
        {burnModeCard}
      </SettingsGroup>

      <SettingsGroup
        id="provider-connections"
        title="Connected & Custom Providers"
        description="Review detected providers or add a custom endpoint. API keys stay in your environment."
        tier="everyday"
      >
        <div className="head-actions">
          <button type="button" className="btn" onClick={onAddProvider}>+ Add Provider</button>
          {savedProvidersCount > 0 && (
            <span className="muted small" data-testid="saved-provider-count">
              {savedProvidersCount} custom provider{savedProvidersCount === 1 ? "" : "s"} saved
            </span>
          )}
        </div>
        {savedProviderNotice && (
          <div className="banner" role="status" data-testid="saved-provider-notice">
            <span>{savedProviderNotice}</span>
            <button
              type="button"
              className="btn"
              onClick={onDismissProviderNotice}
              aria-label="Dismiss saved provider notice"
            >
              Dismiss
            </button>
          </div>
        )}
        {detectedProvidersCard}
      </SettingsGroup>

      <SettingsGroup
        id="compute-backends"
        title="Cloud Compute"
        description="Optional remote notebook compute settings and session controls."
        tier="advanced"
      >
        {colabCard}
      </SettingsGroup>
    </SettingsPage>
  );
}
