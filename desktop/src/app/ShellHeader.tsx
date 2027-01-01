import type { ComponentProps } from "react";
import { ShellStatus } from "../Banners";
import { GUIDE_CARD_ID } from "../CollapsibleCard";
import { preloadOnboarding } from "../lazyPanels";
import { ModeSwitcher } from "../ModeSwitcher";
import { NavTabs } from "../NavTabs";
import { PUBLIC_BRAND_TITLE } from "../releaseUx";
import { destinationOf, DESTINATIONS, type Route } from "../routeRegistry";
import type { DashboardSnapshot } from "../types";
import type { ShellModals } from "./useShellModals";
import type { ShellPreferences } from "./useShellPreferences";

interface ShellHeaderProps {
  destination: ReturnType<typeof destinationOf>;
  selectView: (id: Route) => void;
  prefs: ShellPreferences;
  modals: ShellModals;
  status: Pick<ComponentProps<typeof ShellStatus>, "connected" | "loads">;
  /// The guide card's snapshot, or undefined when the guide is hidden.
  guideSnapshot: DashboardSnapshot | null | undefined;
}

export function ShellHeader({ destination, selectView, prefs, modals, status, guideSnapshot }: ShellHeaderProps) {
  const {
    mode, minimized, guideDismissed, setOnboardingOpen,
    handleSelectMode, handleToggleMinimize, handleDismissGuide, handleRestoreGuide,
  } = prefs;
  const { setCmdkOpen, modalOpener, modeSwitcherBtnRef, onViewIntent } = modals;
  return (
    <div className="shell-header">
      <nav className="nav" aria-label={PUBLIC_BRAND_TITLE}>
        <div className="brand"><span className="mark" aria-hidden />{PUBLIC_BRAND_TITLE}</div>
        <NavTabs tabs={DESTINATIONS} active={destination} onSelect={selectView} onIntent={onViewIntent} label="Sections" orientation="horizontal" />
        <div className="nav-actions">
          <button
            type="button"
            className="fw-cmdk-trigger"
            onClick={() => setCmdkOpen(true)}
            aria-label="Open command palette"
            title="Command palette (Ctrl+K / ⌘K)"
          >
            <span>Commands</span>
            <span className="fw-mono-meta">⌘K</span>
          </button>
          <ModeSwitcher
            mode={mode}
            onSelectMode={handleSelectMode}
            onOpenOnboarding={() => setOnboardingOpen(true)}
            onOnboardingIntent={() => { if (!modalOpener.current) preloadOnboarding(); }}
            triggerRef={modeSwitcherBtnRef}
          />
        </div>
      </nav>
      <ShellStatus {...status} onOpenSettings={() => selectView("panels")}
        guide={guideSnapshot !== undefined ? {
          snap: guideSnapshot, mode, dismissed: guideDismissed, minimized: Boolean(minimized[GUIDE_CARD_ID]),
      onToggleMinimize: handleToggleMinimize, onDismiss: handleDismissGuide, onRestore: handleRestoreGuide,
    } : undefined}
  />
</div>
  );
}
