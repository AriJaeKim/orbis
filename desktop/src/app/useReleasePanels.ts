// Panels the daemon feeds (license, token economics, Orbis snapshot), with host-supplied values taking priority.

import { useEffect, useState, type ComponentProps } from "react";
import {
  importAndReloadLicense,
  importedLicenseSnapshot,
  isLiveTauri,
  keepSamePanels,
  loadReleasePanels,
  type LiveReleasePanels,
  type ReleasePanelsInput,
} from "../api";
import type { LicenseSnapshot } from "../components/license";
import { SafetySettingsView } from "../lazyPanels";

export function useReleasePanels(releasePanels: ReleasePanelsInput, now: number) {
  // Panels the host leaves out come from the daemon. A pasted license shows as unverified until the daemon has
  // persisted it and been re-read; the host's snapshot wins when given.
  const [importedLicense, setImportedLicense] = useState<LicenseSnapshot | null>(null);
  const [livePanels, setLivePanels] = useState<LiveReleasePanels>({});
  const licenseSnapshot = releasePanels.license ?? importedLicense ?? livePanels.license ?? null;
  // eslint-disable-next-line no-restricted-syntax -- reads Tauri-only daemon commands on each clock tick.
  useEffect(() => { // Re-read the daemon-fed release panels on every tick; the commands are Tauri-only.
    if (!isLiveTauri()) return undefined;
    let current = true;
    void loadReleasePanels(releasePanels).then((next) => { if (current) setLivePanels((prev) => keepSamePanels(prev, next)); });
    return () => { current = false; };
  }, [now, releasePanels.tokenEconomics, releasePanels.license, releasePanels.orbisSnapshot]);

  const importLicense: NonNullable<ComponentProps<typeof SafetySettingsView>["onImportLicense"]> = (fields, raw) => {
    setImportedLicense(importedLicenseSnapshot(fields));
    // Settled either way: the pending preview goes, and the card shows a refusal or disconnection.
    return importAndReloadLicense(raw)
      .then((license) => setLivePanels((prev) => ({ ...prev, license })))
      .finally(() => setImportedLicense(null));
  };

  return { livePanels, licenseSnapshot, importLicense };
}
