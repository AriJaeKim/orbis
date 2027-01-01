// Modal visibility, the inert shell behind modals, and focus return to the control that opened one.

import { useCallback, useRef, useState } from "react";
import { useCommandPaletteShortcut } from "../components/CommandPalette";
import { preloadNewProject, preloadPrompter, preloadView } from "../lazyPanels";
import { restoreModalFocus } from "../modalFocus";
import { sectionOf, type Route } from "../routeRegistry";
import { useIsomorphicLayoutEffect } from "./useIsomorphicLayoutEffect";

export function useShellModals(onboardingOpen: boolean) {
  const [cmdkOpen, setCmdkOpen] = useState(false);
  const [addProviderOpen, setAddProviderOpen] = useState(false);
  const [newProjectOpen, setNewProjectOpen] = useState(false);
  const modeSwitcherBtnRef = useRef<HTMLButtonElement | null>(null);
  const shellBgRef = useRef<HTMLDivElement | null>(null);
  const modalOpener = useRef<HTMLElement | null>(null);

  const modalOpen = onboardingOpen || addProviderOpen || newProjectOpen;
  const shellInert = modalOpen || cmdkOpen;
  useIsomorphicLayoutEffect(() => {
    const shell = shellBgRef.current;
    if (!shell) return;
    if (shellInert) {
      const opener = document.activeElement;
      // The Mode menu item disappears when selected. Its trigger remains in the shell.
      modalOpener.current = opener instanceof HTMLElement && shell.contains(opener) ? opener : modeSwitcherBtnRef.current;
    }
    shell.inert = shellInert;
    if (!shellInert && modalOpener.current) {
      restoreModalFocus(modalOpener.current, modeSwitcherBtnRef.current);
      modalOpener.current = null;
    }
  }, [shellInert]);

  // Returning from a palette command also fires onFocus on the original tab or menu item.
  const onViewIntent = (id: Route) => {
    if (modalOpener.current) return;
    if (id === "chats") preloadPrompter();
    else if (id === "work") preloadNewProject();
    else {
      preloadView(sectionOf(id));
      if (id === "fleet" || id === "system") preloadView("graph");
      if (id === "system") preloadView("providers");
    }
  };
  const onNewProjectIntent = useCallback(() => {
    if (!modalOpener.current) preloadNewProject();
  }, []);

  const toggleCommandPalette = useCallback(() => {
    if (modalOpen) return;
    setCmdkOpen((open) => !open);
  }, [modalOpen]);
  useCommandPaletteShortcut(toggleCommandPalette);

  return {
    cmdkOpen, setCmdkOpen, addProviderOpen, setAddProviderOpen, newProjectOpen, setNewProjectOpen,
    modeSwitcherBtnRef, shellBgRef, modalOpener, shellInert, onViewIntent, onNewProjectIntent,
  };
}

export type ShellModals = ReturnType<typeof useShellModals>;
