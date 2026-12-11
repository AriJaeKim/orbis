import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { DashboardSnapshot, LicenseStatus, ProviderConfig, ShellError } from "./types";

const tauriMocks = vi.hoisted(() => ({
  isTauri: vi.fn<() => boolean>(() => false),
  invoke: vi.fn<(cmd: string) => Promise<unknown>>(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: tauriMocks.isTauri,
  invoke: tauriMocks.invoke,
}));

import { api, OFFLINE } from "./api";
import { applyLoadResult, LicenseCard, loadResource, Overview, Providers } from "./App";
import { DEMO_LICENSE, DEMO_PROVIDERS, DEMO_SNAPSHOT } from "./demo";

const LIVE_SNAPSHOT: DashboardSnapshot = {
  schema: 1,
  demo: false,
  now: "2026-12-04T17:00:00+00:00",
  watcher: "running",
  health: "degraded",
  snapshot_age_s: 60,
  snapshot_text: "Watcher snapshot updated 1 min ago",
  advice: "Pause big tasks until the reset.",
  level: "HOLD",
  pace_line: null,
  session_window: "14:00-19:00",
  reset: "2026-12-11T13:00:00+00:00",
  error: null,
  weekly_pct: 77,
  weekly_elapsed_pct: 40,
  weekly_left_m: 31.5,
  session_pct: 84,
  session_left_m: 4.2,
  session_budget_m: 47.7,
  meters: [
    { name: "Claude", source: "claude", five_hour: 84, week: 77, resets_at: null, as_of: null, live: true, note: null },
  ],
};

const LIVE_PROVIDERS: ProviderConfig = {
  config_found: true,
  meters: ["claude"],
  providers: [
    {
      id: "anthropic",
      name: "Anthropic",
      meter_source: "claude",
      metered: true,
      auth_mode: "subscription",
      key_env_names: [],
      burn_policy: "highest",
    },
  ],
};

const LIVE_LICENSE: LicenseStatus = {
  enforced: true,
  mode: "licensed",
  reason: "license_valid",
};

const LIVE_ERRORS: ShellError[] = [
  { code: "timeout", message: "Fleet Watch did not answer in time." },
  { code: "schema_mismatch", message: "This window does not match the installed Fleet Watch version." },
  { code: "config_unreadable", message: "config.json could not be read." },
  { code: "command_failed", message: "The Fleet Watch command reported an error." },
];

describe("App error vs offline handling", () => {
  beforeEach(() => {
    tauriMocks.isTauri.mockReset();
    tauriMocks.invoke.mockReset();
  });

  it("falls back to demo data only when truly offline (!isTauri)", async () => {
    tauriMocks.isTauri.mockReturnValue(false);

    const dash = await loadResource(api.dashboard, () => DEMO_SNAPSHOT);
    const prov = await loadResource(api.providers, () => DEMO_PROVIDERS);
    const lic = await loadResource(api.license, () => DEMO_LICENSE);

    expect(dash).toEqual({ data: DEMO_SNAPSHOT, offline: OFFLINE.message, error: null, errorCode: null });
    expect(prov).toEqual({ data: DEMO_PROVIDERS, offline: OFFLINE.message, error: null, errorCode: null });
    expect(lic).toEqual({ data: DEMO_LICENSE, offline: OFFLINE.message, error: null, errorCode: null });
    expect(tauriMocks.invoke).not.toHaveBeenCalled();

    const html = renderToStaticMarkup(
      <Overview snap={dash} providers={prov.data} now={Date.parse("2026-12-04T17:00:00Z")} busy={false} onRefresh={() => {}} />,
    );
    expect(html).toContain("Demo data.");
    expect(html).toContain(OFFLINE.message);
    expect(html).not.toContain('role="alert"');
  });

  it("surfaces live Tauri errors explicitly instead of fabricating demo data", async () => {
    tauriMocks.isTauri.mockReturnValue(true);

    for (const err of LIVE_ERRORS) {
      tauriMocks.invoke.mockRejectedValueOnce(err);
      const dash = await loadResource(api.dashboard, () => DEMO_SNAPSHOT);
      expect(dash.data).toBeNull();
      expect(dash.offline).toBeNull();
      expect(dash.error).toBe(err.message);
      expect(dash.errorCode).toBe(err.code);

      const overviewHtml = renderToStaticMarkup(
        <Overview snap={dash} providers={null} now={Date.parse("2026-12-04T17:00:00Z")} busy={false} onRefresh={() => {}} />,
      );
      expect(overviewHtml).toContain('role="alert"');
      expect(overviewHtml).toContain(err.message);
      expect(overviewHtml).not.toContain("Demo data.");
      expect(overviewHtml).not.toContain("health-running");
      expect(overviewHtml).not.toContain("81.2M");
    }

    // ConfigUnreadable on license and providers must never fabricate DEMO_LICENSE (Unrestricted) or DEMO_PROVIDERS.
    const cfgErr: ShellError = { code: "config_unreadable", message: "config.json could not be read." };
    tauriMocks.invoke.mockRejectedValueOnce(cfgErr);
    const lic = await loadResource(api.license, () => DEMO_LICENSE);
    expect(lic.data).toBeNull();
    expect(lic.offline).toBeNull();
    expect(lic.error).toBe(cfgErr.message);

    const licenseHtml = renderToStaticMarkup(<LicenseCard license={lic} />);
    expect(licenseHtml).toContain('role="alert"');
    expect(licenseHtml).toContain(cfgErr.message);
    expect(licenseHtml).not.toContain("Unrestricted");
    expect(licenseHtml).not.toContain("Demo data.");

    tauriMocks.invoke.mockRejectedValueOnce(cfgErr);
    const prov = await loadResource(api.providers, () => DEMO_PROVIDERS);
    expect(prov.data).toBeNull();
    expect(prov.offline).toBeNull();
    expect(prov.error).toBe(cfgErr.message);

    const provHtml = renderToStaticMarkup(<Providers loaded={prov} />);
    expect(provHtml).toContain('role="alert"');
    expect(provHtml).toContain(cfgErr.message);
    expect(provHtml).not.toContain("Demo data.");
    expect(provHtml).not.toContain("OPENAI_API_KEY");
  });

  it("never falls back to demo inside Tauri even if an offline-coded error is rejected", () => {
    const res = applyLoadResult<DashboardSnapshot>(
      { status: "rejected", reason: OFFLINE },
      null,
      () => DEMO_SNAPSHOT,
      false, // inside Tauri (offlineEnv = false)
    );
    expect(res.data).toBeNull();
    expect(res.offline).toBeNull();
    expect(res.error).toBe(OFFLINE.message);
  });

  it("preserves prior live state and surfaces error on refresh failure instead of clobbering", async () => {
    tauriMocks.isTauri.mockReturnValue(true);

    // Initial live loads succeed.
    tauriMocks.invoke.mockResolvedValueOnce(LIVE_SNAPSHOT);
    const liveSnap = await loadResource(api.dashboard, () => DEMO_SNAPSHOT);
    expect(liveSnap).toEqual({ data: LIVE_SNAPSHOT, offline: null, error: null, errorCode: null });

    tauriMocks.invoke.mockResolvedValueOnce(LIVE_PROVIDERS);
    const liveProv = await loadResource(api.providers, () => DEMO_PROVIDERS);
    expect(liveProv).toEqual({ data: LIVE_PROVIDERS, offline: null, error: null, errorCode: null });

    tauriMocks.invoke.mockResolvedValueOnce(LIVE_LICENSE);
    const liveLic = await loadResource(api.license, () => DEMO_LICENSE);
    expect(liveLic).toEqual({ data: LIVE_LICENSE, offline: null, error: null, errorCode: null });

    // Subsequent refresh fails with Timeout / ConfigUnreadable.
    const timeoutErr: ShellError = { code: "timeout", message: "Fleet Watch did not answer in time." };
    tauriMocks.invoke.mockRejectedValueOnce(timeoutErr);
    const failedRefresh = await loadResource(api.dashboard, () => DEMO_SNAPSHOT, liveSnap);
    expect(failedRefresh.data).toEqual(LIVE_SNAPSHOT);
    expect(failedRefresh.offline).toBeNull();
    expect(failedRefresh.error).toBe(timeoutErr.message);
    expect(failedRefresh.errorCode).toBe("timeout");

    const overviewHtml = renderToStaticMarkup(
      <Overview snap={failedRefresh} providers={liveProv.data} now={Date.parse("2026-12-04T17:00:00Z")} busy={false} onRefresh={() => {}} />,
    );
    expect(overviewHtml).toContain("Refresh failed.");
    expect(overviewHtml).toContain(timeoutErr.message);
    expect(overviewHtml).toContain("77%");
    expect(overviewHtml).toContain("31.5M");
    expect(overviewHtml).not.toContain("Demo data.");
    expect(overviewHtml).not.toContain("81.2M");

    const cfgErr: ShellError = { code: "config_unreadable", message: "config.json could not be read." };
    tauriMocks.invoke.mockRejectedValueOnce(cfgErr);
    const failedLic = await loadResource(api.license, () => DEMO_LICENSE, liveLic);
    expect(failedLic.data).toEqual(LIVE_LICENSE);
    expect(failedLic.error).toBe(cfgErr.message);

    // Next live refresh clears the error.
    tauriMocks.invoke.mockResolvedValueOnce(LIVE_SNAPSHOT);
    const recovered = await loadResource(api.dashboard, () => DEMO_SNAPSHOT, failedRefresh);
    expect(recovered).toEqual({ data: LIVE_SNAPSHOT, offline: null, error: null, errorCode: null });
  });
});
