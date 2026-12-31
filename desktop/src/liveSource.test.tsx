// Step 10: the dashboard prefers get_daemon_live_view, falls back to the snapshot with a fixed reason, keeps unknown
// live values as "?", and exposes an accessible source badge and manual refresh.

import { renderToStaticMarkup } from "react-dom/server";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { DashboardSnapshot, ShellError } from "./types";

const tauriMocks = vi.hoisted(() => ({
  isTauri: vi.fn<() => boolean>(() => false),
  invoke: vi.fn<(cmd: string) => Promise<unknown>>(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: tauriMocks.isTauri,
  invoke: tauriMocks.invoke,
}));

import { api, OFFLINE } from "./api";
import { applyLoadResult, Overview, SourceBadge, type LoadState } from "./App";
import {
  DEMO_SOURCE_TEXT, LIVE_VIEW_FAILED_TEXT, fetchSourcedDashboard, liveViewToSnapshot, sourceFromResult,
  type DaemonLiveView, type DataSource, type SourcedSnapshot,
} from "./daemonApi";
import { demoSnapshot } from "./demo";

const TOKEN = "tok_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
const LOCAL_PATH = "C:\\Users\\example\\.claude\\skills\\usage-watch\\daemon\\local-api.json";
const NOW = Date.parse("2026-12-05T17:00:00Z");

const FILE_SNAPSHOT: DashboardSnapshot = {
  ...demoSnapshot(),
  demo: false,
  snapshot_text: "Watcher snapshot updated 2 min ago",
  snapshot_age_s: 120,
  weekly_pct: 41,
  weekly_elapsed_pct: 40,
};

const LIVE_VIEW: DaemonLiveView = {
  source: "live",
  fallback_reason: null,
  status: {
    health: "running",
    watcher: "running",
    weekly_pct: 55,
    session_pct: 99,
    meters: [
      { name: "Claude", source: "claude", five_hour: null, week: 55, resets_at: null, as_of: null, live: true, note: null },
      { name: 7, source: "bad" },
      "junk",
    ],
  },
  pacing: { weekly_pct: null, weekly_elapsed_pct: "40", session_pct: 12.5, weekly_left_m: Number.NaN },
  providers: {},
  snapshot: null,
};

function snapshotView(reason: DaemonLiveView["fallback_reason"], snapshot: DashboardSnapshot | null = FILE_SNAPSHOT): DaemonLiveView {
  return { source: "snapshot", fallback_reason: reason, status: null, pacing: null, providers: null, snapshot };
}

function overview(snap: LoadState<DashboardSnapshot>, source: DataSource | null, busy = false): string {
  return renderToStaticMarkup(
    <Overview snap={snap} providers={null} now={NOW} busy={busy} onRefresh={() => {}} source={source} />,
  );
}

const loaded = (data: DashboardSnapshot): LoadState<DashboardSnapshot> =>
  ({ data, offline: null, error: null, errorCode: null });

beforeEach(() => {
  tauriMocks.isTauri.mockReset();
  tauriMocks.invoke.mockReset();
});

describe("live view mapping", () => {
  it("keeps unknown or malformed live pacing values null, never 0", () => {
    const s = liveViewToSnapshot(LIVE_VIEW);
    expect(s.weekly_pct).toBeNull(); // pacing says null: wins over status 55
    expect(s.weekly_elapsed_pct).toBeNull(); // string "40" is not a number
    expect(s.weekly_left_m).toBeNull(); // NaN
    expect(s.session_budget_m).toBeNull(); // absent everywhere
    expect(s.session_pct).toBe(12.5);
    expect(s.health).toBe("running");
    expect(s.demo).toBe(false);
    expect(s.meters).toHaveLength(1);
    expect(s.meters[0].five_hour).toBeNull();
  });

  it("maps unknown health to unknown", () => {
    expect(liveViewToSnapshot({ ...LIVE_VIEW, status: { health: "great" } }).health).toBe("unknown");
  });
});

// Raw fw-daemon /v1/status (runtime.rs): no health, watcher, now, snapshot_age_s or advice; RFC3339 stamps;
// meters is a provider-keyed map when present.
const RAW_STATUS = {
  reading: null, error: null, pid: 4242, interval_s: 60,
  updated_at: "2026-12-05T16:59:30+00:00", snapshot_at: "2026-12-05T16:58:00Z",
  level: "even", pace_line: "on pace", weekly_pct: 41, weekly_left_m: 20, weekly_elapsed_pct: 40,
  session_pct: 12, session_window: "15:00-20:00", session_left_m: 30, session_budget_m: 40, reset: "Fri 13:00",
};
const rawView = (status: Record<string, unknown>): DaemonLiveView =>
  ({ source: "live", fallback_reason: null, status, pacing: null, providers: null, snapshot: null });

describe("raw fw-daemon payloads", () => {
  it("derives watcher, health, age and now from RFC3339 stamps", () => {
    const s = liveViewToSnapshot(rawView(RAW_STATUS), NOW);
    expect(s.watcher).toBe("running");
    expect(s.health).toBe("running");
    expect(s.snapshot_age_s).toBe(120); // from snapshot_at, not updated_at
    expect(s.now).toBe("2026-12-05T16:59:30.000Z");
    expect(s.weekly_pct).toBe(41);
    expect(s.advice).toBeNull();
  });

  it("is degraded on a non-empty error and stale past max(300, 3x interval)", () => {
    expect(liveViewToSnapshot(rawView({ ...RAW_STATUS, error: "invalid poll snapshot" }), NOW).health).toBe("degraded");
    const old = { ...RAW_STATUS, snapshot_at: "2026-12-05T16:54:59Z" }; // 301 s
    expect(liveViewToSnapshot(rawView(old), NOW).health).toBe("stale");
    expect(liveViewToSnapshot(rawView({ ...old, interval_s: 200 }), NOW).health).toBe("running"); // limit 600 s
  });

  it("clamps small clock skew to 0 and treats far-future or unparseable stamps as unknown", () => {
    const skew = liveViewToSnapshot(rawView({ ...RAW_STATUS, snapshot_at: "2026-12-05T17:00:03Z" }), NOW);
    expect(skew.snapshot_age_s).toBe(0);
    const future = { ...RAW_STATUS, pid: null, snapshot_at: "2026-12-05T17:00:06Z", updated_at: "2026-12-05T17:00:06Z" };
    const f = liveViewToSnapshot(rawView(future), NOW);
    expect(f.snapshot_age_s).toBeNull();
    expect(f.watcher).toBe("unknown");
    expect(f.health).toBe("unknown");
    const junk = liveViewToSnapshot(rawView({ ...RAW_STATUS, pid: 0, snapshot_at: "nope", updated_at: "x" }), NOW);
    expect(junk.snapshot_age_s).toBeNull();
    expect(junk.watcher).toBe("unknown");
    expect(junk.now).toBe(new Date(NOW).toISOString());
  });

  it("keeps watcher running on a positive pid alone", () => {
    expect(liveViewToSnapshot(rawView({ pid: 7 }), NOW).watcher).toBe("running");
  });

  it("maps provider-keyed meters like fw-cli status", () => {
    const meters = {
      claude: {
        ok: true, stale: false, as_of: "2026-12-05T16:59:00Z",
        five_hour: { pct: 30, resets_at: "2026-12-05T19:00:00Z" }, seven_day: { pct: 55 },
      },
      codex: {
        ok: true, stale: false,
        primary: { pct: 10, window_min: 300, resets_at_epoch: NOW / 1000 + 600 }, secondary: { pct: 70, window_min: 10080 },
      },
      gemini: { ok: true, stale: false, five_hour: { pct: 5, resets_at: "2026-12-05T16:00:00Z" } },
      openrouter: null,
    };
    const s = liveViewToSnapshot(rawView({ ...RAW_STATUS, meters }), NOW);
    expect(s.meters_unavailable).toBe(false);
    expect(s.meters.map((m) => m.name)).toEqual(["Claude", "Codex", "Gemini", "OpenRouter"]);
    const [claude, codex, gemini, openrouter] = s.meters;
    expect(claude).toMatchObject({ source: "claude", five_hour: 30, week: 55, live: true, note: null,
      resets_at: "2026-12-05T19:00:00.000Z", as_of: "2026-12-05T16:59:00Z" });
    expect(codex).toMatchObject({ five_hour: 10, week: 70, live: true });
    expect(gemini).toMatchObject({ five_hour: null, week: null, live: false, note: "no current window" }); // reset passed
    expect(openrouter).toMatchObject({ five_hour: null, live: false, note: "not connected yet" });
  });

  it("says meters are unavailable (not unconfigured) when live data has none", () => {
    const s = liveViewToSnapshot(rawView(RAW_STATUS), NOW);
    expect(s.meters).toEqual([]);
    expect(s.meters_unavailable).toBe(true);
    const html = overview(loaded(s), { kind: "live", reason: null });
    expect(html).toContain("Meters unavailable from the live API.");
    expect(html).not.toContain("No live meters are configured.");
    const empty = overview(loaded(liveViewToSnapshot(rawView({ ...RAW_STATUS, meters: {} }), NOW)), { kind: "live", reason: null });
    expect(empty).toContain("No live meters are configured.");
  });
});

describe("dashboard loader", () => {
  it("uses live API data when the daemon answers", async () => {
    const dashboard = vi.fn(async () => FILE_SNAPSHOT);
    const r = await fetchSourcedDashboard(async () => LIVE_VIEW, dashboard);
    expect(r.source).toEqual({ kind: "live", reason: null });
    expect(r.snapshot.session_pct).toBe(12.5);
    expect(dashboard).not.toHaveBeenCalled();
  });

  it("falls back to the carried snapshot with a fixed reason", async () => {
    const r = await fetchSourcedDashboard(async () => snapshotView("http_disabled"), async () => demoSnapshot());
    expect(r.source.kind).toBe("snapshot");
    expect(r.source.reason).toMatch(/switched off/);
    expect(r.snapshot).toBe(FILE_SNAPSHOT);
  });

  it("falls back to get_dashboard_snapshot when the live command fails, without echoing its message", async () => {
    const failing: ShellError = { code: "command_failed", message: `boom ${TOKEN} ${LOCAL_PATH}` };
    const r = await fetchSourcedDashboard(async () => { throw failing; }, async () => FILE_SNAPSHOT);
    expect(r.source).toEqual({ kind: "snapshot", reason: LIVE_VIEW_FAILED_TEXT });
    expect(r.snapshot).toBe(FILE_SNAPSHOT);
  });

  it("re-throws offline outside Tauri so demo data is used", async () => {
    tauriMocks.isTauri.mockReturnValue(false);
    await expect(fetchSourcedDashboard(api.liveView, api.dashboard)).rejects.toBe(OFFLINE);
    expect(tauriMocks.invoke).not.toHaveBeenCalled();
    const settled: PromiseSettledResult<SourcedSnapshot> = { status: "rejected", reason: OFFLINE };
    expect(sourceFromResult(settled, null, true)).toEqual({ kind: "demo", reason: DEMO_SOURCE_TEXT });
  });

  it("calls get_daemon_live_view inside Tauri", async () => {
    tauriMocks.isTauri.mockReturnValue(true);
    tauriMocks.invoke.mockImplementation(async (cmd) => (cmd === "get_daemon_live_view" ? LIVE_VIEW : FILE_SNAPSHOT));
    const r = await fetchSourcedDashboard(api.liveView, api.dashboard);
    expect(tauriMocks.invoke).toHaveBeenCalledWith("get_daemon_live_view");
    expect(r.source.kind).toBe("live");
  });

  it("keeps the previous source when a live refresh fails", () => {
    const prev: DataSource = { kind: "live", reason: null };
    const failed: PromiseSettledResult<SourcedSnapshot> = { status: "rejected", reason: { code: "timeout", message: "x" } };
    expect(sourceFromResult(failed, prev, false)).toBe(prev);
  });
});

describe("source badge", () => {
  it("shows Live API and keeps unknown live values as ?", () => {
    const html = overview(loaded(liveViewToSnapshot(LIVE_VIEW)), { kind: "live", reason: null });
    expect(html).toContain(">Live API<");
    expect(html).toContain('class="badge source-live"');
    expect(html).toContain("Live daemon data");
    // weekly_pct is unknown live: "?" not 0%.
    expect(html).toMatch(/Weekly used<\/div><div class="stat-value">\?</);
    expect(html).not.toMatch(/stat-value">0%/);
    expect(html).not.toMatch(/stat-value">0\.0M/);
  });

  it("shows Snapshot with a polite fallback reason that leaks no token or path", async () => {
    const r = await fetchSourcedDashboard(async () => snapshotView("unauthorized"), async () => FILE_SNAPSHOT);
    const html = overview(loaded(r.snapshot), r.source);
    expect(html).toContain(">Snapshot<");
    expect(html).toContain('class="badge source-snapshot"');
    expect(html).toMatch(/role="status" aria-live="polite">Data source: Snapshot\. Live daemon refused this window/);
    expect(html).toContain('aria-describedby="data-source-reason"');
    expect(html).toContain('title="Live daemon refused this window; showing the saved snapshot."');
    expect(html).not.toContain(TOKEN);
    expect(html).not.toMatch(/[A-Za-z]:\\|local-api\.json/);
  });

  it("keeps the polite live region mounted before any source is known", () => {
    const html = renderToStaticMarkup(<SourceBadge source={null} />);
    expect(html).toContain('id="data-source-reason"');
    expect(html).toContain('aria-live="polite"');
    expect(html).not.toContain("badge");
  });

  it("shows unknown snapshot pacing as ? under the Snapshot badge", () => {
    const unknown = { ...FILE_SNAPSHOT, weekly_pct: null, session_pct: null, weekly_left_m: null };
    const html = overview(loaded(unknown), { kind: "snapshot", reason: LIVE_VIEW_FAILED_TEXT });
    expect(html).not.toMatch(/stat-value">0%/);
    expect(html).toMatch(/5h window<\/div><div class="stat-value">\?</);
  });
});

describe("manual refresh", () => {
  it("is a keyboard-reachable button, enabled when idle", () => {
    const html = overview(loaded(FILE_SNAPSHOT), { kind: "snapshot", reason: null });
    expect(html).toMatch(/<button type="button" class="btn" aria-busy="false" aria-label="Refresh usage data now">Refresh<\/button>/);
  });

  it("is disabled and busy while loading", () => {
    const html = overview(loaded(FILE_SNAPSHOT), { kind: "live", reason: null }, true);
    expect(html).toMatch(/<button type="button" class="btn" disabled="" aria-busy="true" aria-label="Refreshing usage data">Refreshing…<\/button>/);
  });

  it("reuses unchanged JSON on reconnect, clears errors and applies changed readings", () => {
    const previous = loaded(FILE_SNAPSHOT);
    const refresh = (prev: LoadState<DashboardSnapshot>, value = { ...FILE_SNAPSHOT }) =>
      applyLoadResult({ status: "fulfilled", value }, prev, () => demoSnapshot(), false);
    expect(refresh(previous)).toBe(previous);
    const recovered = refresh({ ...previous, error: "late", errorCode: "timeout" });
    expect(recovered.data).toBe(previous.data);
    expect(recovered.error).toBeNull();
    expect(recovered.errorCode).toBeNull();
    expect(refresh(previous, { ...FILE_SNAPSHOT, demo: !FILE_SNAPSHOT.demo }).data).not.toBe(previous.data);
  });

  it("shares equal meters across reordered status keys and age ticks, then renders a nested change", () => {
    const data = liveViewToSnapshot(LIVE_VIEW, NOW);
    const previous = loaded(data);
    const refresh = (value: DashboardSnapshot) =>
      applyLoadResult({ status: "fulfilled", value }, previous, demoSnapshot, false);
    const reordered = { ...structuredClone(data), meters: data.meters.map(({ week, ...rest }) => ({ week, ...rest })) };
    expect(refresh(reordered)).toBe(previous);
    const aged = refresh({ ...reordered, snapshot_age_s: 99 });
    expect(aged.data?.meters).toBe(data.meters);
    expect(aged.data?.snapshot_age_s).toBe(99);
    reordered.meters[0].week = 78;
    const changed = refresh(reordered);
    expect(overview(changed, { kind: "live", reason: null })).toContain("78%");
    expect(data.meters[0].week).toBe(55);
    expect(refresh({ ...reordered, meters: [] }).data?.meters).toEqual([]);
  });

  it("a failed refresh keeps the last live data and source", () => {
    const prev = loaded(liveViewToSnapshot(LIVE_VIEW));
    const next = applyLoadResult<DashboardSnapshot>({ status: "rejected", reason: { code: "timeout", message: "late" } },
      prev, () => demoSnapshot(), false);
    expect(next.data).toBe(prev.data);
    expect(next.error).toBe("late");
  });
});
