// Experience mode, onboarding, minimized cards, the guide and the theme: shell state saved in this browser.

import { useCallback, useState, type CSSProperties } from "react";
import {
  applyThemeVarsToElement,
  loadThemeStudioState,
  themeTokensToCssVars,
  type ThemeStudioState,
} from "../components/theme-studio/themeStudioState";
import { persistEnvelopeToDaemon } from "../onboardingSync";
import {
  getBrowserStorage,
  loadGuideDismissed,
  loadMinimizedMap,
  loadMode,
  loadOnboardingState,
  saveGuideDismissed,
  saveMinimizedMap,
  saveMode,
  saveOnboardingState,
  shouldShowOnboarding,
  toggleMinimizedId,
  type ExperienceMode,
  type OnboardingState,
  type ProOperatorEnvelope,
} from "../shellState";
import { useIsomorphicLayoutEffect } from "./useIsomorphicLayoutEffect";

export function useShellPreferences() {
  const [mode, setMode] = useState<ExperienceMode>(() => loadMode());
  const [onboarding, setOnboarding] = useState<OnboardingState>(() => loadOnboardingState());
  const [onboardingOpen, setOnboardingOpen] = useState(() =>
    shouldShowOnboarding(loadOnboardingState(), getBrowserStorage() !== null),
  );
  const [minimized, setMinimized] = useState<Record<string, boolean>>(() => loadMinimizedMap());
  const [guideRequested, setGuideRequested] = useState(false);
  const [guideDismissed, setGuideDismissed] = useState<boolean>(() => loadGuideDismissed());
  const [themeState, setThemeState] = useState<ThemeStudioState>(() => loadThemeStudioState());
  const themeCssVars = themeTokensToCssVars(themeState) as CSSProperties;

  useIsomorphicLayoutEffect(() => {
    if (typeof document !== "undefined") {
      applyThemeVarsToElement(themeState, document.documentElement);
    }
  }, [themeState]);

  const handleSelectMode = useCallback((nextMode: ExperienceMode) => { setMode(nextMode); saveMode(nextMode); }, []);

  const handleCompleteOnboarding = useCallback((chosenMode: ExperienceMode, proEnvelope: ProOperatorEnvelope) => {
    const nextState: OnboardingState = { completed: true, skipped: false, mode: chosenMode, proEnvelope };
    setMode(chosenMode); saveMode(chosenMode);
    setOnboarding(nextState); saveOnboardingState(nextState);
    setOnboardingOpen(false);
    if (chosenMode === "pro") void persistEnvelopeToDaemon(proEnvelope, { setOnboarding });
  }, []);

  const handleSkipOnboarding = useCallback(() => {
    const nextState: OnboardingState = {
      completed: true,
      skipped: true,
      mode: "vibe",
      proEnvelope: onboarding.proEnvelope,
    };
    setMode("vibe");
    saveMode("vibe");
    setOnboarding(nextState);
    saveOnboardingState(nextState);
    setOnboardingOpen(false);
  }, [onboarding.proEnvelope]);

  const handleCancelOnboarding = useCallback(() => {
    setOnboardingOpen(false);
  }, []);

  const handleToggleMinimize = useCallback((id: string) => {
    setMinimized((prev) => {
      const next = toggleMinimizedId(prev, id);
      saveMinimizedMap(next);
      return next;
    });
  }, []);

  const handleDismissGuide = useCallback(() => {
    setGuideDismissed(true);
    saveGuideDismissed(true);
  }, []);

  const handleRestoreGuide = useCallback(() => {
    setGuideRequested(true);
    setGuideDismissed(false);
    saveGuideDismissed(false);
  }, []);

  return {
    mode, onboarding, setOnboarding, onboardingOpen, setOnboardingOpen,
    minimized, setMinimized, guideRequested, guideDismissed, themeState, setThemeState, themeCssVars,
    handleSelectMode, handleCompleteOnboarding, handleSkipOnboarding, handleCancelOnboarding,
    handleToggleMinimize, handleDismissGuide, handleRestoreGuide,
  };
}

export type ShellPreferences = ReturnType<typeof useShellPreferences>;
