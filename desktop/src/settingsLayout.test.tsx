// @vitest-environment jsdom
// Regression tests for the cleaned-up Desktop Settings layout: shared primitives, the Updates panel structure,
// the Auto-Mode routing form, and the settingsLayout.css contract (radii, narrow stacking, theme tokens).
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: () => false,
  invoke: vi.fn(async () => undefined),
}));

import { AutoTaskRoutingSettings } from "./components/auto-task-routing/AutoTaskRoutingSettings";
import type { RoutingRule, RoutingSettings } from "./components/auto-task-routing/autoTaskRoutingClient";
import { SettingRow, SettingsGroup, SettingsPage } from "./SettingsPrimitives";
import { demoUpdateCheck, demoUpdateStatus } from "./updatesApi";
import { UpdatesView } from "./UpdatesPanel";

afterEach(cleanup);

interface FsReadSync {
  readFileSync: (path: URL, encoding: "utf8") => string;
}

async function readSrc(relative: string): Promise<string> {
  const mod = "node:fs";
  const fs = (await import(/* @vite-ignore */ mod)) as FsReadSync;
  return fs.readFileSync(new URL(relative, import.meta.url), "utf8");
}

describe("Settings primitives", () => {
  it("renders a page, a labelled group and rows with a right-hand control column", () => {
    const html = renderToStaticMarkup(
      <SettingsPage className="extra">
        <SettingsGroup id="demo" title="Demo group" description="Short description.">
          <SettingRow label="Channel" description="Which stream." htmlFor="demo-channel">
            <select id="demo-channel"><option>stable</option></select>
          </SettingRow>
          <SettingRow label="Path" wide><input aria-label="Path" /></SettingRow>
        </SettingsGroup>
      </SettingsPage>,
    );
    expect(html).toContain('class="fw-settings extra"');
    expect(html).toContain('role="group" aria-labelledby="settings-group-demo"');
    expect(html).toContain('id="settings-group-demo"');
    expect(html).toContain('<label class="fw-setting-label" for="demo-channel">Channel</label>');
    expect(html).toContain('<span class="fw-setting-label">Path</span>');
    expect(html).toContain("fw-setting-row fw-setting-row-wide");
    expect(html).toContain('class="fw-setting-control"');
  });

  it("names the group for assistive tech and keeps label-to-control wiring", () => {
    render(
      <SettingsGroup id="g" title="Fleet">
        <SettingRow label="Mode" htmlFor="mode"><input id="mode" /></SettingRow>
      </SettingsGroup>,
    );
    const group = screen.getByRole("group", { name: "Fleet" });
    expect(within(group).getByLabelText("Mode").id).toBe("mode");
  });
});

describe("Updates panel layout", () => {
  const html = renderToStaticMarkup(
    <UpdatesView
      status={{ data: demoUpdateStatus(), offline: null, error: null, errorCode: null }}
      path=""
      channel="stable"
      airgap
      checking={false}
      result={{ check: demoUpdateCheck("stable", true), error: null, errorCode: null }}
    />,
  );

  it("uses the settings layout and carries no inline styles", () => {
    expect(html).toContain("fw-settings fw-updates");
    expect(html).toContain("fw-setting-row");
    expect(html).not.toMatch(/\sstyle="/);
  });

  it("keeps the tested controls and labels", () => {
    expect(html).toContain('aria-label="Release channel"');
    expect(html).toContain('aria-label="Airgap mode"');
    expect(html).toContain('id="manifest-path"');
    expect(html).toContain("Check Update");
    expect(html).toContain('data-testid="update-result"');
    expect(html).toContain('class="fw-toggle"');
  });

  it("shows the failure banner with alert semantics", () => {
    const failed = renderToStaticMarkup(
      <UpdatesView status={null} path="x" channel="stable" airgap={false} checking={false} result={{ check: null, error: "boom", errorCode: null }} />,
    );
    expect(failed).toContain('role="alert"');
    expect(failed).toContain("Check failed.");
    expect(failed).toContain("boom");
  });
});

describe("Auto-Mode Task Routing layout", () => {
  function client() {
    const settings: RoutingSettings = {
      toggles: {
        auto_routing_rules: [
          { id: "light", label: "Light", tier: "light", model: "auto", effort: "low", match_keywords: ["docs"], enabled: true },
          { id: "standard", label: "Standard", tier: "standard", model: "auto", effort: "medium", match_keywords: ["test"], enabled: true },
          { id: "complex", label: "Complex", tier: "complex", model: "auto", effort: "high", match_keywords: ["auth"], enabled: true },
        ],
      },
      auto_routing_models: { light: ["auto"], standard: ["auto"], complex: ["auto"] },
    };
    return { load: vi.fn(async () => settings), save: vi.fn(async (rules: RoutingRule[]) => ({ ...settings, toggles: { auto_routing_rules: rules } })) };
  }

  it("renders toggles, a danger delete action and right-aligned actions without losing accessible names", async () => {
    render(<AutoTaskRoutingSettings client={client()} />);
    const standard = within(await screen.findByRole("group", { name: "Standard" }));
    const enabled = standard.getByLabelText("Enabled");
    expect(enabled.className).toBe("fw-toggle");
    fireEvent.click(screen.getByRole("button", { name: "+ Add Custom Rule" }));
    const del = screen.getByRole("button", { name: "Delete Custom rule rule" });
    expect(del.className).toContain("fw-btn-danger");
    expect(screen.getByRole("button", { name: "Save routing rules" }).className).toContain("primary");
    expect(screen.getByRole("button", { name: "+ Add Custom Rule" }).closest(".fw-settings-actions")).not.toBeNull();
  });

  it("reports a failed load with an alert and a retry action", async () => {
    const failing = { load: vi.fn(async () => { throw new Error("offline"); }), save: vi.fn() };
    render(<AutoTaskRoutingSettings client={failing} />);
    expect((await screen.findByRole("alert")).className).toContain("is-error");
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(failing.load).toHaveBeenCalledTimes(2);
  });
});

describe("settingsLayout.css contract", () => {
  it("uses the 16px card, 12px row and 999px pill radii through tokens", async () => {
    const css = await readSrc("./settingsLayout.css");
    expect(css).toMatch(/--fw-set-radius-card:\s*16px/);
    expect(css).toMatch(/--fw-set-radius-row:\s*12px/);
    expect(css).toMatch(/--fw-set-radius-pill:\s*999px/);
    expect(css).toMatch(/\.fw-toggle\s*\{[^}]*border-radius:\s*var\(--fw-set-radius-pill\)/);
  });

  it("stacks rows and actions below 720px", async () => {
    const css = await readSrc("./settingsLayout.css");
    expect(css).toMatch(/@media \(max-width:\s*719px\)/);
    const narrow = css.slice(css.indexOf("@media (max-width: 719px)"));
    expect(narrow).toMatch(/\.fw-setting-row\s*\{\s*grid-template-columns:\s*minmax\(0,\s*1fr\)/);
  });

  it("takes every color from live theme variables so Dark and Light both resolve", async () => {
    const files = [await readSrc("./settingsLayout.css"), await readSrc("./components/auto-task-routing/autoTaskRouting.css")];
    const themed = files
      .map((src) => {
        const fc = src.indexOf("forced-colors");
        return fc === -1 ? src : src.slice(0, fc);
      })
      .join("\n");
    expect(themed).not.toMatch(/#[0-9a-fA-F]{3,8}\b/);
    expect(themed).not.toMatch(/rgba?\(/);
    expect(themed).toMatch(/var\(--line\)/);
    expect(themed).toMatch(/var\(--text\)/);
    expect(themed).toMatch(/var\(--muted\)/);
  });
});
