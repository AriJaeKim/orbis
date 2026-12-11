// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: () => false,
  invoke: vi.fn(),
}));

import { App } from "../../App";
import {
  DEFAULT_MAX_INJECT_BYTES,
  DEFAULT_STAGE_TIMEOUT_MS,
  DYNAMIC_RAG_STORAGE_KEY,
  DynamicRagSettingsCard,
  MAX_INJECT_BYTES_LIMIT,
  MIN_INJECT_BYTES,
  RAG_ENGINE_CATALOG,
  createDefaultDynamicRagConfig,
  formatDynamicRagSummary,
  loadDynamicRagConfig,
  reduceDynamicRagConfig,
  sanitizeDynamicRagConfig,
  saveDynamicRagConfig,
  validateCustomSourceDraft,
  validateProjectOverrideDraft,
  type StorageLike,
} from "./index";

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

afterEach(() => {
  cleanup();
});

describe("Dynamic RAG model (Auto + Mix-and-Match + Custom Sources + Project Overrides)", () => {
  it("exposes all 8 composable RAG engines and defaults to Auto mode", () => {
    const cfg = createDefaultDynamicRagConfig();
    expect(cfg.mode).toBe("auto");
    expect(cfg.maxInjectBytes).toBe(DEFAULT_MAX_INJECT_BYTES);
    expect(cfg.stageTimeoutMs).toBe(DEFAULT_STAGE_TIMEOUT_MS);
    expect(RAG_ENGINE_CATALOG.map((e) => e.label)).toEqual([
      "Symbol/AST",
      "Docs/Specs",
      "Thread History",
      "Git Diff/PR",
      "Test Receipts",
      "Hybrid Embeddings",
      "Federated Peer",
      "Custom Sources",
    ]);
    expect(formatDynamicRagSummary(cfg)).toBe("Auto (task-aware)");
  });

  it("switches Auto -> Mix-and-Match when toggling an engine and restores previous mode from Off switch", () => {
    let state = createDefaultDynamicRagConfig();
    state = reduceDynamicRagConfig(state, { type: "toggle_engine", engineId: "git_diff_pr" });
    expect(state.mode).toBe("mix");
    expect(state.engines.git_diff_pr).toBe(true);
    expect(formatDynamicRagSummary(state)).toBe("Mix-and-Match · 4/8 engines");

    state = reduceDynamicRagConfig(state, { type: "toggle_enabled" });
    expect(state.mode).toBe("off");
    expect(formatDynamicRagSummary(state)).toBe("Off");

    state = reduceDynamicRagConfig(state, { type: "toggle_enabled" });
    expect(state.mode).toBe("mix");
  });

  it("validates, creates, edits, toggles, deletes, and persists custom sources", () => {
    expect(validateCustomSourceDraft({ name: "", kind: "folder", target: "docs" }).ok).toBe(false);
    expect(validateCustomSourceDraft({ name: "Bad", kind: "folder", target: "javascript:alert(1)" }).ok).toBe(false);
    expect(validateCustomSourceDraft({ name: "BadEP", kind: "endpoint", target: "ftp://127.0.0.1:9999" }).ok).toBe(false);
    expect(validateCustomSourceDraft({ name: "Local RAG", kind: "endpoint", target: "http://127.0.0.1:8787/rag" }).ok).toBe(true);

    let state = createDefaultDynamicRagConfig();
    state = reduceDynamicRagConfig(state, {
      type: "add_custom_source",
      draft: { name: "ADRs", kind: "folder", target: "docs/adr" },
    });
    expect(state.customSources).toHaveLength(1);
    expect(state.engines.custom_sources).toBe(true);
    const id = state.customSources[0].id;

    state = reduceDynamicRagConfig(state, {
      type: "update_custom_source",
      id,
      draft: { name: "Architecture ADRs", kind: "sqlite", target: "indexes/adrs.sqlite3" },
    });
    expect(state.customSources[0]).toMatchObject({
      name: "Architecture ADRs",
      kind: "sqlite",
      target: "indexes/adrs.sqlite3",
      enabled: true,
    });

    state = reduceDynamicRagConfig(state, { type: "toggle_custom_source", id });
    expect(state.customSources[0].enabled).toBe(false);

    const storage = createMemoryStorage();
    expect(saveDynamicRagConfig(state, storage)).toBe(true);
    expect(storage.getItem(DYNAMIC_RAG_STORAGE_KEY)).toBeTruthy();
    const reloaded = loadDynamicRagConfig(storage);
    expect(reloaded.customSources).toEqual(state.customSources);

    state = reduceDynamicRagConfig(state, { type: "delete_custom_source", id });
    expect(state.customSources).toHaveLength(0);
  });

  it("supports editable per-project overrides including Off and Mix-and-Match engine selection", () => {
    let state = createDefaultDynamicRagConfig();
    state = reduceDynamicRagConfig(state, {
      type: "add_project_override",
      draft: { projectName: "private-vault", mode: "off" },
    });
    expect(state.projectOverrides).toHaveLength(1);
    expect(
      validateProjectOverrideDraft({ projectName: "PRIVATE-VAULT", mode: "auto" }, state.projectOverrides).ok,
    ).toBe(false);

    const projId = state.projectOverrides[0].id;
    state = reduceDynamicRagConfig(state, {
      type: "update_project_override",
      id: projId,
      projectName: "api-service",
      mode: "mix",
    });
    state = reduceDynamicRagConfig(state, {
      type: "toggle_project_engine",
      id: projId,
      engineId: "test_receipts",
    });
    expect(state.projectOverrides[0].projectName).toBe("api-service");
    expect(state.projectOverrides[0].mode).toBe("mix");
    expect(state.projectOverrides[0].engines.test_receipts).toBe(true);
    expect(formatDynamicRagSummary(state)).toContain("1 project override");

    state = reduceDynamicRagConfig(state, { type: "delete_project_override", id: projId });
    expect(state.projectOverrides).toHaveLength(0);
  });

  it("sanitizes untrusted storage payloads and clamps numeric budgets safely", () => {
    const sanitized = sanitizeDynamicRagConfig({
      mode: "invalid",
      maxInjectBytes: 999_999,
      stageTimeoutMs: -50,
      customSources: [
        { name: "Safe", kind: "folder", target: "docs" },
        { name: "Unsafe", kind: "endpoint", target: "javascript:void(0)" },
      ],
    });
    expect(sanitized.mode).toBe("auto");
    expect(sanitized.maxInjectBytes).toBe(MAX_INJECT_BYTES_LIMIT);
    expect(sanitized.stageTimeoutMs).toBeGreaterThanOrEqual(250);
    expect(sanitized.customSources).toHaveLength(1);
    expect(sanitizeDynamicRagConfig({ maxInjectBytes: 10 }).maxInjectBytes).toBe(MIN_INJECT_BYTES);
  });
});

describe("DynamicRagSettingsCard interactive UI & shell wiring", () => {
  it("supports interactive engine checkboxes, Off switch, custom source creation/edit, and project override CRUD", () => {
    const storage = createMemoryStorage();
    render(<DynamicRagSettingsCard storage={storage} />);

    // All 8 engine checkboxes are present.
    for (const engine of RAG_ENGINE_CATALOG) {
      expect(screen.getByLabelText(engine.label)).toBeTruthy();
    }

    // Toggling Hybrid Embeddings switches from Auto to Mix-and-Match.
    const hybridCheckbox = screen.getByLabelText("Hybrid Embeddings") as HTMLInputElement;
    expect(hybridCheckbox.checked).toBe(false);
    fireEvent.click(hybridCheckbox);
    expect(hybridCheckbox.checked).toBe(true);
    expect(screen.getByTestId("dynamic-rag-card").getAttribute("data-rag-mode")).toBe("mix");

    // Add a custom source and then edit it.
    fireEvent.change(screen.getByLabelText("Custom source name"), { target: { value: "Team Specs" } });
    fireEvent.change(screen.getByLabelText("Custom source path or endpoint"), { target: { value: "docs/specs" } });
    fireEvent.click(screen.getByRole("button", { name: "Add Source" }));
    expect(screen.getByText("Team Specs")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Edit custom source Team Specs" }));
    fireEvent.change(screen.getByLabelText("Custom source name"), { target: { value: "Core Specs" } });
    fireEvent.click(screen.getByRole("button", { name: "Save Source" }));
    expect(screen.getByText("Core Specs")).toBeTruthy();

    // Add a per-project override set to Off for a private project.
    fireEvent.change(screen.getByLabelText("Project name for RAG override"), { target: { value: "private-notes" } });
    fireEvent.change(screen.getByLabelText("Project RAG override mode"), { target: { value: "off" } });
    fireEvent.click(screen.getByRole("button", { name: "Add Override" }));
    expect(screen.getByText("private-notes")).toBeTruthy();

    // Global Off switch disables RAG and toggling back restores Mix-and-Match.
    const offSwitch = screen.getByTestId("dynamic-rag-enabled-switch");
    expect(offSwitch.getAttribute("aria-checked")).toBe("true");
    fireEvent.click(offSwitch);
    expect(offSwitch.getAttribute("aria-checked")).toBe("false");
    expect(screen.getByTestId("dynamic-rag-card").getAttribute("data-rag-mode")).toBe("off");
    fireEvent.click(offSwitch);
    expect(screen.getByTestId("dynamic-rag-card").getAttribute("data-rag-mode")).toBe("mix");
  });

  it("mounts Dynamic RAG Mode and Theme Studio cards inside the Fleet (updates) tab", () => {
    const { container } = render(<App initialView="updates" />);
    const html = container.innerHTML;
    expect(html).toContain("Dynamic RAG Mode");
    expect(html).toContain("Symbol/AST");
    expect(html).toContain("Federated Peer");
    expect(html).toContain("Custom Sources");
    expect(html).toContain("Theme Studio &amp; Appearance");
  });
});
