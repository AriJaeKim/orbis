// Step 8 polish: keyboard tab navigation, ARIA landmarks/attributes, and fail-closed unknown/offline states.
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import type { DashboardSnapshot, ProvidersPacingView } from "./types";

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: () => false,
  invoke: vi.fn(),
}));

import { resolveRoute, sectionOf } from "./routeRegistry";
import { OFFLINE } from "./api";
import { App, Overview, VIEWS, type LoadState } from "./App";
import { ErrorBanner, OfflineBanner, StatusSlot } from "./Banners";
import { DEMO_PROVIDERS_PACING, DEMO_SNAPSHOT } from "./demo";
import { UNAVAILABLE, UNKNOWN } from "./format";
import { NavTabs, nextTabIndex } from "./NavTabs";
import { ProvidersPacing } from "./ProvidersPacingPanel";

const COUNT = VIEWS.length;
/// Any rendered "0%" or bare "0" metric cell would mean an unknown value leaked through as zero.
const ZERO_METRIC = /(>|\s)0(\.0)?(%|M)?</;

const UNKNOWN_SNAPSHOT: DashboardSnapshot = {
  ...DEMO_SNAPSHOT,
  demo: false,
  weekly_pct: null,
  weekly_elapsed_pct: null,
  weekly_left_m: null,
  session_pct: null,
  session_left_m: null,
  session_budget_m: null,
  snapshot_age_s: null,
  reset: null,
  meters: [{ name: "Claude", source: "claude", five_hour: null, week: null, resets_at: null, as_of: null, live: false, note: null }],
};

function overview(snap: LoadState<DashboardSnapshot> | null): string {
  return renderToStaticMarkup(<Overview snap={snap} providers={null} now={0} busy={false} onRefresh={() => undefined} />);
}

describe("nextTabIndex", () => {
  it("moves right/down and wraps from the last tab to the first", () => {
    expect(nextTabIndex("ArrowRight", 0, COUNT)).toBe(1);
    expect(nextTabIndex("ArrowDown", 1, COUNT)).toBe(2);
    expect(nextTabIndex("ArrowRight", COUNT - 1, COUNT)).toBe(0);
  });

  it("moves left/up and wraps from the first tab to the last", () => {
    expect(nextTabIndex("ArrowLeft", 2, COUNT)).toBe(1);
    expect(nextTabIndex("ArrowUp", 1, COUNT)).toBe(0);
    expect(nextTabIndex("ArrowLeft", 0, COUNT)).toBe(COUNT - 1);
  });

  it("jumps to the ends with Home and End", () => {
    expect(nextTabIndex("Home", 2, COUNT)).toBe(0);
    expect(nextTabIndex("End", 0, COUNT)).toBe(COUNT - 1);
  });

  it("ignores other keys and empty tab lists", () => {
    expect(nextTabIndex("Enter", 1, COUNT)).toBeNull();
    expect(nextTabIndex("a", 1, COUNT)).toBeNull();
    expect(nextTabIndex("ArrowRight", 0, 0)).toBeNull();
  });

  it("recovers from an out-of-range current index", () => {
    expect(nextTabIndex("ArrowRight", -1, COUNT)).toBe(1);
    expect(nextTabIndex("ArrowLeft", COUNT + 5, COUNT)).toBe(COUNT - 1);
  });
});

describe("App landmarks and tablist", () => {
  const html = renderToStaticMarkup(<App />);

  it("resolves every saved destination, section and alias to its original content", () => {
    const routes = {
      home: ["home", "overview", "approvals", "now"],
      chats: ["chats", "chat"],
      work: ["work", "schedules", "flowchart"],
      system: ["system", "settings", "panels", "fleet", "updates", "usage", "providers", "graph", "orbit", "diagnostics"],
    };
    const aliases: Record<string, string> = {
      home: "overview", now: "overview", settings: "panels", system: "panels", fleet: "updates", usage: "providers", orbit: "graph",
    };
    for (const [tab, names] of Object.entries(routes)) {
      for (const name of names) {
        const route = resolveRoute(name);
        expect(route).toBeDefined();
        if (route && tab !== "chats") expect(sectionOf(route)).toBe(aliases[name] ?? name);
        const html = renderToStaticMarkup(<App initialView={route} />);
        expect(html).toContain(`id="tab-${tab}" aria-selected="true"`);
      }
    }
  });

  it("uses nav and main landmarks", () => {
    expect(html).toMatch(/<nav class="nav" aria-label="Orbis">/);
    expect(html).toMatch(/<main class="content" id="panel-home" role="tabpanel" aria-labelledby="tab-home" tabindex="0">/);
  });

  it("renders the views as a labelled tablist with one tab per view", () => {
    expect(html).toMatch(/role="tablist" aria-label="Sections"/);
    expect(VIEWS.map(v => v.label)).toEqual(["Now", "Chat", "Work", "System"]);
    expect(html.match(/role="tab"/g)).toHaveLength(4);
  });

  it("selects only the active tab and keeps only it in the Tab order (roving tabindex)", () => {
    expect(html).toContain('id="tab-home" aria-selected="true" aria-controls="panel-home" tabindex="0"');
    for (const v of VIEWS.slice(1)) {
      expect(html).toContain(`id="tab-${v.id}" aria-selected="false" aria-controls="panel-${v.id}" tabindex="-1"`);
    }
  });

  it("moves selection when another tab is active", () => {
    const nav = renderToStaticMarkup(<NavTabs tabs={VIEWS} active="system" onSelect={() => undefined} label="Sections" />);
    expect(nav).toContain('id="tab-system" aria-selected="true"');
    expect(nav).toContain('id="tab-home" aria-selected="false"');
    expect(nav.match(/tabindex="0"/g)).toHaveLength(1);
  });
});

describe("status banners", () => {
  it("announces only ESTOP assertively when other alerts are waiting", () => {
    const slot = renderToStaticMarkup(<StatusSlot estop="Emergency stop" onOpenSettings={vi.fn()}
      loads={[["snapshot", { data: null, offline: "Offline", error: "Timed out" }]]} />);
    expect(slot.match(/role="alert"/g)).toHaveLength(1);
    expect(slot).toContain('aria-live="assertive"');
    expect(slot).toContain('aria-expanded="false">+2 alerts');
    expect(slot).not.toMatch(/Offline|Timed out/);
    expect(renderToStaticMarkup(<StatusSlot loads={[]} />)).toBe("");
  });

  it("announce politely", () => {
    expect(renderToStaticMarkup(<OfflineBanner reason="Offline." />)).toContain('role="status" aria-live="polite"');
    expect(renderToStaticMarkup(<ErrorBanner error="Boom." hasLiveData={false} subject="x" />))
      .toContain('role="alert" aria-live="polite"');
  });

  it("render nothing without a message", () => {
    expect(renderToStaticMarkup(<OfflineBanner reason={null} />)).toBe("");
    expect(renderToStaticMarkup(<ErrorBanner error={null} hasLiveData={false} subject="x" />)).toBe("");
  });
});

describe("fail-closed unknown and offline states", () => {
  it("uses ? and Unavailable as the unknown markers", () => {
    expect(UNKNOWN).toBe("?");
    expect(UNAVAILABLE).toBe("Unavailable");
  });

  it("shows a neutral Unavailable state, not zeros, when the snapshot failed with no live data", () => {
    const html = overview({ data: null, offline: null, error: "Fleet Watch could not be reached.", errorCode: "x" });
    expect(html).toContain("Usage unavailable.");
    expect(html).toContain('class="empty" role="status" aria-live="polite"');
    expect(html).not.toMatch(ZERO_METRIC);
    expect(html).not.toContain("stat-value");
  });

  it("renders every unknown metric as ?, never 0 or 0%", () => {
    const html = overview({ data: UNKNOWN_SNAPSHOT, offline: null, error: null, errorCode: null });
    expect(html).not.toMatch(ZERO_METRIC);
    expect(html).toContain('<div class="stat-value">?</div>');
    expect(html).toContain("Resets ?");
    expect(html).toContain("Pace unknown");
  });

  it("marks unknown meter bars Unavailable with no fill and no aria-valuenow", () => {
    const html = overview({ data: UNKNOWN_SNAPSHOT, offline: null, error: null, errorCode: null });
    expect(html).toContain('class="bar unknown" role="meter" aria-label="Weekly"');
    expect(html).toContain('aria-valuetext="Unavailable"');
    expect(html).not.toContain("aria-valuenow");
    expect(html).not.toContain("width:0%");
  });

  it("reports known meter bars with a numeric value", () => {
    const html = overview({ data: DEMO_SNAPSHOT, offline: OFFLINE.message, error: null, errorCode: null });
    expect(html).toMatch(/role="meter" aria-label="Weekly" aria-valuemin="0" aria-valuemax="100" aria-valuenow="\d+"/);
    expect(html).toContain("Demo data.");
  });

  it("keeps pacing caps unknown when meters are unavailable", () => {
    const loaded: LoadState<ProvidersPacingView> = { data: DEMO_PROVIDERS_PACING, offline: null, error: null, errorCode: null };
    const html = renderToStaticMarkup(<ProvidersPacing loaded={loaded} meters={null} />);
    expect(html).toContain("usage ?");
    expect(html).not.toMatch(/>0%/);
  });
});
