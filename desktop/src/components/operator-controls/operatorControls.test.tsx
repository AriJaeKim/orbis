import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it } from "vitest";

import {
  ALL_PRO_SAFETY_ITEMS,
  PRO_SAFETY_HOOKS,
  PRO_SAFETY_RULES,
  PRO_SAFETY_STORAGE_KEY,
  defaultProSafetyConfig,
  formatInvolvesLine,
  loadProSafetyConfig,
  reduceProSafetyConfig,
  saveProSafetyConfig,
} from "./proSafetyState";
import {
  AUTO_CLEAR_POLICIES,
  AUTO_COMPACT_PRESETS,
  CONTEXT_CFG_STORAGE_KEY,
  CONTEXT_WINDOW_PRESETS,
  DEFAULT_CONTEXT_WINDOW_CONFIG,
  computeContextImpact,
  loadContextWindowConfig,
  reduceContextWindowConfig,
  saveContextWindowConfig,
} from "./contextWindowState";
import { ContextWindowPanel, ContextWindowPanelView } from "./ContextWindowPanel";
import {
  DEFAULT_HARDWARE_GATES_CONFIG,
  HARDWARE_GATES_STORAGE_KEY,
  PARALLEL_RUNS_SUBTITLE,
  isValidMagicDnsHost,
  loadHardwareGatesConfig,
  reduceHardwareGatesConfig,
  saveHardwareGatesConfig,
} from "./hardwareGatesState";
import {
  HardwareResourceGatesPanel,
  HardwareResourceGatesPanelView,
} from "./HardwareResourceGatesPanel";
import { ProSafetyHooksPanel, ProSafetyHooksPanelView } from "./ProSafetyHooksPanel";
import type { StorageLike } from "./storage";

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

const originalLocalStorage = Object.getOwnPropertyDescriptor(globalThis, "localStorage");

afterEach(() => {
  if (originalLocalStorage) {
    Object.defineProperty(globalThis, "localStorage", originalLocalStorage);
  } else {
    delete (globalThis as Record<string, unknown>).localStorage;
  }
});

describe("ContextWindowPanel", () => {
  it("labels stored auto-clear preferences as drafts until the effective host settings match", () => {
    const storage = createMemoryStorage();
    const draft = { ...DEFAULT_CONTEXT_WINDOW_CONFIG, autoClearEnabled: false };
    saveContextWindowConfig(draft, storage);

    const pending = renderToStaticMarkup(
      <ContextWindowPanel storage={storage} effectiveConfig={DEFAULT_CONTEXT_WINDOW_CONFIG} />,
    );
    expect(pending).toContain("Draft · Pending host confirmation");

    const confirmed = renderToStaticMarkup(<ContextWindowPanel storage={storage} effectiveConfig={draft} />);
    expect(confirmed).toContain("Host confirmed");
  });

  it("renders Auto-Compact presets, custom numeric input, Auto-Clear policies + handoff note, and Context Window presets + impact pill", () => {
    const html = renderToStaticMarkup(<ContextWindowPanel storage={createMemoryStorage()} />);

    // Auto-Compact
    expect(html).toContain("Auto-Compact");
    for (const pct of AUTO_COMPACT_PRESETS) {
      expect(html).toContain(`>${pct}%</button>`);
    }
    expect(html).toMatch(/type="number"[^>]*min="50"[^>]*max="95"/);

    // Auto-Clear
    expect(html).toContain("Auto-Clear");
    for (const policy of AUTO_CLEAR_POLICIES) {
      expect(html).toContain(policy.label);
    }
    expect(html).toContain("Handoff summaries are preserved before clearing");

    // Context Window Sizing
    expect(html).toContain("Context Window Sizing");
    for (const preset of CONTEXT_WINDOW_PRESETS) {
      expect(html).toContain(`>${preset.label}</button>`);
    }
    expect(html).toMatch(/type="number"[^>]*min="8"[^>]*max="2000"/);
    expect(html).toContain('data-testid="context-impact-pill"');
    expect(html).toContain("Adaptive cache-hit");
  });

  it("handles Auto-Compact toggle, threshold presets, and custom numeric clamping (50–95%)", () => {
    let state = { ...DEFAULT_CONTEXT_WINDOW_CONFIG };

    state = reduceContextWindowConfig(state, { type: "set_auto_compact_threshold", pct: 85 });
    expect(state.autoCompactThresholdPct).toBe(85);

    state = reduceContextWindowConfig(state, { type: "set_auto_compact_threshold", pct: "42" });
    expect(state.autoCompactThresholdPct).toBe(50);

    state = reduceContextWindowConfig(state, { type: "set_auto_compact_threshold", pct: "110" });
    expect(state.autoCompactThresholdPct).toBe(95);

    state = reduceContextWindowConfig(state, { type: "toggle_auto_compact" });
    expect(state.autoCompactEnabled).toBe(false);

    const html = renderToStaticMarkup(<ContextWindowPanelView config={state} dispatch={() => undefined} />);
    expect(html).toContain('aria-label="Toggle Auto-Compact"');
    expect(html).toContain('aria-checked="false"');
    expect(html).toContain('value="95"');
  });

  it("handles Auto-Clear toggle and policy selection across all four policies", () => {
    let state = { ...DEFAULT_CONTEXT_WINDOW_CONFIG };

    for (const policy of AUTO_CLEAR_POLICIES) {
      state = reduceContextWindowConfig(state, { type: "set_auto_clear_policy", policy: policy.id });
      expect(state.autoClearPolicy).toBe(policy.id);
    }

    state = reduceContextWindowConfig(state, { type: "set_auto_clear_policy", policy: "at_95_full" });
    const html = renderToStaticMarkup(<ContextWindowPanelView config={state} dispatch={() => undefined} />);
    expect(html).toContain("At 95% Full");
    expect(html).toContain("Handoff summaries are preserved before clearing");
  });

  it("handles Context Window presets, custom K-token input (8–2000), and dynamic impact pills", () => {
    let state = { ...DEFAULT_CONTEXT_WINDOW_CONFIG };
    expect(computeContextImpact(state).summary).toContain("Adaptive cache-hit");

    state = reduceContextWindowConfig(state, { type: "select_window_preset", presetId: "64" });
    expect(state.contextWindowMode).toBe("custom");
    expect(state.contextWindowK).toBe(64);
    expect(computeContextImpact(state).tone).toBe("ok");
    expect(computeContextImpact(state).summary).toContain("Lowest TTFT latency");

    state = reduceContextWindowConfig(state, { type: "set_window_custom_k", tokensK: "384" });
    expect(state.contextWindowK).toBe(384);
    expect(computeContextImpact(state).tone).toBe("info");

    state = reduceContextWindowConfig(state, { type: "select_window_preset", presetId: "1000" });
    expect(state.contextWindowK).toBe(1000);
    expect(computeContextImpact(state).tone).toBe("warn");

    // Clamping bounds
    expect(reduceContextWindowConfig(state, { type: "set_window_custom_k", tokensK: "2" }).contextWindowK).toBe(8);
    expect(reduceContextWindowConfig(state, { type: "set_window_custom_k", tokensK: "9999" }).contextWindowK).toBe(2000);

    const html = renderToStaticMarkup(<ContextWindowPanelView config={state} dispatch={() => undefined} />);
    expect(html).toContain("1M window");
    expect(html).toContain("Higher latency &amp; memory");
  });

  it("persists and reloads ContextWindowConfig via localStorage key fw_desktop_context_cfg_v1", () => {
    const mockStorage = createMemoryStorage();
    Object.defineProperty(globalThis, "localStorage", {
      value: mockStorage,
      configurable: true,
      writable: true,
    });

    const updated = {
      autoCompactEnabled: false,
      autoCompactThresholdPct: 72,
      autoClearEnabled: true,
      autoClearPolicy: "after_30m_idle" as const,
      contextWindowMode: "custom" as const,
      contextWindowK: 128,
    };
    expect(saveContextWindowConfig(updated)).toBe(true);
    expect(mockStorage.store.has(CONTEXT_CFG_STORAGE_KEY)).toBe(true);
    expect(CONTEXT_CFG_STORAGE_KEY).toBe("fw_desktop_context_cfg_v1");

    const loaded = loadContextWindowConfig();
    expect(loaded).toEqual(updated);

    // Corrupt JSON and out-of-range values fail safely
    mockStorage.setItem(CONTEXT_CFG_STORAGE_KEY, "{not-valid-json");
    expect(loadContextWindowConfig()).toEqual(DEFAULT_CONTEXT_WINDOW_CONFIG);

    mockStorage.setItem(
      CONTEXT_CFG_STORAGE_KEY,
      JSON.stringify({
        autoCompactThresholdPct: 999,
        autoClearPolicy: "invalid_policy",
        contextWindowMode: "custom",
        contextWindowK: -5,
      }),
    );
    const normalized = loadContextWindowConfig();
    expect(normalized.autoCompactThresholdPct).toBe(95);
    expect(normalized.autoClearPolicy).toBe("after_task_handoff");
    expect(normalized.contextWindowK).toBe(8);
  });
});

describe("ProSafetyHooksPanel", () => {
  it("renders every Pro hook and safety rule with an explicit monospace Involves: subline", () => {
    const html = renderToStaticMarkup(<ProSafetyHooksPanel storage={createMemoryStorage()} />);

    const expectedHooks = [
      "Pre-Tool Safety Guard",
      "Secret &amp; PII Redaction Hook",
      "Quota &amp; Pacing Gate Hook",
      "Turn-Tail Resource Meter Hook",
      "Context / Auto-Compact Guard",
    ];
    for (const name of expectedHooks) {
      expect(html).toContain(name);
    }

    expect(PRO_SAFETY_HOOKS.length).toBeGreaterThanOrEqual(5);
    expect(PRO_SAFETY_RULES.length).toBeGreaterThanOrEqual(4);

    for (const item of ALL_PRO_SAFETY_ITEMS) {
      expect(item.involves.length).toBeGreaterThan(0);
      expect(html).toContain(`data-testid="involves-${item.id}"`);
      expect(html).toContain(formatInvolvesLine(item.involves));
    }

    expect(html).not.toContain('data-testid="hooks-disabled-warning"');
  });

  it("shows bypass warnings only for a host-confirmed master disable", () => {
    let state = defaultProSafetyConfig();
    state = reduceProSafetyConfig(state, { type: "toggle_item", id: "quota_pacing_gate_hook" });
    expect(state.enabledById.quota_pacing_gate_hook).toBe(false);

    state = reduceProSafetyConfig(state, { type: "toggle_master_disable" });
    expect(state.masterDisableHooks).toBe(true);

    const storage = createMemoryStorage();
    saveProSafetyConfig(state, storage);
    const draft = renderToStaticMarkup(<ProSafetyHooksPanel storage={storage} />);
    expect(draft).toContain("Draft · Pending host confirmation");
    expect(draft).toContain("Host status unknown");
    expect(draft).not.toContain("Master setting off");
    expect(draft).not.toContain("The host saved the master disable setting");
    expect(draft).not.toContain("Hooks Active");
    expect(draft).not.toContain("Request host authorization");

    const authorize = () => {
      throw new Error("Rendering must not request authorization");
    };
    const withAuthorization = renderToStaticMarkup(
      <ProSafetyHooksPanel storage={storage} onAuthorizeSafetyChange={authorize} />,
    );
    expect(withAuthorization).toContain("Request host authorization");
    expect(withAuthorization).toContain("Draft · Pending host confirmation");

    const html = renderToStaticMarkup(
      <ProSafetyHooksPanelView config={state} effectiveConfig={state} dispatch={() => undefined} />,
    );
    expect(html).toContain("Host confirmed");
    expect(html).toContain('role="alert"');
    expect(html).toContain('data-testid="hooks-disabled-warning"');
    expect(html).toContain("Master setting off");
    expect(html).toContain("The host saved the master disable setting");

    // Re-arming preserves individual item states
    state = reduceProSafetyConfig(state, { type: "toggle_master_disable" });
    expect(state.masterDisableHooks).toBe(false);
    expect(state.enabledById.quota_pacing_gate_hook).toBe(false);
    expect(state.enabledById.pre_tool_safety_guard).toBe(true);
  });

  it("persists ProSafetyConfig cleanly in localStorage", () => {
    const storage = createMemoryStorage();
    let state = defaultProSafetyConfig();
    state = reduceProSafetyConfig(state, { type: "toggle_item", id: "secret_pii_redaction_hook" });
    state = reduceProSafetyConfig(state, { type: "toggle_master_disable", disabled: true });

    expect(saveProSafetyConfig(state, storage)).toBe(true);
    expect(storage.store.has(PRO_SAFETY_STORAGE_KEY)).toBe(true);
    expect(loadProSafetyConfig(storage)).toEqual(state);
  });
});

describe("HardwareResourceGatesPanel", () => {
  it("labels stored gate thresholds as drafts until the effective host settings match", () => {
    const storage = createMemoryStorage();
    const draft = {
      ...DEFAULT_HARDWARE_GATES_CONFIG,
      ramGatePct: 85,
      tailscaleHosts: [{ hostname: "build-box.tailnet.example", label: "Build box", online: true }],
    };
    saveHardwareGatesConfig(draft, storage);

    const local = renderToStaticMarkup(<HardwareResourceGatesPanel storage={storage} />);
    expect(local).toContain(">Unknown</span>");
    expect(local).not.toMatch(/>(Online|Offline)<\/span>/);

    const pending = renderToStaticMarkup(
      <HardwareResourceGatesPanel storage={storage} effectiveConfig={DEFAULT_HARDWARE_GATES_CONFIG} />,
    );
    expect(pending).toContain("Draft · Pending host confirmation");

    const confirmed = renderToStaticMarkup(
      <HardwareResourceGatesPanel storage={storage} effectiveConfig={draft} />,
    );
    expect(confirmed).toContain("Host confirmed");
  });

  it("renders RAM, CPU, Storage/Disk Free, Max Parallel Test & Build Runs (plain English), Open PR/Queue Cap, Core 2-col toggle, and Tailscale Envs", () => {
    const html = renderToStaticMarkup(<HardwareResourceGatesPanel storage={createMemoryStorage()} />);

    // Plain English enforcement
    expect(html).toContain("Max Parallel Test &amp; Build Runs");
    expect(html).toContain(PARALLEL_RUNS_SUBTITLE);
    expect(html).not.toContain("Max Heavy Local Jobs");

    // RAM Gate presets & numeric input
    expect(html).toContain("RAM Gate %");
    for (const label of ["75%", "85%", "90%", "95%"]) {
      expect(html).toContain(`>${label}</button>`);
    }
    expect(html).toMatch(/min="50"[^>]*max="98"/);

    // CPU Gate presets & numeric input
    expect(html).toContain("CPU Gate %");
    for (const label of ["70%", "80%", "90%", "Off"]) {
      expect(html).toContain(`>${label}</button>`);
    }
    expect(html).toMatch(/min="50"[^>]*max="100"/);

    // Storage / Disk Free Gate presets & numeric input
    expect(html).toContain("Storage / Disk Free Gate");
    for (const label of ["10 GB", "25 GB", "50 GB", "100 GB", "Auto"]) {
      expect(html).toContain(`>${label}</button>`);
    }
    expect(html).toMatch(/min="5"[^>]*max="500"/);

    // Max Parallel Test & Build Runs presets & numeric input
    expect(html).toMatch(/min="1"[^>]*max="16"/);

    // Open PR / Queue Cap presets & numeric input
    expect(html).toContain("Open PR / Queue Cap");
    for (const label of ["5", "10", "20", "Unlimited"]) {
      expect(html).toContain(`>${label}</button>`);
    }
    expect(html).toMatch(/min="1"[^>]*max="50"/);

    // Core 2-column grid toggle
    expect(html).toContain("Install / Connect Your Own Core");
    expect(html).toContain("Bundled Rust Core (fw-core)");
    expect(html).toContain("Custom Core");
    expect(html).toContain('class="op-core-grid"');

    // Tailscale Envs + MagicDNS hosts
    expect(html).toContain("Tailscale Envs");
    expect(html).toContain('aria-label="MagicDNS hosts"></ul>');
    expect(loadHardwareGatesConfig(createMemoryStorage()).tailscaleHosts).toEqual([]);
    const partialStorage = createMemoryStorage();
    partialStorage.setItem(HARDWARE_GATES_STORAGE_KEY, JSON.stringify({ tailscaleEnabled: true }));
    expect(loadHardwareGatesConfig(partialStorage).tailscaleHosts).toEqual([]);
  });

  it("removes only exact bundled host entries from legacy saved settings", () => {
    const storage = createMemoryStorage();
    const windows = { hostname: "workstation-win.tail9a21.ts.net", label: "Primary Windows Host", online: true };
    const mac = { hostname: "mac-studio-build.tail9a21.ts.net", label: "macOS Build Node", online: true };
    const linux = { hostname: "linux-ci-runner.tail9a21.ts.net", label: "Linux Gate Runner", online: false };
    const customHosts = [
      { hostname: "build-box.tailnet.example", label: "Build box", online: false },
      { ...windows, label: "My workstation" },
      { ...linux, online: true },
    ];
    storage.setItem(HARDWARE_GATES_STORAGE_KEY, JSON.stringify({
      tailscaleEnabled: true,
      tailscaleHosts: [windows, customHosts[0], mac, linux, ...customHosts.slice(1)],
    }));

    const migrated = loadHardwareGatesConfig(storage);
    expect(migrated.tailscaleEnabled).toBe(true);
    expect(migrated.tailscaleHosts).toEqual(customHosts);

    const updated = reduceHardwareGatesConfig(migrated, {
      type: "add_tailscale_host",
      hostname: mac.hostname,
      label: mac.label,
    });
    expect(saveHardwareGatesConfig(updated, storage)).toBe(true);
    expect(loadHardwareGatesConfig(storage).tailscaleHosts).toEqual([...customHosts, mac]);
  });

  it("updates Storage Gate, numeric inputs, Core mode, and Tailscale MagicDNS hosts with clamping and validation", () => {
    let state = { ...DEFAULT_HARDWARE_GATES_CONFIG, tailscaleHosts: [...DEFAULT_HARDWARE_GATES_CONFIG.tailscaleHosts] };

    // Storage Gate: Auto -> numeric -> clamped
    state = reduceHardwareGatesConfig(state, { type: "set_storage_gate_auto" });
    expect(state.storageGateMode).toBe("auto");

    state = reduceHardwareGatesConfig(state, { type: "set_storage_gate", gb: "75" });
    expect(state.storageGateMode).toBe("limit");
    expect(state.storageGateFreeGb).toBe(75);

    expect(reduceHardwareGatesConfig(state, { type: "set_storage_gate", gb: "1" }).storageGateFreeGb).toBe(5);
    expect(reduceHardwareGatesConfig(state, { type: "set_storage_gate", gb: "900" }).storageGateFreeGb).toBe(500);

    // RAM / CPU / Parallel Runs / PR Cap clamping
    state = reduceHardwareGatesConfig(state, { type: "set_ram_gate", pct: "105" });
    expect(state.ramGatePct).toBe(98);

    state = reduceHardwareGatesConfig(state, { type: "set_cpu_gate_off" });
    expect(state.cpuGateMode).toBe("off");
    state = reduceHardwareGatesConfig(state, { type: "set_cpu_gate", pct: "40" });
    expect(state.cpuGateMode).toBe("limit");
    expect(state.cpuGatePct).toBe(50);

    state = reduceHardwareGatesConfig(state, { type: "set_parallel_runs", count: "20" });
    expect(state.parallelRunsMax).toBe(16);

    state = reduceHardwareGatesConfig(state, { type: "set_pr_queue_cap_unlimited" });
    expect(state.prQueueCapMode).toBe("unlimited");
    state = reduceHardwareGatesConfig(state, { type: "set_pr_queue_cap", count: "60" });
    expect(state.prQueueCapMode).toBe("limit");
    expect(state.prQueueCapMax).toBe(50);

    // Custom Core mode reveals endpoint field
    state = reduceHardwareGatesConfig(state, { type: "set_core_mode", mode: "custom" });
    state = reduceHardwareGatesConfig(state, { type: "set_custom_core_endpoint", endpoint: "unix:///tmp/fw-core.sock" });
    const customHtml = renderToStaticMarkup(
      <HardwareResourceGatesPanelView config={state} dispatch={() => undefined} />,
    );
    expect(customHtml).toContain("Custom Core path or daemon URL");
    expect(customHtml).toContain("unix:///tmp/fw-core.sock");

    // Tailscale MagicDNS validation & add/remove
    const hostname = "gpu-node.tailnet.example";
    expect(isValidMagicDnsHost(hostname)).toBe(true);
    expect(isValidMagicDnsHost("not valid host")).toBe(false);

    state = reduceHardwareGatesConfig(state, { type: "toggle_tailscale", enabled: true });
    state = reduceHardwareGatesConfig(state, {
      type: "add_tailscale_host",
      hostname,
      label: "GPU Node",
    });
    expect(state.tailscaleHosts.map((host) => host.hostname)).toEqual([hostname]);
    expect(reduceHardwareGatesConfig(state, { type: "reset" }).tailscaleHosts).toEqual([]);

    const beforeInvalid = state.tailscaleHosts.length;
    state = reduceHardwareGatesConfig(state, { type: "add_tailscale_host", hostname: "bad host!!" });
    expect(state.tailscaleHosts.length).toBe(beforeInvalid);

    // Persistence round-trip
    const storage = createMemoryStorage();
    expect(saveHardwareGatesConfig(state, storage)).toBe(true);
    expect(storage.store.has(HARDWARE_GATES_STORAGE_KEY)).toBe(true);
    expect(loadHardwareGatesConfig(storage)).toEqual(state);

    state = reduceHardwareGatesConfig(state, { type: "remove_tailscale_host", hostname });
    expect(state.tailscaleHosts).toEqual([]);
  });
});

describe("operator-controls.css mobile & accessibility discipline", () => {
  it("enforces flex-direction: column, min-width: 0, 2-column minmax core toggle, and forced-colors support", async () => {
    const mod = "node:fs";
    const fs = (await import(/* @vite-ignore */ mod)) as {
      readFileSync: (path: URL, encoding: "utf8") => string;
    };
    const css = fs.readFileSync(new URL("./operator-controls.css", import.meta.url), "utf8");

    expect(css).toContain("flex-direction: column;");
    expect(css).toContain("min-width: 0;");
    expect(css).toContain("grid-template-columns: repeat(2, minmax(0, 1fr));");
    expect(css).toContain("@media (max-width: 430px)");
    expect(css).toContain("@media (forced-colors: active)");
  });
});
