// @vitest-environment jsdom
// Tests for BL-0191 Desktop Settings consolidation: hierarchy, section navigation,
// collapsible advanced controls, keyboard accessibility, embedded panels, and zero dropped controls.
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: () => false,
  invoke: vi.fn(async () => undefined),
}));

import { App } from "../App";
import { createDefaultThemeStudioState } from "../components/theme-studio/themeStudioState";
import { INITIAL_STATE, LicenseDiagnosticsView } from "../LicenseDiagnosticsPanel";
import {
  SettingsAdvancedSection,
  SettingsSectionNav,
  type SettingsSectionItem,
} from "../SettingsPrimitives";
import { createDefaultProEnvelope } from "../shellState";
import { demoUpdateCheck, demoUpdateStatus } from "../updatesApi";
import { UpdatesView } from "../UpdatesPanel";
import { FleetSettingsView } from "./FleetSettingsView";
import { ProvidersSettingsSection } from "./ProvidersSettingsSection";

afterEach(() => {
  cleanup();
  window.localStorage.clear();
});

function renderApp(initialView: "updates" | "diagnostics" | "providers") {
  window.localStorage.setItem(
    "fw_desktop_onboarding_v1",
    JSON.stringify({ completed: true, skipped: false, mode: "pro" }),
  );
  return render(<App initialView={initialView} />);
}

describe("SettingsSectionNav & SettingsAdvancedSection primitives", () => {
  const sections: readonly SettingsSectionItem<"all" | "a" | "b">[] = [
    { id: "all", label: "All" },
    { id: "a", label: "Everyday" },
    { id: "b", label: "Developer", advanced: true },
  ];

  it("supports keyboard navigation with ArrowRight, ArrowLeft, Home, and End", () => {
    const onSelect = vi.fn();
    const { rerender } = render(
      <SettingsSectionNav sections={sections} active="all" onSelect={onSelect} label="Demo sections" />,
    );
    const tablist = screen.getByRole("tablist", { name: "Demo sections" });

    fireEvent.keyDown(tablist, { key: "ArrowRight" });
    expect(onSelect).toHaveBeenLastCalledWith("a");

    rerender(<SettingsSectionNav sections={sections} active="a" onSelect={onSelect} label="Demo sections" />);
    fireEvent.keyDown(tablist, { key: "End" });
    expect(onSelect).toHaveBeenLastCalledWith("b");

    rerender(<SettingsSectionNav sections={sections} active="b" onSelect={onSelect} label="Demo sections" />);
    fireEvent.keyDown(tablist, { key: "ArrowLeft" });
    expect(onSelect).toHaveBeenLastCalledWith("a");

    rerender(<SettingsSectionNav sections={sections} active="a" onSelect={onSelect} label="Demo sections" />);
    fireEvent.keyDown(tablist, { key: "Home" });
    expect(onSelect).toHaveBeenLastCalledWith("all");
  });

  it("keeps advanced controls collapsed by default and expands with accessible state", () => {
    render(
      <SettingsAdvancedSection id="json" title="Raw JSON" description="Power user config.">
        <p>Advanced body content</p>
      </SettingsAdvancedSection>,
    );
    const toggle = screen.getByRole("button", { name: /Raw JSON/ });
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByText("Advanced body content")).toBeNull();

    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByText("Advanced body content")).toBeTruthy();
  });
});

describe("Consolidated Fleet & Settings view", () => {
  it("orders everyday settings before advanced updates and filters sections via the nav bar", () => {
    const { container } = renderApp("updates");

    const groups = Array.from(container.querySelectorAll("[data-settings-group]")).map((el) => ({
      id: el.getAttribute("data-settings-group"),
      tier: el.getAttribute("data-settings-tier"),
    }));
    expect(groups).toEqual([
      { id: "appearance", tier: "everyday" },
      { id: "routing", tier: "everyday" },
      { id: "fleet", tier: "everyday" },
      { id: "updates", tier: "advanced" },
    ]);

    // Delegation policy JSON is tucked inside the collapsible advanced subsection until expanded.
    const advToggle = screen.getByRole("button", { name: /Delegation policy & node JSON/i });
    expect(advToggle.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(advToggle);
    expect(advToggle.getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByRole("button", { name: "Load policy" })).toBeTruthy();

    // Filtering to Appearance shows only Appearance; returning to All restores all four groups.
    const nav = screen.getByRole("tablist", { name: "Fleet settings sections" });
    fireEvent.click(within(nav).getByRole("tab", { name: "Appearance" }));
    expect(container.querySelectorAll("[data-settings-group]").length).toBe(1);
    expect(container.querySelector('[data-settings-group="appearance"]')).not.toBeNull();

    fireEvent.click(within(nav).getByRole("tab", { name: "All" }));
    expect(container.querySelectorAll("[data-settings-group]").length).toBe(4);
  });

  it("keeps the Profile quick action wired to Onboarding", () => {
    renderApp("updates");
    const profileBtn = screen.getByRole("button", { name: /^Profile:/i });
    fireEvent.click(profileBtn);
    const shellMain = document.querySelector(".shell-main") as (HTMLDivElement & { inert?: boolean }) | null;
    expect(shellMain?.inert).toBe(true);
  });

  it("switches active section on requestedSection seq change without remounting FleetSettingsView", () => {
    const baseProps = {
      envelope: createDefaultProEnvelope(),
      minimized: {},
      onToggleMinimize: () => undefined,
      themeState: createDefaultThemeStudioState(),
      onThemeChange: () => undefined,
      modeLabel: "Pro",
      onOpenOnboarding: () => undefined,
      fleetEnvelopeCard: <div data-testid="fleet-envelope-probe">Envelope</div>,
    };
    const { container, rerender } = render(
      <FleetSettingsView {...baseProps} requestedSection={{ section: "all", seq: 1 }} />,
    );
    const rootEl = container.querySelector(".fw-fleet-settings");
    const envelopeEl = screen.getByTestId("fleet-envelope-probe");
    expect(rootEl).not.toBeNull();
    expect(container.querySelectorAll("[data-settings-group]").length).toBe(4);

    rerender(<FleetSettingsView {...baseProps} requestedSection={{ section: "fleet", seq: 2 }} />);
    expect(container.querySelector(".fw-fleet-settings")).toBe(rootEl);
    expect(container.querySelectorAll("[data-settings-group]").length).toBe(1);
    expect(container.querySelector('[data-settings-group="fleet"]')).not.toBeNull();
    expect(screen.getByTestId("fleet-envelope-probe")).toBe(envelopeEl);

    rerender(<FleetSettingsView {...baseProps} requestedSection={{ section: "all", seq: 3 }} />);
    expect(container.querySelector(".fw-fleet-settings")).toBe(rootEl);
    expect(container.querySelectorAll("[data-settings-group]").length).toBe(4);
    expect(screen.getByTestId("fleet-envelope-probe")).toBe(envelopeEl);
  });
});

describe("Consolidated Safety & License view", () => {
  it("places Safety Limits and License before advanced Diagnostics and supports section filtering", () => {
    const { container } = renderApp("diagnostics");

    const groups = Array.from(container.querySelectorAll("[data-settings-group]")).map((el) => ({
      id: el.getAttribute("data-settings-group"),
      tier: el.getAttribute("data-settings-tier"),
    }));
    expect(groups).toEqual([
      { id: "safety", tier: "everyday" },
      { id: "license", tier: "everyday" },
      { id: "diagnostics", tier: "advanced" },
    ]);

    const nav = screen.getByRole("tablist", { name: "Safety and license sections" });
    fireEvent.click(within(nav).getByRole("tab", { name: "Safety Limits" }));
    expect(container.querySelectorAll("[data-settings-group]").length).toBe(1);
    expect(container.querySelector('[data-settings-group="safety"]')).not.toBeNull();

    fireEvent.click(within(nav).getByRole("tab", { name: "License" }));
    expect(container.querySelector('[data-settings-group="license"]')).not.toBeNull();
    expect(screen.getByRole("heading", { name: "License & Edition" })).toBeTruthy();
  });
});

describe("ProvidersSettingsSection", () => {
  it("groups pacing, connected providers, and cloud compute while preserving all actions", () => {
    const onAdd = vi.fn();
    const onDismiss = vi.fn();
    render(
      <ProvidersSettingsSection
        pacingCard={<div>Pacing card</div>}
        burnModeCard={<div>Burn mode card</div>}
        detectedProvidersCard={<div>Detected providers</div>}
        savedProvidersCount={2}
        savedProviderNotice="Saved custom provider."
        onAddProvider={onAdd}
        onDismissProviderNotice={onDismiss}
        colabCard={<div>Colab controls</div>}
      />,
    );
    expect(screen.getByRole("group", { name: "Pacing & Burn Mode" })).toBeTruthy();
    expect(screen.getByRole("group", { name: "Connected & Custom Providers" })).toBeTruthy();
    expect(screen.getByRole("group", { name: "Cloud Compute" })).toBeTruthy();
    expect(screen.getByTestId("saved-provider-count").textContent).toBe("2 custom providers saved");
    fireEvent.click(screen.getByRole("button", { name: "+ Add Provider" }));
    expect(onAdd).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByRole("button", { name: "Dismiss saved provider notice" }));
    expect(onDismiss).toHaveBeenCalledTimes(1);
  });
});

describe("Embedded panel heading hygiene", () => {
  it("omits nested SettingsPage and duplicate h1 when UpdatesView is embedded", () => {
    const html = renderToStaticMarkup(
      <UpdatesView
        status={{ data: demoUpdateStatus(), offline: null, error: null, errorCode: null }}
        path=""
        channel="stable"
        airgap
        checking={false}
        result={{ check: demoUpdateCheck("stable", true), error: null, errorCode: null }}
        embedded
      />,
    );
    expect(html).not.toContain('class="fw-settings fw-updates"');
    expect(html).not.toContain("<h1>Updates</h1>");
    expect(html).toContain('aria-label="Release channel"');
  });

  it("downgrades LicenseDiagnosticsView heading from h1 to h2 when embedded", () => {
    const html = renderToStaticMarkup(
      <LicenseDiagnosticsView
        state={INITIAL_STATE}
        embedded
        onRefresh={() => undefined}
        onTokenChange={() => undefined}
        onVerify={() => undefined}
        onActivate={() => undefined}
        onExport={() => undefined}
      />,
    );
    expect(html).not.toContain("<h1>Diagnostics");
    expect(html).toContain("<h2>Diagnostics &amp; License</h2>");
  });
});
