// Modals and the command palette, rendered outside the inert shell.

import { Suspense, type ComponentProps } from "react";
import { CommandPalette, type CommandPaletteAction } from "../components/CommandPalette";
import { LinkHost } from "../components/LinkHost";
import { PanelErrorBoundary } from "../components/PanelErrorBoundary";
import { AddProviderModal, NewProjectModal, OnboardingModal } from "../lazyPanels";
import type { ShellModals } from "./useShellModals";
import type { ShellPreferences } from "./useShellPreferences";

interface ShellDialogsProps {
  prefs: ShellPreferences;
  modals: ShellModals;
  commandPaletteActions: CommandPaletteAction[];
  onStartProject: ComponentProps<typeof OnboardingModal>["onStartProject"];
  onSaveProvider: ComponentProps<typeof AddProviderModal>["onSave"];
  onCreateProject: ComponentProps<typeof NewProjectModal>["onCreate"];
}

export function ShellDialogs({
  prefs, modals, commandPaletteActions, onStartProject, onSaveProvider, onCreateProject,
}: ShellDialogsProps) {
  const {
    mode, onboarding, onboardingOpen, handleCompleteOnboarding, handleSkipOnboarding, handleCancelOnboarding,
  } = prefs;
  const { cmdkOpen, setCmdkOpen, addProviderOpen, setAddProviderOpen, newProjectOpen, setNewProjectOpen } = modals;
  return (
    <>
      {onboardingOpen && (
        <PanelErrorBoundary modal name="Settings" onDismiss={handleCancelOnboarding}>
          <Suspense fallback={null}>
            <OnboardingModal
              open={onboardingOpen}
              isReopen={onboarding.completed}
              initialMode={mode}
              initialEnvelope={onboarding.proEnvelope}
              onComplete={handleCompleteOnboarding}
              onSkip={handleSkipOnboarding}
              onCancel={handleCancelOnboarding}
              onStartProject={onStartProject}
            />
          </Suspense>
        </PanelErrorBoundary>
      )}
      <LinkHost />
      <CommandPalette
        open={cmdkOpen}
        onClose={() => setCmdkOpen(false)}
        actions={commandPaletteActions}
      />
      {addProviderOpen && (
        <PanelErrorBoundary modal name="Add provider" onDismiss={() => setAddProviderOpen(false)}>
          <Suspense fallback={null}>
            <AddProviderModal
              open={addProviderOpen}
              onClose={() => setAddProviderOpen(false)}
              onSave={onSaveProvider}
            />
          </Suspense>
        </PanelErrorBoundary>
      )}
      {newProjectOpen && (
        <PanelErrorBoundary modal name="New project" onDismiss={() => setNewProjectOpen(false)}>
          <Suspense fallback={null}>
            <NewProjectModal
              open={newProjectOpen}
              mode={mode}
              onClose={() => setNewProjectOpen(false)}
              onCreate={onCreateProject}
            />
          </Suspense>
        </PanelErrorBoundary>
      )}
    </>
  );
}
