import { Suspense } from "react";
import { BURN_MODE_MODELS_CARD_ID } from "../components/burn-mode-models/burnModeModelsModel";
import { COLAB_CONTROLS_CARD_ID } from "../components/colab-controls/colabControlsApi";
import { BurnModeModelsCard, ColabControlsCard, ProvidersPacing, TimelinePanel } from "../lazyPanels";
import { ProvidersSettingsSection } from "../settings/ProvidersSettingsSection";
import { buildDelegateSwimlanes } from "../timeline/swimlanes";
import { StableProviders } from "./providerCards";
import type { ThreadView } from "./threadView";
import { useDaemonConnection } from "./useDaemonConnection";

interface UsageViewProps {
  daemon: ReturnType<typeof useDaemonConnection>;
  delegateList: ThreadView["delegateList"];
  minimized: Record<string, boolean>;
  onToggleMinimize: (id: string) => void;
  canSetPacing: boolean;
  savedProvidersCount: number;
  savedProviderNotice: string | null;
  onAddProvider: () => void;
  onDismissProviderNotice: () => void;
}

export function UsageView({
  daemon, delegateList, minimized, onToggleMinimize, canSetPacing,
  savedProvidersCount, savedProviderNotice, onAddProvider, onDismissProviderNotice,
}: UsageViewProps) {
  const { snap, providers, pacing, pacingError, pendingId, busy, now, connStatus, refresh, setPacingMode } = daemon;
  return (
    <div className="stack">
      <Suspense fallback={null}>
        <TimelinePanel
          snapshot={snap?.data}
          maximizeUsage={{ connected: connStatus?.live === true }}
          nowMs={now}
          swimlanes={{ lanes: buildDelegateSwimlanes(delegateList, now) }}
        />
      </Suspense>
      <ProvidersSettingsSection
        pacingCard={
          <Suspense fallback={null}>
            <ProvidersPacing loaded={pacing} meters={snap?.data?.meters ?? null} busy={busy} pendingId={pendingId}
                             actionError={pacingError} onSetMode={canSetPacing ? setPacingMode : undefined} onRefresh={refresh} />
          </Suspense>
        }
        burnModeCard={
          <Suspense fallback={null}>
            <BurnModeModelsCard
              minimized={Boolean(minimized[BURN_MODE_MODELS_CARD_ID])}
              onToggleMinimize={onToggleMinimize}
            />
          </Suspense>
        }
        detectedProvidersCard={<StableProviders loaded={providers} />}
        savedProvidersCount={savedProvidersCount}
        savedProviderNotice={savedProviderNotice}
        onAddProvider={onAddProvider}
        onDismissProviderNotice={onDismissProviderNotice}
        colabCard={
          <Suspense fallback={null}>
            <ColabControlsCard minimized={Boolean(minimized[COLAB_CONTROLS_CARD_ID])} onToggleMinimize={onToggleMinimize} />
          </Suspense>
        }
      />
    </div>
  );
}
