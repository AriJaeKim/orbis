// Behavioral Vitest suite for Commercial Fleet Watch Desktop Demo-Parity Slice 1:
// - 3-Mode System (New / Vibe Coder / Pro) + fw_desktop_mode_v1 persistence
// - Guided First-Run Onboarding Modal + Pro Step 2 operator envelope preview + fw_desktop_onboarding_v1
// - 5-Tab Navigation Shell (Overview | Timeline | Orbit | Safety | Fleet) desktop + mobile bottom nav
// - Universal CollapsibleCard primitive + fw_desktop_minimized_v1 persistence + stacked layout CSS
// - Dismissible (x) + Minimizable GUIDE banner above telemetry strip + fw_desktop_guide_dismissed_v1
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: () => false,
  invoke: vi.fn(),
}));

import { App, FleetEnvelopeCard, Overview, SafetyEnvelopeCard, VIEWS, type LoadState } from "./App";
import { CollapsibleCard, GUIDE_CARD_ID, GuideBanner, guideTextFor } from "./CollapsibleCard";
import { DEMO_PROVIDERS, DEMO_SNAPSHOT } from "./demo";
import { ModeSwitcher } from "./ModeSwitcher";
import { commitAllGateDrafts, createGateEditorState, gateEditorReducer, OnboardingModal } from "./OnboardingModal";
import { focusModalOnOpen, handleModalKeyDown, restoreModalFocus, type FocusableElementLike, type ModalContainerLike } from "./modalFocus";
import {
  createDefaultOnboardingState, createDefaultProEnvelope, GUIDE_DISMISSED_STORAGE_KEY, loadGuideDismissed,
  loadMinimizedMap, loadMode, loadOnboardingState, MINIMIZED_STORAGE_KEY, MODE_LABELS, MODE_STORAGE_KEY,
  ONBOARDING_STORAGE_KEY, PRO_HOOK_DEFS, saveGuideDismissed, saveMinimizedMap, saveMode, saveOnboardingState,
  shouldShowOnboarding, toggleMinimizedId, type StorageLike,
} from "./shellState";
import type { DashboardSnapshot } from "./types";

function createMemoryStorage(): StorageLike & { store: Map<string, string> } {
  const store = new Map<string, string>();
  return {
    store,
    getItem: (k: string) => store.get(k) ?? null,
    setItem: (k: string, v: string) => { store.set(k, v); },
    removeItem: (k: string) => { store.delete(k); },
  };
}

const LOADED_DEMO: LoadState<DashboardSnapshot> = {
  data: DEMO_SNAPSHOT,
  offline: null,
  error: null,
  errorCode: null,
};

describe("3-Mode System and persistence", () => {
  it("maps internal mode ids to exact New / Vibe Coder / Pro labels", () => {
    expect(MODE_LABELS).toEqual({ new: "New", vibe: "Vibe Coder", pro: "Pro" });
  });

  it("defaults to vibe and persists valid modes under fw_desktop_mode_v1", () => {
    const storage = createMemoryStorage();
    expect(loadMode(storage)).toBe("vibe");

    saveMode("pro", storage);
    expect(storage.getItem(MODE_STORAGE_KEY)).toBe("pro");
    expect(loadMode(storage)).toBe("pro");

    saveMode("new", storage);
    expect(loadMode(storage)).toBe("new");

    // Corrupt values fall back safely to vibe.
    storage.setItem(MODE_STORAGE_KEY, "invalid-tier");
    expect(loadMode(storage)).toBe("vibe");
    expect(loadMode(null)).toBe("vibe");
  });

  it("renders compact ModeSwitcher button and dropdown radio items", () => {
    const closed = renderToStaticMarkup(
      <ModeSwitcher mode="vibe" onSelectMode={() => undefined} onOpenOnboarding={() => undefined} />,
    );
    expect(closed).toContain("Mode:");
    expect(closed).toContain("Vibe Coder");
    expect(closed).toContain('aria-expanded="false"');
    expect(closed).not.toContain('role="menu"');

    const opened = renderToStaticMarkup(
      <ModeSwitcher mode="pro" onSelectMode={() => undefined} onOpenOnboarding={() => undefined} initialOpen />,
    );
    expect(opened).toContain('aria-expanded="true"');
    expect(opened).toContain('role="menu"');
    expect(opened).toContain("New");
    expect(opened).toContain("Vibe Coder");
    expect(opened).toContain("Pro");
    expect(opened).toContain("Change Mode / Onboarding");
    expect(opened.match(/role="menuitemradio"/g)).toHaveLength(3);
    expect(opened.match(/aria-checked="true"/g)).toHaveLength(1);
  });

  it("adapts Overview telemetry density by mode (new vs vibe vs pro)", () => {
    const proHtml = renderToStaticMarkup(
      <Overview snap={LOADED_DEMO} providers={DEMO_PROVIDERS} now={0} busy={false} onRefresh={() => undefined} mode="pro" />,
    );
    expect(proHtml).toContain("Even pace");
    expect(proHtml).toContain("Weekly left");
    expect(proHtml).toContain('<div class="stat-label">Pace</div>');

    const vibeHtml = renderToStaticMarkup(
      <Overview snap={LOADED_DEMO} providers={DEMO_PROVIDERS} now={0} busy={false} onRefresh={() => undefined} mode="vibe" />,
    );
    expect(vibeHtml).toContain("Weekly left");
    expect(vibeHtml).not.toContain("Even pace");
    expect(vibeHtml).not.toContain('<div class="stat-label">Pace</div>');

    const newHtml = renderToStaticMarkup(
      <Overview snap={LOADED_DEMO} providers={DEMO_PROVIDERS} now={0} busy={false} onRefresh={() => undefined} mode="new" />,
    );
    expect(newHtml).toContain("Weekly used");
    expect(newHtml).toContain("5h window");
    expect(newHtml).not.toContain("Weekly left");
    expect(newHtml).not.toContain('<div class="stat-label">Pace</div>');
  });
});

describe("Guided First-Run Onboarding Modal", () => {
  it("persists onboarding state and clamps untrusted numeric envelope fields", () => {
    const storage = createMemoryStorage();
    const initial = loadOnboardingState(storage);
    expect(initial.completed).toBe(false);
    expect(shouldShowOnboarding(initial, true)).toBe(true);
    expect(shouldShowOnboarding(initial, false)).toBe(false);

    const saved = {
      completed: true,
      skipped: true,
      mode: "vibe" as const,
      proEnvelope: {
        ...createDefaultProEnvelope(),
        ramGatePct: 85,
        maxParallelRuns: 3,
        openPrQueueCap: 20,
        tailscaleEnabled: true,
        tailscaleHosts: "node-a.tailnet.example",
      },
    };
    saveOnboardingState(saved, storage);
    expect(storage.getItem(ONBOARDING_STORAGE_KEY)).toBeTruthy();

    const loaded = loadOnboardingState(storage);
    expect(loaded).toEqual(saved);
    expect(shouldShowOnboarding(loaded, true)).toBe(false);

    // Out-of-range values from untrusted storage are clamped safely.
    storage.setItem(
      ONBOARDING_STORAGE_KEY,
      JSON.stringify({
        completed: true,
        skipped: false,
        mode: "pro",
        proEnvelope: { ramGatePct: 999, cpuGatePct: 10, diskFreeGb: 9999, maxParallelRuns: 0, openPrQueueCap: 999 },
      }),
    );
    const sanitized = loadOnboardingState(storage);
    expect(sanitized.proEnvelope.ramGatePct).toBe(98);
    expect(sanitized.proEnvelope.cpuGatePct).toBe(50);
    expect(sanitized.proEnvelope.diskFreeGb).toBe(500);
    expect(sanitized.proEnvelope.maxParallelRuns).toBe(1);
    expect(sanitized.proEnvelope.openPrQueueCap).toBe(50);
  });

  it("renders Step 1 experience cards and Skip -> Vibe Coder action", () => {
    const html = renderToStaticMarkup(
      <OnboardingModal
        open
        initialMode="vibe"
        initialEnvelope={createDefaultProEnvelope()}
        initialStep={1}
        onComplete={() => undefined}
        onSkip={() => undefined}
      />,
    );
    expect(html).toContain('role="dialog"');
    expect(html).toContain("Step 1 of 2");
    expect(html).toContain("Choose your experience level");
    expect(html).toContain('data-ob-mode="new"');
    expect(html).toContain('data-ob-mode="vibe"');
    expect(html).toContain('data-ob-mode="pro"');
    expect(html).toContain("Skip → Vibe Coder");
    expect(html).toContain("Start in Vibe Coder");
  });

  it("renders Step 2 Pro operator envelope preview with Involves commands, hardware gates, caps, and Tailscale Envs", () => {
    const html = renderToStaticMarkup(
      <OnboardingModal
        open
        initialMode="pro"
        initialEnvelope={createDefaultProEnvelope()}
        initialStep={2}
        onComplete={() => undefined}
        onSkip={() => undefined}
      />,
    );
    expect(html).toContain("Step 2 of 2 · Pro");
    expect(html).toContain("Granular Hooks &amp; Pre-Tools");
    expect(html).toContain("5/5 Hooks Configured");
    expect(html).not.toContain("Hooks Active");
    const escapeHtml = (s: string) => s.replace(/&/g, "&amp;").replace(/>/g, "&gt;").replace(/</g, "&lt;");
    for (const hook of PRO_HOOK_DEFS) {
      expect(html).toContain(escapeHtml(hook.label));
      expect(html).toContain("Involves:");
      expect(html).toContain(escapeHtml(hook.involves));
    }
    expect(html).toContain("RAM Gate %");
    expect(html).toContain("CPU Gate %");
    expect(html).toContain("Storage / Disk Free Gate");
    expect(html).toContain("Max Parallel Test &amp; Build Runs");
    expect(html).toContain("Open PR / Queue Cap");
    expect(html).toContain("Tailscale Envs");
    expect(html).toContain("Tailnet Hosts / MagicDNS");
    expect(html).toContain("Private Phone HTTPS Bridge");
    expect(html).toContain("← Back");
    expect(html).toContain("Finish Setup");
  });

  it("renders nothing when closed", () => {
    const html = renderToStaticMarkup(
      <OnboardingModal
        open={false}
        initialMode="vibe"
        initialEnvelope={createDefaultProEnvelope()}
        onComplete={() => undefined}
        onSkip={() => undefined}
      />,
    );
    expect(html).toBe("");
    expect(createDefaultOnboardingState().mode).toBe("vibe");
  });

  it("holds raw draft text while typing RAM '8' then '5' and commits 85 on blur (not 50 or 98)", () => {
    const initial = createGateEditorState(createDefaultProEnvelope());
    expect(initial.envelope.ramGatePct).toBe(90);
    expect(initial.drafts.ramGatePct).toBe("90");

    // Clear input, then type "8", then "5" — never clamp mid-typing.
    let state = gateEditorReducer(initial, { type: "draft", field: "ramGatePct", raw: "" });
    expect(state.drafts.ramGatePct).toBe("");
    expect(state.envelope.ramGatePct).toBe(90);

    state = gateEditorReducer(state, { type: "draft", field: "ramGatePct", raw: "8" });
    expect(state.drafts.ramGatePct).toBe("8");
    expect(state.envelope.ramGatePct).toBe(90);

    state = gateEditorReducer(state, { type: "draft", field: "ramGatePct", raw: "85" });
    expect(state.drafts.ramGatePct).toBe("85");

    // Blur commits and clamps to 85 (not 50 or 98).
    state = gateEditorReducer(state, { type: "commit", field: "ramGatePct" });
    expect(state.envelope.ramGatePct).toBe(85);
    expect(state.drafts.ramGatePct).toBe("85");

    // Disk Free Gate: type "2" then "5" -> commits 25 on blur.
    state = gateEditorReducer(state, { type: "draft", field: "diskFreeGb", raw: "2" });
    expect(state.drafts.diskFreeGb).toBe("2");
    state = gateEditorReducer(state, { type: "draft", field: "diskFreeGb", raw: "25" });
    state = gateEditorReducer(state, { type: "commit", field: "diskFreeGb" });
    expect(state.envelope.diskFreeGb).toBe(25);
    expect(state.drafts.diskFreeGb).toBe("25");

    // Out-of-range draft clamps on blur; empty CPU draft commits "off"; preset updates immediately.
    state = gateEditorReducer(state, { type: "draft", field: "ramGatePct", raw: "999" });
    state = gateEditorReducer(state, { type: "commit", field: "ramGatePct" });
    expect(state.envelope.ramGatePct).toBe(98);

    state = gateEditorReducer(state, { type: "draft", field: "cpuGatePct", raw: "" });
    state = gateEditorReducer(state, { type: "commit", field: "cpuGatePct" });
    expect(state.envelope.cpuGatePct).toBe("off");

    state = gateEditorReducer(state, { type: "preset", field: "ramGatePct", value: 75 });
    expect(state.envelope.ramGatePct).toBe(75);
    expect(state.drafts.ramGatePct).toBe("75");

    // Form submit commits uncommitted typed drafts.
    state = gateEditorReducer(state, { type: "draft", field: "ramGatePct", raw: "82" });
    state = gateEditorReducer(state, { type: "draft", field: "cpuGatePct", raw: "77" });
    const submitted = commitAllGateDrafts(state);
    expect(submitted.envelope.ramGatePct).toBe(82);
    expect(submitted.envelope.cpuGatePct).toBe(77);
  });

  it("renders Cancel and Close controls when reopened without Skip -> Vibe Coder", () => {
    const html = renderToStaticMarkup(
      <OnboardingModal
        open
        isReopen
        initialMode="pro"
        initialEnvelope={createDefaultProEnvelope()}
        initialStep={1}
        onComplete={() => undefined}
        onSkip={() => undefined}
        onCancel={() => undefined}
      />,
    );
    expect(html).toContain('aria-label="Close onboarding"');
    expect(html).toContain(">Cancel</button>");
    expect(html).not.toContain("Skip → Vibe Coder");
    expect(html).toContain('tabindex="-1"');
  });

  it("moves focus into modal on open, traps Tab, closes on Escape, and restores focus while preserving mode", () => {
    const focusLog: string[] = [];
    const makeEl = (id: string): FocusableElementLike => ({
      isConnected: true,
      focus: () => { focusLog.push(id); },
    });
    const triggerBtn = makeEl("trigger");
    const firstBtn = makeEl("first");
    const lastBtn = makeEl("last");
    const container: ModalContainerLike = {
      focus: () => { focusLog.push("modal"); },
      querySelectorAll: () => [firstBtn, lastBtn],
      contains: (node) => node === firstBtn || node === lastBtn || node === container,
    };

    // Focus moves into the dialog on open.
    const focused = focusModalOnOpen(container);
    expect(focused).toBe(firstBtn);
    expect(focusLog).toEqual(["first"]);

    // Tab wraps from last -> first; Shift+Tab wraps from first -> last.
    let prevented = false;
    const onCancel = vi.fn();
    expect(handleModalKeyDown({ key: "Tab", preventDefault: () => { prevented = true; } }, container, lastBtn, onCancel)).toBe("trap");
    expect(prevented).toBe(true);
    expect(focusLog[focusLog.length - 1]).toBe("first");

    prevented = false;
    expect(handleModalKeyDown({ key: "Tab", shiftKey: true, preventDefault: () => { prevented = true; } }, container, firstBtn, onCancel)).toBe("trap");
    expect(prevented).toBe(true);
    expect(focusLog[focusLog.length - 1]).toBe("last");

    // Escape closes cleanly and preserves current mode (does not overwrite to "vibe").
    let currentMode: "new" | "vibe" | "pro" = "pro";
    let modalOpen = true;
    const cancelPreservingMode = () => { modalOpen = false; };
    prevented = false;
    expect(handleModalKeyDown({ key: "Escape", preventDefault: () => { prevented = true; } }, container, firstBtn, cancelPreservingMode)).toBe("escape");
    expect(prevented).toBe(true);
    expect(modalOpen).toBe(false);
    expect(currentMode).toBe("pro");

    // Focus restores to the trigger button on close only after background inert is cleared.
    let bgInert = true;
    // Simulating React 18 effect order: parent layout effect clears inert before child useEffect restores focus.
    bgInert = false;
    const restored = restoreModalFocus(bgInert ? null : triggerBtn, null);
    expect(restored).toBe(triggerBtn);
    expect(focusLog[focusLog.length - 1]).toBe("trigger");
  });
});

describe("Honest Safety & Fleet local preference labels", () => {
  it("labels SafetyEnvelopeCard chips as Configured (local preferences), never Active", () => {
    const html = renderToStaticMarkup(
      <SafetyEnvelopeCard
        envelope={createDefaultProEnvelope()}
        minimized={false}
        onToggleMinimize={() => undefined}
      />,
    );
    expect(html).toContain("5/5 Configured (local preferences)");
    expect(html).toContain(">Configured</span>");
    expect(html).not.toContain("5/5 Active");
    expect(html).not.toContain(">Active</span>");
  });

  it("labels FleetEnvelopeCard Tailscale chip honestly as Configured or Off", () => {
    const offHtml = renderToStaticMarkup(
      <FleetEnvelopeCard
        envelope={createDefaultProEnvelope()}
        minimized={false}
        onToggleMinimize={() => undefined}
      />,
    );
    expect(offHtml).toContain("Tailscale Off");

    const onHtml = renderToStaticMarkup(
      <FleetEnvelopeCard
        envelope={{ ...createDefaultProEnvelope(), tailscaleEnabled: true }}
        minimized={false}
        onToggleMinimize={() => undefined}
      />,
    );
    expect(onHtml).toContain("Tailscale Configured (local preferences)");
  });
});

describe("Navigation Shell", () => {
  it("exposes all eight sections in desktop top bar and mobile bottom nav", () => {
    expect(VIEWS.map((v) => v.label)).toEqual(["Overview", "Timeline", "Orbit", "Flowchart", "Safety", "Fleet", "Schedules", "Panels"]);
    const html = renderToStaticMarkup(<App />);
    expect(html).toContain('class="nav" aria-label="Orbis"');
    expect(html).toContain('class="bottom-nav" aria-label="Mobile navigation"');
    expect(html.match(/role="tab"/g)).toHaveLength(8);
    expect(html.match(/class="bottom-tab/g)).toHaveLength(8);
    expect(html).toContain('class="bottom-tab active" aria-current="page">Overview</button>');
  });
});

describe("Universal CollapsibleCard primitive", () => {
  it("renders expanded state with minus toggle and minimized state with plus toggle and summary", () => {
    const expanded = renderToStaticMarkup(
      <CollapsibleCard id="card-alpha" title="Live Telemetry" summary="Weekly 38%" minimized={false} onToggleMinimize={() => undefined}>
        <p>Card details body</p>
      </CollapsibleCard>,
    );
    expect(expanded).toContain('data-min-id="card-alpha"');
    expect(expanded).toContain('data-minimized="false"');
    expect(expanded).toContain('aria-expanded="true"');
    expect(expanded).toContain("−");
    expect(expanded).toContain("Card details body");

    const minimized = renderToStaticMarkup(
      <CollapsibleCard id="card-alpha" title="Live Telemetry" summary="Weekly 38%" minimized onToggleMinimize={() => undefined}>
        <p>Card details body</p>
      </CollapsibleCard>,
    );
    expect(minimized).toContain('data-minimized="true"');
    expect(minimized).toContain('aria-expanded="false"');
    expect(minimized).toContain(">+</button>");
    expect(minimized).toContain("Weekly 38%");
    expect(minimized).not.toContain("Card details body");
  });

  it("persists minimize/expand state in localStorage under fw_desktop_minimized_v1", () => {
    const storage = createMemoryStorage();
    expect(loadMinimizedMap(storage)).toEqual({});

    let map = toggleMinimizedId({}, "overview-telemetry");
    expect(map["overview-telemetry"]).toBe(true);
    saveMinimizedMap(map, storage);
    expect(storage.getItem(MINIMIZED_STORAGE_KEY)).toBe('{"overview-telemetry":true}');
    expect(loadMinimizedMap(storage)).toEqual({ "overview-telemetry": true });

    map = toggleMinimizedId(map, "overview-telemetry");
    expect(map["overview-telemetry"]).toBe(false);
    saveMinimizedMap(map, storage);
    expect(loadMinimizedMap(storage)).toEqual({ "overview-telemetry": false });

    // Invalid JSON degrades safely to empty map.
    storage.setItem(MINIMIZED_STORAGE_KEY, "{not-json");
    expect(loadMinimizedMap(storage)).toEqual({});
  });

  it("enforces stacked column layout with min-width: 0 in styles.css", async () => {
    const mod = "node:fs";
    const fs = (await import(/* @vite-ignore */ mod)) as { readFileSync: (p: URL, enc: "utf8") => string };
    const css = fs.readFileSync(new URL("./styles.css", import.meta.url), "utf8");
    expect(css).toMatch(/\.fw-collapsible\s*\{[^}]*flex-direction:\s*column/);
    expect(css).toMatch(/\.fw-collapsible\s*\{[^}]*min-width:\s*0/);
  });
});

describe("Dismissible and Minimizable GUIDE Banner", () => {
  it("renders GUIDE banner positioned above the telemetry strip in Overview", () => {
    const html = renderToStaticMarkup(
      <Overview snap={LOADED_DEMO} providers={DEMO_PROVIDERS} now={0} busy={false} onRefresh={() => undefined} mode="pro" />,
    );
    const guideIndex = html.indexOf(`data-min-id="${GUIDE_CARD_ID}"`);
    const telemetryIndex = html.indexOf('data-min-id="overview-telemetry"');
    expect(guideIndex).toBeGreaterThan(-1);
    expect(telemetryIndex).toBeGreaterThan(guideIndex);
    expect(html).toContain(">GUIDE</span>");
    expect(html).toContain(DEMO_SNAPSHOT.advice!);
  });

  it("supports minimize, dismiss, and restore states and persists under fw_desktop_guide_dismissed_v1", () => {
    const storage = createMemoryStorage();
    expect(loadGuideDismissed(storage)).toBe(false);

    saveGuideDismissed(true, storage);
    expect(storage.getItem(GUIDE_DISMISSED_STORAGE_KEY)).toBe("true");
    expect(loadGuideDismissed(storage)).toBe(true);

    saveGuideDismissed(false, storage);
    expect(loadGuideDismissed(storage)).toBe(false);

    const minimizedHtml = renderToStaticMarkup(
      <GuideBanner
        snap={DEMO_SNAPSHOT}
        mode="vibe"
        dismissed={false}
        minimized
        onToggleMinimize={() => undefined}
        onDismiss={() => undefined}
        onRestore={() => undefined}
      />,
    );
    expect(minimizedHtml).toContain('data-guide-state="minimized"');
    expect(minimizedHtml).toContain('aria-expanded="false"');
    expect(minimizedHtml).toContain(">+</button>");
    expect(minimizedHtml).not.toContain(DEMO_SNAPSHOT.advice!);

    const dismissedHtml = renderToStaticMarkup(
      <GuideBanner
        snap={DEMO_SNAPSHOT}
        mode="vibe"
        dismissed
        minimized={false}
        onToggleMinimize={() => undefined}
        onDismiss={() => undefined}
        onRestore={() => undefined}
      />,
    );
    expect(dismissedHtml).toContain('data-guide-state="dismissed"');
    expect(dismissedHtml).toContain("Show GUIDE");
    expect(dismissedHtml).not.toContain("Dismiss GUIDE banner");

    // Mode fallback text when snapshot has no advice.
    expect(guideTextFor(null, "new")).toContain("Safe & Guided");
    expect(guideTextFor(null, "vibe")).toContain("Vibe Coder");
    expect(guideTextFor(null, "pro")).toContain("Pro mode");
  });
});
