import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: () => false,
  invoke: vi.fn(),
}));

import { App, CachedSnapshotStatusPill, Overview } from "./App";
import {
  CACHED_SNAPSHOT_REASON,
  CACHED_SNAPSHOT_STORAGE_KEY,
  describeCatchingUpStatus,
  loadCachedSnapshot,
  saveCachedSnapshot,
} from "./cachedSnapshot";
import type { ConnectionStatus } from "./connectionRuntime";
import { DEMO_SNAPSHOT } from "./demo";
import type { StorageLike } from "./shellState";
import {
  applyThemeVarsToElement,
  createDefaultThemeStudioState,
  reduceThemeStudioState,
  themeTokensToCssVars,
  type StyleTargetLike,
} from "./components/theme-studio/themeStudioState";
import { PrioritizationMvpBoard } from "./components/timeline/PrioritizationMvpBoard";
import type { DashboardSnapshot } from "./types";

interface FsNodeMod {
  readdirSync: (path: string, opts: { withFileTypes: true }) => Array<{ name: string; isDirectory: () => boolean }>;
  readFileSync: (path: string, encoding: "utf8") => string;
}

interface PathNodeMod {
  join: (...parts: string[]) => string;
}

interface UrlNodeMod {
  fileURLToPath: (url: URL) => string;
}

const EMOJI_OR_STAR_RE = /[\u{1F000}-\u{1FAFF}\u{2600}-\u{26FF}\uFE0F\u200D]/u;

function createMemoryStorage(): StorageLike & { store: Map<string, string> } {
  const store = new Map<string, string>();
  return {
    store,
    getItem: (key: string) => store.get(key) ?? null,
    setItem: (key: string, value: string) => {
      store.set(key, value);
    },
  };
}

const LIVE_SNAP: DashboardSnapshot = {
  ...DEMO_SNAPSHOT,
  demo: false,
  snapshot_age_s: 120,
  snapshot_text: "Live daemon data",
};

const NOW_MS = Date.parse("2026-12-09T20:00:00Z");

describe("Pre-OSS UI Polish Wave — Zero Emojis in desktop/src UI", () => {
  it("contains zero visible UI emojis or decorative stars in any non-test desktop/src source file", async () => {
    const fsModName = "node:fs";
    const pathModName = "node:path";
    const urlModName = "node:url";
    const fs = (await import(/* @vite-ignore */ fsModName)) as FsNodeMod;
    const path = (await import(/* @vite-ignore */ pathModName)) as PathNodeMod;
    const url = (await import(/* @vite-ignore */ urlModName)) as UrlNodeMod;

    const srcRoot = url.fileURLToPath(new URL("./", import.meta.url));
    const violations: string[] = [];

    const walk = (dir: string) => {
      for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
        const full = path.join(dir, entry.name);
        if (entry.isDirectory()) {
          if (entry.name === "__tests__") continue;
          walk(full);
          continue;
        }
        if (entry.name.includes(".test.")) continue;
        if (!/\.(?:ts|tsx|css|html)$/.test(entry.name)) continue;
        const content = fs.readFileSync(full, "utf8");
        const lines = content.split(/\r?\n/);
        lines.forEach((line, idx) => {
          if (EMOJI_OR_STAR_RE.test(line)) {
            violations.push(`${full}:${idx + 1}: ${line.trim()}`);
          }
        });
      }
    };

    walk(srcRoot);
    expect(violations).toEqual([]);
  });

  it("renders monochrome SVG Pinned badge instead of star glyph in PrioritizationMvpBoard", () => {
    const html = renderToStaticMarkup(
      <PrioritizationMvpBoard
        items={[
          {
            id: "core-1",
            title: "Zero-Crash Failover",
            category: "Reliability",
            coreEssential: true,
            viabilityWeight: 100,
            effort: 20,
            impact: 95,
            cost: 4,
            summary: "Quota-aware retries.",
          },
        ]}
        initialPinnedIds={["core-1"]}
        nowMs={NOW_MS}
      />,
    );
    expect(html).not.toContain("★");
    expect(html).toContain("[Pinned]");
    expect(html).toContain("prio-pin-badge");
  });
});

describe("Pre-OSS UI Polish Wave — Theme Token Propagation Across Active Surfaces", () => {
  it("synchronizes all active token families (--bg, --panel, --panel-2, --line, --ink, --fw-*, --gem-*, --glass-*) across dark, light, and high-contrast themes", () => {
    const base = createDefaultThemeStudioState();
    const alabaster = reduceThemeStudioState(base, { type: "select_preset", presetId: "alabaster" });
    const vars = themeTokensToCssVars(alabaster);

    expect(vars["--bg"]).toBe("#f2f0ea");
    expect(vars["--bg-well"]).toBe("#f2f0ea");
    expect(vars["--fw-canvas"]).toBe("#f2f0ea");
    expect(vars["--gem-bg"]).toBe("#f2f0ea");
    expect(vars["--surface"]).toBe("#f2f0ea");
    expect(vars["--panel"]).toBe("#fdfcf9");
    expect(vars["--bg-card"]).toBe("#fdfcf9");
    expect(vars["--fw-surface-1"]).toBe("#fdfcf9");
    expect(vars["--gem-surface"]).toBe("#fdfcf9");
    expect(vars["--panel-2"]).toBeTruthy();
    expect(vars["--fw-surface-2"]).toBe(vars["--panel-2"]);
    expect(vars["--gem-surface-2"]).toBe(vars["--panel-2"]);
    expect(vars["--accent"]).toBe("#1159b8");
    expect(vars["--gem-accent"]).toBe("#1159b8");
    expect(vars["--fw-accent"]).toBe("#1159b8");
    expect(vars["--accent-ink"]).toBeTruthy();
    expect(vars["--fw-color-scheme"]).toBe("light");

    const applied = new Map<string, string>();
    const attrs = new Map<string, string>();
    const fakeEl: StyleTargetLike = {
      style: {
        setProperty: (k, v) => {
          applied.set(k, v);
        },
        colorScheme: "",
      },
      setAttribute: (k, v) => {
        attrs.set(k, v);
      },
    };

    applyThemeVarsToElement(alabaster, fakeEl);
    expect(applied.get("--bg")).toBe("#f2f0ea");
    expect(applied.get("--gem-surface")).toBe("#fdfcf9");
    expect(fakeEl.style.colorScheme).toBe("light");
    expect(attrs.get("data-theme-mode")).toBe("light");

    const hc = reduceThemeStudioState(base, { type: "select_preset", presetId: "high-contrast" });
    applyThemeVarsToElement(hc, fakeEl);
    expect(attrs.get("data-theme-mode")).toBe("high-contrast");
    expect(applied.get("--bg")).toBe("#000000");
  });

  it("removes hardcoded dark surface overrides from active shell stylesheets so theme tokens govern all surfaces", async () => {
    const fsModName = "node:fs";
    const urlModName = "node:url";
    const fs = (await import(/* @vite-ignore */ fsModName)) as FsNodeMod;
    const url = (await import(/* @vite-ignore */ urlModName)) as UrlNodeMod;

    const stylesCss = fs.readFileSync(url.fileURLToPath(new URL("./styles.css", import.meta.url)), "utf8");
    const nonRootStyles = stylesCss.replace(/:root\s*\{[\s\S]*?\}/, "");
    expect(nonRootStyles).not.toContain("#06231a");
    expect(nonRootStyles).not.toContain("#2fb8d6");
    expect(nonRootStyles).not.toContain("#c7d5ec");
    expect(nonRootStyles).not.toContain("#dbe6f7");
    expect(nonRootStyles).not.toContain("rgba(8, 12, 20");

    const cmdkCss = fs.readFileSync(
      url.fileURLToPath(new URL("./components/commandPalette.css", import.meta.url)),
      "utf8",
    );
    expect(cmdkCss).not.toMatch(/background:\s*#1e283e/);

    const fmsCss = fs.readFileSync(
      url.fileURLToPath(new URL("./components/fleetMeshSharing.css", import.meta.url)),
      "utf8",
    );
    expect(fmsCss).not.toContain("rgba(24, 32, 50, 0.65)");

    // Root shell binds live CSS custom properties cleanly on render.
    const appHtml = renderToStaticMarkup(<App />);
    expect(appHtml).toContain("--gem-bg:");
    expect(appHtml).toContain("--fw-canvas:");
  });
});

describe("Pre-OSS UI Polish Wave — Cached Snapshot & Calm Reconnecting Status Pill", () => {
  it("persists non-demo live snapshots and rejects demo, corrupt, or expired cache entries", () => {
    const storage = createMemoryStorage();
    expect(saveCachedSnapshot(DEMO_SNAPSHOT, NOW_MS, storage)).toBe(false);
    expect(storage.getItem(CACHED_SNAPSHOT_STORAGE_KEY)).toBeNull();

    expect(saveCachedSnapshot(LIVE_SNAP, NOW_MS - 120_000, storage)).toBe(true);
    const loaded = loadCachedSnapshot(storage, NOW_MS);
    expect(loaded).not.toBeNull();
    expect(loaded?.snapshot.demo).toBe(false);
    expect(loaded?.cachedAtMs).toBe(NOW_MS - 120_000);

    // Expired entry (> 7 days) is rejected.
    expect(loadCachedSnapshot(storage, NOW_MS + 10 * 24 * 60 * 60 * 1000)).toBeNull();

    // Corrupt JSON fails closed cleanly.
    storage.setItem(CACHED_SNAPSHOT_STORAGE_KEY, "{broken");
    expect(loadCachedSnapshot(storage, NOW_MS)).toBeNull();
  });

  it("renders a calm reconnecting/cached-snapshot pill with explicit age when daemon poll is catching up, and hides when fresh live", () => {
    const liveConn: ConnectionStatus = { transport: "connected", freshness: "fresh", live: true, retryInMs: null };
    expect(
      describeCatchingUpStatus({
        snapshot: LIVE_SNAP,
        source: { kind: "live", reason: null },
        connection: liveConn,
        busy: false,
        nowMs: NOW_MS,
      }).visible,
    ).toBe(false);

    // Demo snapshots never trigger the catching-up pill.
    expect(
      describeCatchingUpStatus({
        snapshot: DEMO_SNAPSHOT,
        source: { kind: "demo", reason: "demo" },
        connection: null,
        busy: true,
        nowMs: NOW_MS,
      }).visible,
    ).toBe(false);

    // Reconnecting shows explicit age and retry countdown.
    const reconnectingConn: ConnectionStatus = {
      transport: "reconnecting",
      freshness: "cached",
      live: false,
      retryInMs: 4200,
    };
    const reconnectingHtml = renderToStaticMarkup(
      <CachedSnapshotStatusPill
        snapshot={LIVE_SNAP}
        source={{ kind: "snapshot", reason: CACHED_SNAPSHOT_REASON }}
        connection={reconnectingConn}
        busy={false}
        cachedAtMs={NOW_MS - 180_000}
        nowMs={NOW_MS}
      />,
    );
    expect(reconnectingHtml).toContain('data-testid="cached-snapshot-pill"');
    expect(reconnectingHtml).toContain("Cached snapshot · Reconnecting…");
    expect(reconnectingHtml).toContain("5m ago"); // Already 2m old when cached 3m ago.
    expect(reconnectingHtml).toContain("retrying in 5s");

    // Unknown age is reported honestly as "snapshot age unknown", never "0s".
    const unknownAgeSnap: DashboardSnapshot = { ...LIVE_SNAP, snapshot_age_s: null };
    const unknownAgeHtml = renderToStaticMarkup(
      <Overview
        snap={{ data: unknownAgeSnap, offline: null, error: null, errorCode: null }}
        providers={null}
        now={NOW_MS}
        busy
        onRefresh={() => undefined}
        source={{ kind: "snapshot", reason: CACHED_SNAPSHOT_REASON }}
        connection={null}
        cachedSnapshotAtMs={NOW_MS - 120_000}
      />,
    );
    expect(unknownAgeHtml).toContain('data-testid="cached-snapshot-pill"');
    expect(unknownAgeHtml).toContain("Cached snapshot · Catching up…");
    expect(unknownAgeHtml).toContain("snapshot age unknown");
    expect(unknownAgeHtml).not.toContain("0s");

    // Saved snapshot without a receipt timestamp is still distinguished from a live poll.
    expect(
      describeCatchingUpStatus({
        snapshot: LIVE_SNAP,
        source: { kind: "snapshot", reason: "Daemon returned a saved snapshot." },
        connection: null,
        busy: false,
        cachedAtMs: null,
        nowMs: NOW_MS,
      }),
    ).toMatchObject({
      visible: true,
      variant: "cached",
      label: "Saved snapshot",
    });
  });
});
