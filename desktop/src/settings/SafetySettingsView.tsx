// Consolidated Safety & License view: places everyday Safety Limits and License status first,
// with offline activation and diagnostics export cleanly separated below.
import { Suspense, useState, type ReactNode } from "react";
import { LocalDiagnostics } from "../components/DaemonControls";
import { LicenseCard as EditionLicenseCard, type LicenseCardProps, type LicenseSnapshot } from "../components/license";
import { LicenseDiagnosticsPanel } from "../lazyPanels";
import {
  SettingsGroup,
  SettingsHeader,
  SettingsPage,
  SettingsSectionNav,
  type SettingsSectionItem,
} from "../SettingsPrimitives";

export type SafetySettingsSectionId = "all" | "safety" | "license" | "diagnostics";

export const SAFETY_SETTINGS_SECTIONS: readonly SettingsSectionItem<SafetySettingsSectionId>[] = [
  { id: "all", label: "All" },
  { id: "safety", label: "Safety Limits" },
  { id: "license", label: "License" },
  { id: "diagnostics", label: "Diagnostics & Support", advanced: true },
];

export interface SafetySettingsViewProps {
  licenseSnapshot: LicenseSnapshot | null;
  nowUnixSecs: number;
  onImportLicense: LicenseCardProps["onImport"];
  safetyEnvelopeCard: ReactNode;
  onOpenOnboarding: () => void;
  initialSection?: SafetySettingsSectionId;
}

export function SafetySettingsView(props: SafetySettingsViewProps) {
  const {
    licenseSnapshot,
    nowUnixSecs,
    onImportLicense,
    safetyEnvelopeCard,
    onOpenOnboarding,
    initialSection = "all",
  } = props;
  const [section, setSection] = useState<SafetySettingsSectionId>(initialSection);
  const show = (id: Exclude<SafetySettingsSectionId, "all">) => section === "all" || section === id;

  return (
    <SettingsPage className="fw-safety-settings">
      <SettingsHeader
        title="Safety & License"
        description="Review resource limits and safety hooks, check your license, or export redacted local diagnostics."
        actions={
          <button type="button" className="btn" onClick={onOpenOnboarding}>
            Edit Safety Profile
          </button>
        }
      />

      <SettingsSectionNav
        sections={SAFETY_SETTINGS_SECTIONS}
        active={section}
        onSelect={setSection}
        label="Safety and license sections"
      />

      {show("safety") && (
        <SettingsGroup
          id="safety"
          title="Safety Limits"
          description="Resource ceilings and safety hooks that keep automated work within your approved limits."
          tier="everyday"
        >
          {safetyEnvelopeCard}
        </SettingsGroup>
      )}

      {show("license") && (
        <SettingsGroup
          id="license"
          title="License"
          description="Your current edition, seat count, and offline license verification."
          tier="everyday"
        >
          <EditionLicenseCard
            snapshot={licenseSnapshot}
            nowUnixSecs={nowUnixSecs}
            onImport={onImportLicense}
          />
        </SettingsGroup>
      )}

      {show("diagnostics") && (
        <SettingsGroup
          id="diagnostics"
          title="Diagnostics & Offline Activation"
          description="Verify or activate an offline token and export redacted support bundles locally. Nothing is uploaded."
          tier="advanced"
        >
          <Suspense fallback={null}>
            <LicenseDiagnosticsPanel embedded />
            <LocalDiagnostics />
          </Suspense>
        </SettingsGroup>
      )}
    </SettingsPage>
  );
}
