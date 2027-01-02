// Panels the daemon feeds (license, token economics, Orbis snapshot), with host-supplied values taking priority.

import { useEffect, useMemo, useState, type ComponentProps } from "react";
import {
  importAndReloadLicense,
  importedLicenseSnapshot,
  isLiveTauri,
  keepSamePanels,
  loadReleasePanels,
  orbisFromStatus,
  type LiveReleasePanels,
  type ReleasePanelsInput,
} from "../api";
import type { LicenseSnapshot } from "../components/license";
import { SafetySettingsView } from "../lazyPanels";
import { isPageHidden } from "../useIdlePreload";

export function useReleasePanels(
  releasePanels: ReleasePanelsInput,
  now: number,
  liveStatus: Record<string, unknown> | null = null,
  ready = true,
) {
  // Panels the host leaves out come from the daemon. A pasted license shows as unverified until the daemon has
  // persisted it and been re-read; the host's snapshot wins when given.
  const [importedLicense, setImportedLicense] = useState<LicenseSnapshot | null>(null);
  const [polledPanels, setPolledPanels] = useState<LiveReleasePanels>({});
  const derivedOrbis = useMemo(
    () => (liveStatus !== null ? orbisFromStatus(liveStatus) : undefined),
    [liveStatus],
  );
  const hasLiveStatus = liveStatus !== null;

  // eslint-disable-next-line no-restricted-syntax -- reads Tauri-only daemon commands on each visible clock tick after cold-start status settles.
  useEffect(() => {
    if (!isLiveTauri() || !ready) return undefined;
    let current = true;
    const load = () => {
      if (!current || isPageHidden()) return;
      const given: ReleasePanelsInput =
        hasLiveStatus && releasePanels.orbisSnapshot === undefined
          ? { ...releasePanels, orbisSnapshot: null }
          : releasePanels;
      void loadReleasePanels(given).then((next) => {
        if (current) setPolledPanels((prev) => keepSamePanels(prev, next));
      });
    };
    load();
    const onVisibility = () => {
      if (!isPageHidden()) load();
    };
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", onVisibility);
    }
    return () => {
      current = false;
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", onVisibility);
      }
    };
  }, [ready, hasLiveStatus, now, releasePanels.tokenEconomics, releasePanels.license, releasePanels.orbisSnapshot]);

  const livePanels: LiveReleasePanels = useMemo(
    () => (derivedOrbis !== undefined && releasePanels.orbisSnapshot === undefined
      ? { ...polledPanels, orbisSnapshot: derivedOrbis }
      : polledPanels),
    [polledPanels, derivedOrbis, releasePanels.orbisSnapshot],
  );
  const licenseSnapshot = releasePanels.license ?? importedLicense ?? livePanels.license ?? null;

  const importLicense: NonNullable<ComponentProps<typeof SafetySettingsView>["onImportLicense"]> = (fields, raw) => {
    setImportedLicense(importedLicenseSnapshot(fields));
    // Settled either way: the pending preview goes, and the card shows a refusal or disconnection.
    return importAndReloadLicense(raw)
      .then((license) => setPolledPanels((prev) => ({ ...prev, license })))
      .finally(() => setImportedLicense(null));
  };

  return { livePanels, licenseSnapshot, importLicense };
}
