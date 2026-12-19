import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => false, invoke: vi.fn() }));

import { App, importedLicenseSnapshot, Overview, VIEWS, type View } from "./App";
import * as licenseBarrel from "./components/license";
import * as orbisBarrel from "./components/orbis-flowchart";
import * as orchestratorBarrel from "./components/orchestrator-page";
import * as tokenEconomicsBarrel from "./components/token-economics";
import type { LicenseFields, LicenseSnapshot } from "./components/license";
import { DEMO_SNAPSHOT } from "./demo";
import { tabId } from "./NavTabs";
import { openPrompter, selectViewClosingPrompter } from "./prompterShell";

const NOW_MS = Date.parse("2026-12-07T12:00:00Z");
const NOW_SECS = Math.floor(NOW_MS / 1000);
const FUTURE_SECS = NOW_SECS + 365 * 24 * 60 * 60;
const PAST_SECS = NOW_SECS - 24 * 60 * 60;

const FIELDS: LicenseFields = {
  schema: 1,
  customer: "Example Co",
  edition: "commercial",
  seats: 5,
  expiry: "2027-12-07T12:00:00Z",
  expiryUnixSecs: FUTURE_SECS,
};

const LIVE_TE = {
  available: true,
  window: { since_day: "2026-12-01", until_day: "2026-12-07", read_at: "2026-12-07T11:59:00Z" },
  totals: {
    processed_tokens: 1_234_000_000, cached_input_tokens: 900_000_000, uncached_input_tokens: 100_000_000,
    cache_write_tokens: 50_000_000, output_tokens: 20_000_000, reasoning_tokens: 5_000,
    cache_hit_pct: 90, total_cost_usd: 1234.5, cache_savings_usd: 4321.1, savings_multiplier: 3.5,
    unpriced_pct: 0.4, records: 12345,
  },
  cost_by_type: { input: 100, cache_read: 200, cache_write: 300, output: 400 },
  by_provider: [{ provider: "claude", label: "Claude Code", tokens: 1_000_000, share_pct: 80, cost_usd: 10, cache_hit_pct: 91.2 }],
  by_model: [{ model: "claude-opus", provider: "claude", tokens: 500_000, share_pct: 40, cost_usd: 5, cache_hit_pct: 90 }],
};

const renderView = (initialView: View, releasePanels = {}) =>
  renderToStaticMarkup(<App initialView={initialView} releasePanels={releasePanels} />);

const overview = (props: Partial<Parameters<typeof Overview>[0]> = {}) =>
  renderToStaticMarkup(
    <Overview
      snap={{ data: DEMO_SNAPSHOT, offline: null, error: null, errorCode: null }}
      providers={null}
      now={NOW_MS}
      busy={false}
      onRefresh={() => undefined}
      {...props}
    />,
  );

describe("release panels: imports and shell wiring", () => {
  it("every release panel barrel resolves to a real component (zero broken imports)", () => {
    expect(typeof tokenEconomicsBarrel.TokenEconomicsCard).toBe("function");
    expect(typeof licenseBarrel.LicenseCard).toBe("function");
    expect(typeof orbisBarrel.OrbisFlowchartView).toBe("function");
    expect(typeof orchestratorBarrel.OrchestratorPage).toBe("function");
  });

  it("adds a Flowchart tab without dropping any existing view", () => {
    expect(VIEWS.map((v) => v.id)).toEqual(["overview", "providers", "graph", "flowchart", "diagnostics", "updates", "schedules", "panels"]);
    const html = renderToStaticMarkup(<App />);
    expect(html).toContain(`id="${tabId("flowchart")}"`);
    expect(html).toMatch(/class="bottom-tab"[^>]*>Flowchart<\/button>/);
    // The Prompter toggle is still wired and closed by default.
    expect(html).toMatch(/class="nav-item prompter-open"[^>]*aria-pressed="false"/);
    expect(html).not.toContain("prompter-host");
  });

  it("selecting Flowchart closes the Prompter (selectView path)", () => {
    const next = selectViewClosingPrompter(openPrompter(), "flowchart" as View);
    expect(next.prompter.open).toBe(false);
    expect(next.view).toBe("flowchart");
  });
});

describe("Overview: token economics card", () => {
  it("default App Overview mounts the card fail-closed Unknown, never 0", () => {
    const html = renderToStaticMarkup(<App />);
    expect(html).toContain('data-testid="token-economics-card"');
    expect(html).toContain('data-freshness="unknown"');
    expect(html).toContain("Values are Unknown, not zero.");
    expect(html).not.toMatch(/data-testid="te-kpi-/);
    expect(html).not.toContain("$0.00");
  });

  it("no payload yet is a polite status, not an alert", () => {
    const html = overview();
    expect(html).toMatch(/<p role="status" class="te-banner"/);
    expect(html).not.toContain('role="alert"');
  });

  it("an unauthorized or stale payload stays Unknown", () => {
    const denied = overview({ tokenEconomics: { available: false, error: "unauthorized" } });
    expect(denied).toContain("Token economics unavailable (unauthorized)");
    expect(denied).toMatch(/<p role="alert" class="te-banner"/);
    const stale = overview({ tokenEconomics: LIVE_TE, now: NOW_MS + 60 * 60 * 1000 });
    expect(stale).toContain("Values are Unknown, not zero.");
    expect(stale).not.toContain("$4,321.10");
  });

  it("a fresh live payload renders real values", () => {
    const html = overview({ tokenEconomics: { token_economics: LIVE_TE } });
    expect(html).toContain("$4,321.10");
    expect(html).toContain("Claude Code");
    expect(html).not.toContain("Values are Unknown, not zero.");
  });

  it("keeps mode clarity: the card shows in every mode and mode-specific stats are unchanged", () => {
    const newMode = overview({ mode: "new" });
    const pro = overview({ mode: "pro" });
    for (const html of [newMode, pro]) expect(html).toContain('data-testid="token-economics-card"');
    expect(newMode).not.toContain("Weekly left");
    expect(pro).toContain("Weekly left");
    expect(pro).toContain(">Pace<");
    expect(newMode).not.toContain(">Pace<");
  });
});

describe("Safety: license card", () => {
  it("no license reads Perpetual Fallback with local features available", () => {
    const html = renderView("diagnostics");
    expect(html).toContain('data-license-state="personal_fallback"');
    expect(html).toContain("Personal / Perpetual Fallback");
    expect(html).toContain("Local features: available");
    expect(html).not.toContain("Commercial Active");
    // Existing Safety cards stay mounted beside it.
    expect(html).toContain("Safety Hooks &amp; Resource Gates");
  });

  it("only a verifier-valid, unexpired license reads Commercial Active", () => {
    const valid: LicenseSnapshot = { fields: FIELDS, verification: "valid" };
    const html = renderView("diagnostics", { license: valid });
    expect(html).toContain('data-license-state="commercial_active"');
    expect(html).toContain("Local features: available");
  });

  it("unverified, invalid and expired licenses never lock out local features or claim Commercial", () => {
    const cases: LicenseSnapshot[] = [
      { fields: FIELDS, verification: "unverified" },
      { fields: FIELDS, verification: "invalid" },
      { fields: null, verification: "valid" },
      { fields: { ...FIELDS, expiryUnixSecs: PAST_SECS }, verification: "valid" },
      { fields: FIELDS, verification: "expired" },
    ];
    for (const license of cases) {
      const html = renderView("diagnostics", { license });
      expect(html).not.toContain('data-license-state="commercial_active"');
      expect(html).toContain("Local features: available");
    }
  });

  it("a local paste/import is always recorded as unverified, without its customer", () => {
    expect(importedLicenseSnapshot(FIELDS)).toEqual({
      fields: { ...FIELDS, customer: licenseBarrel.LICENSE_CUSTOMER_HIDDEN }, verification: "unverified",
    });
    const html = renderView("diagnostics", { license: importedLicenseSnapshot(FIELDS) });
    expect(html).toContain('data-license-state="unverified_invalid"');
    expect(html).not.toContain(FIELDS.customer);
  });
});
