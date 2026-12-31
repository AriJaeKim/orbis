import { describe, expect, it } from "vitest";
import {
  buildProviderConnectPanelModel,
  CONNECT_PROVIDER_IDS,
  createDefaultProviderConfigs,
  createInitialPanelState,
  isSecretLikeEnvInput,
  loadProviderConnectConfigs,
  normalizeConnectStatus,
  PROVIDER_CONNECT_STORAGE_KEY,
  providerConnectPanelReducer,
  saveProviderConnectConfigs,
  validateProviderConfig,
  type StorageLike,
} from "./providerConnectPanelModel";

const checkedAt = "2026-12-07T00:00:00.000Z";
const nowMs = Date.parse(checkedAt);

function createMemoryStorage(): StorageLike & { store: Map<string, string> } {
  const store = new Map<string, string>();
  return {
    store,
    getItem: (k: string) => store.get(k) ?? null,
    setItem: (k: string, v: string) => {
      store.set(k, v);
    },
    removeItem: (k: string) => {
      store.delete(k);
    },
  };
}

// Built with concatenation so no credential-looking literal appears verbatim in source.
const RAW_ENV_SECRETS = [
  "sk-" + "a1B2c3D4e5F6g7H8i9J0",
  "sk-ant-" + "api03-abcdefghijklmnopqrstuvwxyz",
  "sk-proj-" + "abcdefghijklmnop",
  "sk-" + "ab",
  "Bearer " + "abc.def.ghi",
  "bearer " + "secret-token-123",
  "Authorization: Bearer " + "xyz987",
  "AIza" + "SyA1234567890abcdefghij",
  "ghp_" + "abcdefghijklmnopqrstuvwxyz0123",
  "eyJ" + "hbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0",
  "OPENAI_API_KEY=" + "secret-value",
];

describe("normalizeConnectStatus (fail-closed Unknown)", () => {
  it.each(["connected", "needs_sign_in", "offline"] as const)(
    "accepts fresh valid status %s",
    (status) => {
      expect(normalizeConnectStatus({ status, checkedAt }, { nowMs })).toBe(status);
    },
  );

  it("fails closed to unknown when observation or clock is missing, stale, or malformed", () => {
    expect(normalizeConnectStatus(undefined, { nowMs })).toBe("unknown");
    expect(normalizeConnectStatus({ status: "connected", checkedAt })).toBe("unknown");
    expect(normalizeConnectStatus({ status: "connected", checkedAt }, { nowMs: Number.NaN })).toBe("unknown");
    expect(normalizeConnectStatus({ status: "connected", checkedAt }, { nowMs: nowMs + 5 * 60_000 + 1 })).toBe("unknown");
    expect(normalizeConnectStatus({ status: "connected", checkedAt }, { nowMs: nowMs - 30_001 })).toBe("unknown");
  });

  it.each([
    "Connected",
    "connected ",
    "con\u200bnected",
    "ready",
    "ok",
    "unknown",
    "",
    123 as unknown as string,
  ])("fails closed to unknown for unrecognized or polluted status %j", (status) => {
    expect(normalizeConnectStatus({ status, checkedAt }, { nowMs })).toBe("unknown");
  });
});

describe("secret-free env-var-only validation", () => {
  it("flags raw sk- keys, Bearer tokens, and secret assignments", () => {
    for (const secret of RAW_ENV_SECRETS) {
      expect(isSecretLikeEnvInput(secret), secret.slice(0, 10)).toBe(true);
    }
  });

  it("accepts valid uppercase environment variable names", () => {
    for (const name of ["OPENAI_API_KEY", "ANTHROPIC_API_KEY", "GEMINI_API_KEY", "CUSTOM_GATEWAY_TOKEN_1"]) {
      expect(isSecretLikeEnvInput(name), name).toBe(false);
    }
  });

  it("rejects raw secrets in providerConnectPanelReducer before storing in state", () => {
    const initial = createInitialPanelState(createDefaultProviderConfigs());
    for (const secret of RAW_ENV_SECRETS) {
      const next = providerConnectPanelReducer(initial, {
        type: "set_text_field",
        id: "custom_byok",
        field: "apiKeyEnv",
        value: secret,
      });
      expect(next.configs.custom_byok.apiKeyEnv).toBe("");
      expect(next.secretRejections.custom_byok).toContain("Raw secret rejected");
      expect(JSON.stringify(next)).not.toContain(secret);
    }
  });

  it("validates env var names, loopback/https gateway URLs, and models", () => {
    const defaults = createDefaultProviderConfigs();

    // Valid custom BYOK with env var name and HTTPS URL
    const validCustom = {
      ...defaults.custom_byok,
      enabled: true,
      authMethod: "api_key_env" as const,
      apiKeyEnv: "OPENROUTER_API_KEY",
      baseUrl: "https://openrouter.ai/api/v1",
      defaultModel: "openrouter/auto",
    };
    expect(validateProviderConfig(validCustom)).toEqual([]);

    // Malformed lowercase env var name rejected
    const badEnv = validateProviderConfig({ ...validCustom, apiKeyEnv: "openrouter_api_key" });
    expect(badEnv.map((e) => e.code)).toContain("invalid_env_var_name");

    // Non-loopback http:// rejected, loopback http:// allowed
    const badHttp = validateProviderConfig({ ...validCustom, baseUrl: "http://openrouter.ai/api/v1" });
    expect(badHttp.map((e) => e.code)).toContain("invalid_base_url");
    expect(validateProviderConfig(defaults.bonsai)).toEqual([]);
    expect(validateProviderConfig(defaults.ollama)).toEqual([]);

    // Credentials in URL rejected
    const credUrl = validateProviderConfig({ ...validCustom, baseUrl: "https://user:pass@openrouter.ai/api/v1" });
    expect(credUrl.map((e) => e.code)).toContain("raw_secret_rejected");
  });
});

describe("persistence secret hardening", () => {
  it("rejects credential-bearing URLs in state and never persists them", () => {
    const initial = createInitialPanelState(createDefaultProviderConfigs());
    const url = "https://user:" + "hunter2@gateway.example.com/v1";
    const next = providerConnectPanelReducer(initial, {
      type: "set_text_field",
      id: "custom_byok",
      field: "baseUrl",
      value: url,
    });
    expect(next.configs.custom_byok.baseUrl).toBe("");
    expect(JSON.stringify(next)).not.toContain("hunter2");
    const storage = createMemoryStorage();
    const configs = createDefaultProviderConfigs();
    configs.custom_byok = { ...configs.custom_byok, baseUrl: url };
    saveProviderConnectConfigs(configs, storage);
    expect(storage.store.get(PROVIDER_CONNECT_STORAGE_KEY) ?? "").not.toContain("hunter2");
  });

  it("stores empty string for a non-env-shaped key such as 32-char hex", () => {
    const hex = "0123456789abcdef0123456789abcdef";
    const initial = createInitialPanelState(createDefaultProviderConfigs());
    const next = providerConnectPanelReducer(initial, {
      type: "set_text_field",
      id: "custom_byok",
      field: "apiKeyEnv",
      value: hex,
    });
    expect(next.configs.custom_byok.apiKeyEnv).toBe("");
    const storage = createMemoryStorage();
    const configs = createDefaultProviderConfigs();
    configs.custom_byok = { ...configs.custom_byok, apiKeyEnv: hex };
    saveProviderConnectConfigs(configs, storage);
    expect(storage.store.get(PROVIDER_CONNECT_STORAGE_KEY) ?? "").not.toContain(hex);
  });

  it.each([
    "https://gateway.example.com/v1?token=abc123",
    "https://gateway.example.com/v1#access_token=abc123",
    "http://127.0.0.1:11434/v1?key=abc123",
    "https://0.0.0.0/v1",
    "http://0.0.0.0:8080/v1",
    "https://[::]/v1",
    "http://gateway.example.com/v1",
  ])("never persists unsafe base URL %s", (url) => {
    const storage = createMemoryStorage();
    const configs = createDefaultProviderConfigs();
    configs.custom_byok = { ...configs.custom_byok, baseUrl: url };
    saveProviderConnectConfigs(configs, storage);
    expect(storage.store.get(PROVIDER_CONNECT_STORAGE_KEY) ?? "").not.toContain(url);
    expect(loadProviderConnectConfigs(storage).custom_byok.baseUrl).toBe("");
    expect(validateProviderConfig(configs.custom_byok).some((e) => e.field === "baseUrl")).toBe(true);
  });

  it("still persists safe https gateway and http loopback URLs", () => {
    const storage = createMemoryStorage();
    const configs = createDefaultProviderConfigs();
    configs.custom_byok = { ...configs.custom_byok, baseUrl: "https://gateway.example.com/v1" };
    configs.ollama = { ...configs.ollama, baseUrl: "http://127.0.0.1:11434/v1" };
    saveProviderConnectConfigs(configs, storage);
    const loaded = loadProviderConnectConfigs(storage);
    expect(loaded.custom_byok.baseUrl).toBe("https://gateway.example.com/v1");
    expect(loaded.ollama.baseUrl).toBe("http://127.0.0.1:11434/v1");
  });

  it.each([
    "ABCDEF0123456789ABCDEF0123456789",
    "A1B2C3D4E5F6A7B8C9D0E1F2A3B4C5D6",
    "FEDCBA9876543210FEDCBA9876543210",
    "abcdef0123456789abcdef0123456789abcdef01",
  ])("rejects and never persists hex secret env input %s", (hex) => {
    expect(isSecretLikeEnvInput(hex)).toBe(true);
    const initial = createInitialPanelState(createDefaultProviderConfigs());
    const next = providerConnectPanelReducer(initial, {
      type: "set_text_field",
      id: "custom_byok",
      field: "apiKeyEnv",
      value: hex,
    });
    expect(next.configs.custom_byok.apiKeyEnv).toBe("");
    const storage = createMemoryStorage();
    const configs = createDefaultProviderConfigs();
    configs.custom_byok = { ...configs.custom_byok, apiKeyEnv: hex };
    saveProviderConnectConfigs(configs, storage);
    expect(storage.store.get(PROVIDER_CONNECT_STORAGE_KEY) ?? "").not.toContain(hex);
    expect(loadProviderConnectConfigs(storage).custom_byok.apiKeyEnv).toBe("");
  });

  it("records which field raised a rejection and clears it on a clean edit", () => {
    const initial = createInitialPanelState(createDefaultProviderConfigs());
    const rejected = providerConnectPanelReducer(initial, {
      type: "set_text_field",
      id: "custom_byok",
      field: "baseUrl",
      value: "https://user:" + "hunter2@gateway.example.com/v1",
    });
    expect(rejected.secretRejectionFields.custom_byok).toBe("baseUrl");
    const cleared = providerConnectPanelReducer(rejected, {
      type: "set_text_field",
      id: "custom_byok",
      field: "baseUrl",
      value: "https://gateway.example.com/v1",
    });
    expect(cleared.secretRejectionFields.custom_byok).toBeUndefined();
    const dismissed = providerConnectPanelReducer(rejected, { type: "dismiss_secret_rejection", id: "custom_byok" });
    expect(dismissed.secretRejectionFields.custom_byok).toBeUndefined();
  });

  it("does not persist non-loopback URLs for local providers", () => {
    const storage = createMemoryStorage();
    const configs = createDefaultProviderConfigs();
    configs.ollama = { ...configs.ollama, baseUrl: "https://remote.example.com/v1" };
    saveProviderConnectConfigs(configs, storage);
    expect(loadProviderConnectConfigs(storage).ollama.baseUrl).toBe("");
    expect(validateProviderConfig(configs.ollama).some((e) => e.field === "baseUrl")).toBe(true);
  });
});

describe("providerConnectPanelModel & persistence", () => {
  it("builds all 7 providers with Gemini opt-in OFF by default and Local ports configured", () => {
    const configs = createDefaultProviderConfigs();
    const rows = buildProviderConnectPanelModel(configs, {}, { nowMs, platform: "windows" });

    expect(rows.map((r) => r.id)).toEqual([...CONNECT_PROVIDER_IDS]);
    expect(configs.codex_api).toMatchObject({
      enabled: false, authMethod: "api_key_env", apiKeyEnv: "CODEX_API_KEY",
    });
    expect(configs.codex.authMethod).toBe("cli_oauth");
    expect(rows.find((r) => r.id === "gemini")?.config.enabled).toBe(false);
    expect(rows.find((r) => r.id === "gemini")?.optIn).toBe(true);
    expect(rows.find((r) => r.id === "bonsai")?.config.baseUrl).toBe("http://127.0.0.1:8089/v1");
    expect(rows.find((r) => r.id === "ollama")?.config.baseUrl).toBe("http://127.0.0.1:11434/v1");
    expect(rows.every((r) => r.status === "unknown")).toBe(true);
    expect(rows.every((r) => r.terminal === "PowerShell")).toBe(true);
  });

  it("clamps maxParallelStreams and updates reasoning effort and pacing override", () => {
    let state = createInitialPanelState(createDefaultProviderConfigs());
    state = providerConnectPanelReducer(state, {
      type: "set_max_parallel_streams",
      id: "claude",
      maxParallelStreams: 99,
    });
    expect(state.configs.claude.maxParallelStreams).toBe(64);

    state = providerConnectPanelReducer(state, {
      type: "set_max_parallel_streams",
      id: "claude",
      maxParallelStreams: 0,
    });
    expect(state.configs.claude.maxParallelStreams).toBe(1);

    state = providerConnectPanelReducer(state, {
      type: "set_reasoning_effort",
      id: "codex",
      reasoningEffort: "xhigh",
    });
    expect(state.configs.codex.reasoningEffort).toBe("xhigh");

    state = providerConnectPanelReducer(state, {
      type: "set_pacing_override",
      id: "codex",
      pacingOverride: "burn",
    });
    expect(state.configs.codex.pacingOverride).toBe("burn");
  });

  it("keeps a legacy cap across reloads and unrelated saves until edited", () => {
    const storage = createMemoryStorage();
    storage.setItem(PROVIDER_CONNECT_STORAGE_KEY, JSON.stringify({
      schemaVersion: 1, providers: { codex: { maxParallelStreams: 65 } },
    }));
    const state = createInitialPanelState(loadProviderConnectConfigs(storage));
    expect(state.configs.codex.maxParallelStreams).toBe(65);
    const changed = providerConnectPanelReducer(state, {
      type: "set_pacing_override", id: "codex", pacingOverride: "hold",
    });
    expect(saveProviderConnectConfigs(changed.configs, storage)).toBe(true);
    expect(loadProviderConnectConfigs(storage).codex.maxParallelStreams).toBe(65);
    const edited = providerConnectPanelReducer(changed, {
      type: "set_max_parallel_streams", id: "codex", maxParallelStreams: 32,
    });
    expect(edited.configs.codex.maxParallelStreams).toBe(32);
  });

  it("persists non-secret configs and scrubs tampered secrets on load", () => {
    const storage = createMemoryStorage();
    let state = createInitialPanelState(createDefaultProviderConfigs());
    state = providerConnectPanelReducer(state, {
      type: "set_text_field",
      id: "custom_byok",
      field: "apiKeyEnv",
      value: "MY_GATEWAY_KEY",
    });
    state = providerConnectPanelReducer(state, {
      type: "set_pacing_override",
      id: "claude",
      pacingOverride: "hold",
    });

    expect(saveProviderConnectConfigs(state.configs, storage)).toBe(true);
    const loaded = loadProviderConnectConfigs(storage);
    expect(loaded.custom_byok.apiKeyEnv).toBe("MY_GATEWAY_KEY");
    expect(loaded.claude.pacingOverride).toBe("hold");

    // Simulate tampered localStorage containing a raw sk- secret
    const leaked = "sk-" + "1234567890abcdef1234";
    storage.setItem(
      PROVIDER_CONNECT_STORAGE_KEY,
      JSON.stringify({
        schemaVersion: 1,
        providers: {
          custom_byok: { apiKeyEnv: leaked, baseUrl: "https://example.com/" + leaked },
        },
      }),
    );
    const scrubbed = loadProviderConnectConfigs(storage);
    expect(scrubbed.custom_byok.apiKeyEnv).toBe("");
    expect(scrubbed.custom_byok.baseUrl).toBe("");
  });
});
