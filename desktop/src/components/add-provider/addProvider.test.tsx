// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  AddProviderModal,
  CAPABILITY_PROBE_SCHEMA_VERSION,
  DEFAULT_CLOUD_CUSTOM_SLOTS,
  DEFAULT_LOCAL_COLAB_SLOTS,
  MAX_CAPABILITY_PROBE_BYTES,
  MAX_CONCURRENT_SLOTS,
  MIN_CONCURRENT_SLOTS,
  REDACTED_SECRET_PLACEHOLDER,
  buildCapabilityProbeTemplate,
  buildDiscoveryPrompt,
  buildSavedProviderPayload,
  buildSetupScript,
  createInitialAddProviderDraft,
  defaultSlotsForCategory,
  isEnvVarRef,
  parseAndValidateCapabilityJson,
  validateAddProviderDraft,
  type ProviderCapabilityReport,
} from "./index";
import { slugifyProviderId } from "./addProviderModel";
import { App } from "../../App";

afterEach(() => {
  cleanup();
  window.localStorage.clear();
});

function makeValidReport(overrides?: Partial<ProviderCapabilityReport>): ProviderCapabilityReport {
  return {
    schema_version: CAPABILITY_PROBE_SCHEMA_VERSION,
    provider: {
      provider_id: "colab-qwen",
      display_name: "Colab Qwen Warm",
      tier: "colab",
      auth_kind: "none",
      billing_tier: "cu",
    },
    models: [
      {
        model_id: "qwen3.5-27b",
        aliases: ["qwen-default"],
        family: "qwen3.5",
        context_window_tokens: 131_072,
        max_output_tokens: 8_192,
        supports_system_prompt: true,
      },
    ],
    reasoning: {
      supports_thinking: true,
      effort_levels: ["low", "medium", "high"],
      default_thinking_enabled: false,
      thinking_budget_tokens: 4096,
    },
    tooling: {
      supports_tools: true,
      supports_parallel_tools: false,
      supports_mcp: true,
      supports_json_schema: true,
      supports_streaming_sse: true,
    },
    multimodal: {
      vision: false,
      audio_in: false,
      audio_out: false,
      video: false,
      pdf: false,
      max_attachment_bytes: null,
    },
    concurrency: {
      max_concurrent_tasks: 1,
      supports_queueing: false,
      rate_limit_headers: [],
    },
    health: {
      health_endpoint: "http://127.0.0.1:8080/health",
      typical_ttft_ms: 450,
      probe_timeout_ms: 10_000,
    },
    ...overrides,
  };
}

describe("addProviderModel", () => {
  it("defaults local and colab categories to 1 concurrent slot and cloud/custom to 4", () => {
    expect(defaultSlotsForCategory("local")).toBe(DEFAULT_LOCAL_COLAB_SLOTS);
    expect(defaultSlotsForCategory("colab")).toBe(DEFAULT_LOCAL_COLAB_SLOTS);
    expect(defaultSlotsForCategory("cloud")).toBe(DEFAULT_CLOUD_CUSTOM_SLOTS);
    expect(defaultSlotsForCategory("custom")).toBe(DEFAULT_CLOUD_CUSTOM_SLOTS);
  });

  it("slugifies dots out of provider names and rejects dotted provider_id to match Rust is_provider_id", () => {
    expect(slugifyProviderId("Qwen 3.5")).toBe("qwen-3-5");
    expect(slugifyProviderId("llama.cpp")).toBe("llama-cpp");
    expect(slugifyProviderId("vLLM 0.8.2")).toBe("vllm-0-8-2");

    const dotted = makeValidReport({
      provider: { ...makeValidReport().provider, provider_id: "llama.cpp" },
    });
    const rejected = parseAndValidateCapabilityJson(JSON.stringify(dotted));
    expect(rejected.ok).toBe(false);

    const hyphenated = makeValidReport({
      provider: { ...makeValidReport().provider, provider_id: "llama-cpp" },
    });
    expect(parseAndValidateCapabilityJson(JSON.stringify(hyphenated)).ok).toBe(true);
  });

  it("builds a v1 ProviderCapabilityProbeTemplate matching fw-core schema", () => {
    const draft = {
      ...createInitialAddProviderDraft("local"),
      name: "Local Ollama",
      defaultModel: "qwen3:8b",
    };
    const template = buildCapabilityProbeTemplate(draft);
    expect(template.schema_version).toBe(CAPABILITY_PROBE_SCHEMA_VERSION);
    expect(template.max_response_bytes).toBe(MAX_CAPABILITY_PROBE_BYTES);
    expect(template.response_template.provider.provider_id).toBe("local-ollama");
    expect(template.response_template.provider.tier).toBe("local");
    expect(template.response_template.concurrency.max_concurrent_tasks).toBe(1);

    const prompt = buildDiscoveryPrompt(draft);
    expect(prompt).toContain("ProviderCapabilityProbeTemplate (v1)");
    expect(prompt).toContain('"schema_version": 1');
  });

  it("redacts raw secrets in setup scripts while keeping env var references", () => {
    const withEnv = {
      ...createInitialAddProviderDraft("cloud"),
      name: "OpenRouter",
      apiKeyOrEnv: "OPENROUTER_API_KEY",
    };
    const envScript = buildSetupScript(withEnv);
    expect(envScript).toContain("OPENROUTER_API_KEY");
    expect(envScript).not.toContain(REDACTED_SECRET_PLACEHOLDER);

    const fakeRawKey = ["sk", "proj", "testvalue1234567890abcdef"].join("-");
    const withRawKey = {
      ...createInitialAddProviderDraft("cloud"),
      name: "OpenRouter",
      apiKeyOrEnv: fakeRawKey,
    };
    const redactedScript = buildSetupScript(withRawKey);
    expect(redactedScript).not.toContain(fakeRawKey);
    expect(redactedScript).toContain(REDACTED_SECRET_PLACEHOLDER);
  });

  it("treats 20-char uppercase AWS keys (AKIA/ASIA) as raw secrets, never env var refs", () => {
    const fakeAwsKey = ["AKIA", "0123456789", "ABCDEF"].join("");
    expect(isEnvVarRef(fakeAwsKey)).toBe(false);
    expect(isEnvVarRef(`$${fakeAwsKey}`)).toBe(false);

    const draft = {
      ...createInitialAddProviderDraft("cloud"),
      name: "AWS Bedrock",
      apiKeyOrEnv: fakeAwsKey,
    };
    const script = buildSetupScript(draft);
    expect(script).not.toContain(fakeAwsKey);
    expect(script).toContain(REDACTED_SECRET_PLACEHOLDER);

    const payload = buildSavedProviderPayload(draft, null);
    expect(payload.hasMaskedApiKey).toBe(true);
    expect(payload.apiKeyEnvRef).toBeNull();
  });

  it("redacts URL userinfo and raw secrets and POSIX single-quotes CLI values in setup scripts", () => {
    const fakeToken = ["sk", "proj", "injectedsecret1234567890"].join("-");
    const draft = {
      ...createInitialAddProviderDraft("custom"),
      name: `O'Brien "Evil" $(whoami) \`id\` \\ \nrm -rf /`,
      baseUrl: "https://admin:hunter2@api.example.com/v1",
      defaultModel: fakeToken,
      healthEndpoint: "https://user:pass@api.example.com/health",
    };
    const script = buildSetupScript(draft);
    expect(script).not.toContain("admin:hunter2");
    expect(script).not.toContain("user:pass");
    expect(script).not.toContain(fakeToken);
    expect(script).toContain(REDACTED_SECRET_PLACEHOLDER);
    // Single-quote escaping preserves literal metacharacters safely inside POSIX single quotes
    expect(script).toContain(`--name 'O'\\''Brien "Evil" $(whoami) \`id\` \\ \nrm -rf /'`);
    expect(script).toContain(`--base-url 'https://${REDACTED_SECRET_PLACEHOLDER}@api.example.com/v1'`);
    expect(script).toContain(`--default-model '${REDACTED_SECRET_PLACEHOLDER}'`);
    expect(script).toContain(`--health-endpoint 'https://${REDACTED_SECRET_PLACEHOLDER}@api.example.com/health'`);
    // First line comment must not contain a raw newline that breaks out of comment syntax
    const firstLine = script.split("\n")[0];
    expect(firstLine.startsWith("# Fleet Watch Provider Setup")).toBe(true);
    expect(firstLine).not.toContain("\n");
  });

  it("parses valid v1 capability JSON and auto-fills Advanced fields", () => {
    const report = makeValidReport();
    const result = parseAndValidateCapabilityJson(JSON.stringify(report));
    expect(result.ok).toBe(true);
    if (!result.ok) return;
    expect(result.autoFill.name).toBe("Colab Qwen Warm");
    expect(result.autoFill.category).toBe("colab");
    expect(result.autoFill.defaultModel).toBe("qwen3.5-27b");
    expect(result.autoFill.maxConcurrentSlots).toBe(1);
    expect(result.autoFill.healthEndpoint).toBe("http://127.0.0.1:8080/health");
    expect(result.autoFill.baseUrl).toBe("http://127.0.0.1:8080");
  });

  it("rejects raw secrets, forbidden secret keys, and URL userinfo in capability JSON", () => {
    const withSecretValue = makeValidReport();
    withSecretValue.provider.billing_tier = ["sk", "ant", "api03", "secretvalue1234567890"].join("-");
    const res1 = parseAndValidateCapabilityJson(JSON.stringify(withSecretValue));
    expect(res1.ok).toBe(false);
    if (!res1.ok) expect(res1.code).toBe("secret_detected");

    const withForbiddenKey = { ...makeValidReport(), api_key: "placeholder" };
    const res2 = parseAndValidateCapabilityJson(JSON.stringify(withForbiddenKey));
    expect(res2.ok).toBe(false);
    if (!res2.ok) expect(res2.code).toBe("secret_detected");

    const withUserinfo = makeValidReport();
    withUserinfo.health.health_endpoint = "https://user:pass@example.com/health";
    const res3 = parseAndValidateCapabilityJson(JSON.stringify(withUserinfo));
    expect(res3.ok).toBe(false);
    if (!res3.ok) expect(res3.code).toBe("secret_detected");
  });

  it("rejects unknown fields and unsupported schema versions", () => {
    const withUnknown = { ...makeValidReport(), extra_field: true };
    const resUnknown = parseAndValidateCapabilityJson(JSON.stringify(withUnknown));
    expect(resUnknown.ok).toBe(false);
    if (!resUnknown.ok) expect(resUnknown.code).toBe("invalid_schema");

    const wrongVersion = makeValidReport({ schema_version: 2 });
    const resVer = parseAndValidateCapabilityJson(JSON.stringify(wrongVersion));
    expect(resVer.ok).toBe(false);
    if (!resVer.ok) expect(resVer.code).toBe("unsupported_version");
  });

  it("enforces fw-core capability schema parity (headers, slugs, family, aliases, bounds, strict booleans, invariants)", () => {
    // Forbidden secret header name in concurrency.rate_limit_headers
    const forbiddenHeader = makeValidReport();
    forbiddenHeader.concurrency.rate_limit_headers = ["Authorization"];
    const resForbiddenHeader = parseAndValidateCapabilityJson(JSON.stringify(forbiddenHeader));
    expect(resForbiddenHeader.ok).toBe(false);
    if (!resForbiddenHeader.ok) expect(resForbiddenHeader.code).toBe("secret_detected");

    // Case-insensitive duplicate rate-limit headers
    const dupHeader = makeValidReport();
    dupHeader.concurrency.rate_limit_headers = ["X-RateLimit-Remaining", "x-ratelimit-remaining"];
    const resDupHeader = parseAndValidateCapabilityJson(JSON.stringify(dupHeader));
    expect(resDupHeader.ok).toBe(false);
    if (!resDupHeader.ok) expect(resDupHeader.code).toBe("bounds_violation");

    // Non-slug and duplicate reasoning.effort_levels
    const badSlug = makeValidReport();
    badSlug.reasoning.effort_levels = ["High"];
    expect(parseAndValidateCapabilityJson(JSON.stringify(badSlug)).ok).toBe(false);

    const dupSlug = makeValidReport();
    dupSlug.reasoning.effort_levels = ["low", "low"];
    expect(parseAndValidateCapabilityJson(JSON.stringify(dupSlug)).ok).toBe(false);

    // Invalid model family, duplicate aliases, max_output_tokens > context_window_tokens
    const badFamily = makeValidReport();
    badFamily.models[0].family = "bad\x07family";
    expect(parseAndValidateCapabilityJson(JSON.stringify(badFamily)).ok).toBe(false);

    const dupAlias = makeValidReport();
    dupAlias.models[0].aliases = ["alias-1", "alias-1"];
    expect(parseAndValidateCapabilityJson(JSON.stringify(dupAlias)).ok).toBe(false);

    const badOutputBound = makeValidReport();
    badOutputBound.models[0].context_window_tokens = 4096;
    badOutputBound.models[0].max_output_tokens = 8192;
    expect(parseAndValidateCapabilityJson(JSON.stringify(badOutputBound)).ok).toBe(false);

    // Strict typeof === "boolean" for tooling.* and multimodal.*
    const badToolBool = makeValidReport() as unknown as Record<string, unknown>;
    (badToolBool.tooling as Record<string, unknown>).supports_tools = "true";
    const resToolBool = parseAndValidateCapabilityJson(JSON.stringify(badToolBool));
    expect(resToolBool.ok).toBe(false);
    if (!resToolBool.ok) expect(resToolBool.code).toBe("invalid_schema");

    const badMultiBool = makeValidReport() as unknown as Record<string, unknown>;
    (badMultiBool.multimodal as Record<string, unknown>).vision = 1;
    const resMultiBool = parseAndValidateCapabilityJson(JSON.stringify(badMultiBool));
    expect(resMultiBool.ok).toBe(false);
    if (!resMultiBool.ok) expect(resMultiBool.code).toBe("invalid_schema");

    // Dependent invariants: supports_parallel_tools => supports_tools
    const badParallel = makeValidReport();
    badParallel.tooling.supports_tools = false;
    badParallel.tooling.supports_parallel_tools = true;
    expect(parseAndValidateCapabilityJson(JSON.stringify(badParallel)).ok).toBe(false);

    // Dependent invariants: reasoning fields require supports_thinking=true
    const badThinking = makeValidReport();
    badThinking.reasoning = {
      supports_thinking: false,
      effort_levels: ["low"],
      default_thinking_enabled: false,
      thinking_budget_tokens: null,
    };
    expect(parseAndValidateCapabilityJson(JSON.stringify(badThinking)).ok).toBe(false);

    // >= 1 bounds for thinking_budget_tokens, max_attachment_bytes, typical_ttft_ms
    const zeroBudget = makeValidReport();
    zeroBudget.reasoning.thinking_budget_tokens = 0;
    expect(parseAndValidateCapabilityJson(JSON.stringify(zeroBudget)).ok).toBe(false);

    const zeroAttach = makeValidReport();
    zeroAttach.multimodal.max_attachment_bytes = 0;
    expect(parseAndValidateCapabilityJson(JSON.stringify(zeroAttach)).ok).toBe(false);

    const zeroTtft = makeValidReport();
    zeroTtft.health.typical_ttft_ms = 0;
    expect(parseAndValidateCapabilityJson(JSON.stringify(zeroTtft)).ok).toBe(false);

    // validateBaseUrlField rejects raw secrets in URL entries
    const secretUrl = validateAddProviderDraft({
      ...createInitialAddProviderDraft("cloud"),
      name: "Test",
      baseUrl: `https://api.example.com/${["sk", "proj", "urlsecret1234567890"].join("-")}`,
    });
    expect(secretUrl.baseUrl).toMatch(/raw secret/i);
  });

  it("validates http/https Base URLs and maxConcurrentSlots bounds (1..=32)", () => {
    const badUrl = validateAddProviderDraft({
      ...createInitialAddProviderDraft("cloud"),
      name: "Test",
      baseUrl: "ftp://example.com/v1",
    });
    expect(badUrl.baseUrl).toMatch(/http:\/\/ or https:\/\//);

    const credUrl = validateAddProviderDraft({
      ...createInitialAddProviderDraft("cloud"),
      name: "Test",
      baseUrl: "https://admin:secret@example.com/v1",
    });
    expect(credUrl.baseUrl).toMatch(/credentials/i);

    const lowSlots = validateAddProviderDraft({
      ...createInitialAddProviderDraft("cloud"),
      name: "Test",
      maxConcurrentSlots: MIN_CONCURRENT_SLOTS - 1,
    });
    expect(lowSlots.maxConcurrentSlots).toBeDefined();

    const highSlots = validateAddProviderDraft({
      ...createInitialAddProviderDraft("cloud"),
      name: "Test",
      maxConcurrentSlots: MAX_CONCURRENT_SLOTS + 1,
    });
    expect(highSlots.maxConcurrentSlots).toBeDefined();

    const valid = validateAddProviderDraft({
      ...createInitialAddProviderDraft("cloud"),
      name: "Valid Cloud",
      baseUrl: "https://api.example.com/v1, http://127.0.0.1:11434",
      maxConcurrentSlots: MAX_CONCURRENT_SLOTS,
    });
    expect(Object.keys(valid)).toHaveLength(0);
  });
});

describe("AddProviderModal", () => {
  it("supports Basic/Advanced tabs, copies discovery prompt/script, and auto-fills from capability JSON", async () => {
    const copied: string[] = [];
    const copyMock = vi.fn(async (text: string) => {
      copied.push(text);
    });
    const onSave = vi.fn();
    const onClose = vi.fn();

    render(
      <AddProviderModal
        open={true}
        onClose={onClose}
        onSave={onSave}
        copyText={copyMock}
      />,
    );

    // Basic tab controls
    const nameInput = screen.getByLabelText("Provider Name") as HTMLInputElement;
    fireEvent.change(nameInput, { target: { value: "My Local Node" } });

    const categorySelect = screen.getByLabelText("Category") as HTMLSelectElement;
    fireEvent.change(categorySelect, { target: { value: "local" } });

    fireEvent.click(screen.getByRole("button", { name: "Copy Discovery Prompt" }));
    await waitFor(() => expect(copyMock).toHaveBeenCalledTimes(1));
    expect(copied[0]).toContain("ProviderCapabilityProbeTemplate (v1)");

    fireEvent.click(screen.getByRole("button", { name: "Copy Setup Script" }));
    await waitFor(() => expect(copyMock).toHaveBeenCalledTimes(2));
    expect(copied[1]).toContain("--category 'local'");
    expect(copied[1]).toContain("--max-slots 1");

    // Paste valid Capability JSON and apply
    const capTextarea = screen.getByLabelText(/Paste Capability JSON/i);
    fireEvent.change(capTextarea, { target: { value: JSON.stringify(makeValidReport()) } });
    fireEvent.click(screen.getByRole("button", { name: "Apply Capability JSON" }));
    expect(screen.getByRole("status").textContent).toContain("Advanced fields updated");

    // Switch to Advanced tab and verify auto-filled fields + password-masked key input
    fireEvent.click(screen.getByRole("tab", { name: "Advanced" }));
    expect((screen.getByLabelText("Host(s) / Base URL") as HTMLInputElement).value).toBe("http://127.0.0.1:8080");
    expect((screen.getByLabelText("Default Model") as HTMLInputElement).value).toBe("qwen3.5-27b");
    expect((screen.getByLabelText(/Max Concurrent Slots/i) as HTMLInputElement).value).toBe("1");
    expect((screen.getByLabelText("Health Endpoint") as HTMLInputElement).value).toBe("http://127.0.0.1:8080/health");

    const apiKeyInput = screen.getByLabelText(/API Key or Env Var/i) as HTMLInputElement;
    expect(apiKeyInput.type).toBe("password");
    fireEvent.change(apiKeyInput, { target: { value: "COLAB_WARM_KEY" } });

    fireEvent.click(screen.getByRole("button", { name: "Save Provider" }));
    expect(onSave).toHaveBeenCalledTimes(1);
    expect(onSave.mock.calls[0][0]).toMatchObject({
      providerId: "colab-qwen",
      name: "Colab Qwen Warm",
      category: "colab",
      hosts: ["http://127.0.0.1:8080"],
      apiKeyEnvRef: "COLAB_WARM_KEY",
      hasMaskedApiKey: false,
      defaultModel: "qwen3.5-27b",
      maxConcurrentSlots: 1,
    });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("rejects capability JSON containing raw secrets with a visible alert", () => {
    render(<AddProviderModal open={true} onClose={vi.fn()} copyText={vi.fn()} />);
    const badReport = makeValidReport();
    badReport.provider.billing_tier = ["sk", "proj", "leakedtoken1234567890"].join("-");
    fireEvent.change(screen.getByLabelText(/Paste Capability JSON/i), {
      target: { value: JSON.stringify(badReport) },
    });
    fireEvent.click(screen.getByRole("button", { name: "Apply Capability JSON" }));
    expect(screen.getByRole("alert").textContent).toMatch(/Secret or credential material rejected/i);
  });

  it("resets modal state when closed and clears parsedReport when imported fields are manually edited", () => {
    const onSave = vi.fn();
    const onClose = vi.fn();
    const { rerender } = render(
      <AddProviderModal open={true} onClose={onClose} onSave={onSave} copyText={vi.fn()} />,
    );

    // Apply capability JSON then manually edit Provider Name -> parsedReport should clear
    fireEvent.change(screen.getByLabelText(/Paste Capability JSON/i), {
      target: { value: JSON.stringify(makeValidReport()) },
    });
    fireEvent.click(screen.getByRole("button", { name: "Apply Capability JSON" }));
    fireEvent.change(screen.getByLabelText("Provider Name"), {
      target: { value: "Renamed Provider" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Save Provider" }));
    expect(onSave).toHaveBeenCalledTimes(1);
    expect(onSave.mock.calls[0][0].capabilityReport).toBeNull();
    expect(onSave.mock.calls[0][0].providerId).toBe("renamed-provider");

    // Transition open -> false -> true and verify draft + notices are reset
    rerender(<AddProviderModal open={false} onClose={onClose} onSave={onSave} copyText={vi.fn()} />);
    rerender(<AddProviderModal open={true} onClose={onClose} onSave={onSave} copyText={vi.fn()} />);
    expect((screen.getByLabelText("Provider Name") as HTMLInputElement).value).toBe("");
    expect((screen.getByLabelText(/Paste Capability JSON/i) as HTMLTextAreaElement).value).toBe("");
    expect(screen.queryByRole("status")).toBeNull();
  });

  it("in App shell, marks background inert, blocks Ctrl+K stacking, and shows confirmation notice on save", () => {
    window.localStorage.setItem(
      "fw_desktop_onboarding_v1",
      JSON.stringify({ completed: true, skipped: false, mode: "vibe" }),
    );
    render(<App initialView="providers" />);

    fireEvent.click(screen.getByRole("button", { name: "+ Add Provider" }));
    expect(screen.getByTestId("add-provider-modal")).toBeTruthy();

    const shellMain = document.querySelector(".shell-main") as (HTMLDivElement & { inert?: boolean }) | null;
    expect(shellMain?.inert).toBe(true);

    // Ctrl+K must not stack CommandPalette while AddProviderModal is open
    fireEvent.keyDown(window, { key: "k", ctrlKey: true });
    expect(screen.queryByRole("dialog", { name: /Command palette/i })).toBeNull();

    // Save a provider with a raw secret and confirm notice is shown without leaking the secret
    const fakeKey = ["sk", "proj", "appnotice1234567890abcd"].join("-");
    fireEvent.change(screen.getByLabelText("Provider Name"), { target: { value: "Local Test Node" } });
    fireEvent.click(screen.getByRole("tab", { name: "Advanced" }));
    fireEvent.change(screen.getByLabelText(/API Key or Env Var/i), { target: { value: fakeKey } });
    fireEvent.click(screen.getByRole("button", { name: "Save Provider" }));

    const notice = screen.getByTestId("saved-provider-notice");
    expect(notice.textContent).toContain('Saved provider "Local Test Node"');
    expect(notice.textContent).toContain("masked key");
    expect(notice.textContent).not.toContain(fakeKey);
    expect(shellMain?.inert).toBe(false);
  });
});
