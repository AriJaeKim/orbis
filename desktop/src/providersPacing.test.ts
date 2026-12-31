import { beforeEach, describe, expect, it, vi } from "vitest";
import type { LoadState } from "./App";
import type { MeterRow, NormalizedProviderV1, ProvidersPacingView } from "./types";

const tauriMocks = vi.hoisted(() => ({
  isTauri: vi.fn<() => boolean>(() => false),
  invoke: vi.fn<(cmd: string, args?: unknown) => Promise<unknown>>(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: tauriMocks.isTauri,
  invoke: tauriMocks.invoke,
}));

import { api, OFFLINE } from "./api";
import { paceModes } from "./components/provider-pacing/providerPacingModel";
import { DEMO_PROVIDERS_PACING, DEMO_REGISTRY } from "./demo";
import {
  PACING_HINT, PACING_LABEL, MODELS_SHOWN, NEAR_CAP_PTS, UNKNOWN_PROVIDER, applyPacingLocal, buildPacingView, capReadout, changePacing,
  configuredMode, keyRef, modelsText, monthlyReadout, usageFor,
} from "./providersPacing";
import { PACING_MODES, SCHEMA_MISMATCH, sanitizeRegistry, sanitizeView } from "./registry";

const SECRET = "sk-or-v1-" + "0123456789abcdefSECRETVALUE";

/// A deep, mutable copy of the demo view as Rust would send it over IPC.
function rawView(): Record<string, any> {
  return JSON.parse(JSON.stringify(DEMO_PROVIDERS_PACING));
}

function demoState(): LoadState<ProvidersPacingView> {
  return { data: DEMO_PROVIDERS_PACING, offline: OFFLINE.message, error: null, errorCode: null };
}

function liveState(): LoadState<ProvidersPacingView> {
  return { data: DEMO_PROVIDERS_PACING, offline: null, error: null, errorCode: null };
}

function provider(over: Partial<NormalizedProviderV1>): NormalizedProviderV1 {
  return { ...DEMO_REGISTRY.providers.openrouter, ...over };
}

beforeEach(() => {
  tauriMocks.isTauri.mockReset();
  tauriMocks.isTauri.mockReturnValue(false);
  tauriMocks.invoke.mockReset();
});

describe("sanitizeView", () => {
  it("round-trips the demo view unchanged", () => {
    expect(sanitizeView(rawView())).toEqual(DEMO_PROVIDERS_PACING);
  });

  it("keeps only whitelisted fields, so stray secret-looking props never reach state", () => {
    const raw = rawView();
    raw.registry.providers.openrouter.api_key = SECRET;
    raw.registry.providers.openrouter.headers = { Authorization: `Bearer ${SECRET}` };
    raw.registry.secret = SECRET;
    raw.pacing[0].token = SECRET;
    raw.extra = SECRET;
    const view = sanitizeView(raw);
    expect(JSON.stringify(view)).not.toContain(SECRET);
    expect(Object.keys(view.registry.providers.openrouter)).not.toContain("api_key");
  });

  it("drops an api_key_env that is not an env-var name rather than showing it", () => {
    const raw = rawView();
    raw.registry.providers.openrouter.api_key_env = SECRET;
    const view = sanitizeView(raw);
    expect(view.registry.providers.openrouter.api_key_env).toBeNull();
    expect(JSON.stringify(view)).not.toContain(SECRET);
  });

  it("fails closed on any schema other than v1", () => {
    const raw = rawView();
    raw.registry.schema_version = 2;
    expect(() => sanitizeView(raw)).toThrow(expect.objectContaining({ code: SCHEMA_MISMATCH.code }));
    const badProvider = rawView();
    badProvider.registry.providers.openrouter.schema_version = 2;
    expect(() => sanitizeView(badProvider)).toThrow(expect.objectContaining({ code: SCHEMA_MISMATCH.code }));
    expect(() => sanitizeView(null)).toThrow(expect.objectContaining({ code: SCHEMA_MISMATCH.code }));
    expect(() => sanitizeView({ registry: raw.registry })).toThrow(expect.objectContaining({ code: SCHEMA_MISMATCH.code }));
  });

  it("rejects unknown enum values, ids that disagree, and pacing rows for unknown providers", () => {
    const mode = rawView();
    mode.pacing[0].mode = "turbo";
    expect(() => sanitizeView(mode)).toThrow(expect.objectContaining({ code: SCHEMA_MISMATCH.code }));
    const auth = rawView();
    auth.registry.providers.openrouter.auth_mode = "api_key_env";
    expect(() => sanitizeView(auth)).toThrow(expect.objectContaining({ code: SCHEMA_MISMATCH.code }));
    const id = rawView();
    id.registry.providers.openrouter.id = "other";
    expect(() => sanitizeView(id)).toThrow(expect.objectContaining({ code: SCHEMA_MISMATCH.code }));
    const row = rawView();
    row.pacing[0].provider_id = "constructor";
    expect(() => sanitizeView(row)).toThrow(expect.objectContaining({ code: SCHEMA_MISMATCH.code }));
  });

  it("recomputes session_override from the modes instead of trusting the wire", () => {
    const raw = rawView();
    raw.pacing[0].session_override = true;
    expect(sanitizeView(raw).pacing[0].session_override).toBe(false);
  });

  it("treats only a literal true as persisted overrides", () => {
    const raw = rawView();
    raw.overrides_persisted = "yes";
    expect(sanitizeView(raw).overrides_persisted).toBe(false);
  });

  it("empties providers and pacing when the registry is blocked (ok: false)", () => {
    const raw = rawView();
    raw.registry.ok = false;
    raw.registry.errors = [{ code: "forbidden_secret_field", path: "providers.openrouter.api_key", message: "Use api_key_env." }];
    const view = sanitizeView(raw);
    expect(view.registry.providers).toEqual({});
    expect(view.pacing).toEqual([]);
    expect(view.registry.errors).toHaveLength(1);
    expect(sanitizeRegistry(raw.registry).providers).toEqual({});
  });
});

describe("pacing rules", () => {
  it("derives the configured mode from schema v1 fields only", () => {
    expect(configuredMode(provider({ enabled: true, burn_mode: false }))).toBe("normal");
    expect(configuredMode(provider({ enabled: true, burn_mode: true }))).toBe("burn");
    expect(configuredMode(provider({ enabled: false, burn_mode: true }))).toBe("hold");
  });

  it("builds one row per provider in id order with meter mapping", () => {
    const ids = DEMO_PROVIDERS_PACING.pacing.map((r) => r.provider_id);
    expect(ids).toEqual([...ids].sort());
    expect(ids).toEqual(Object.keys(DEMO_REGISTRY.providers).sort());
    const anthropic = DEMO_PROVIDERS_PACING.pacing.find((r) => r.provider_id === "anthropic");
    expect(anthropic?.meter_source).toBe("claude");
    const openrouter = DEMO_PROVIDERS_PACING.pacing.find((r) => r.provider_id === "openrouter");
    expect(openrouter).toMatchObject({ configured_mode: "burn", mode: "burn", session_override: false, meter_source: null });
    expect(DEMO_PROVIDERS_PACING.pacing.find((r) => r.provider_id === "local-lm")?.unmetered).toBe(true);
    expect(DEMO_PROVIDERS_PACING.overrides_persisted).toBe(false);
  });

  it("applies overrides and builds no rows for a blocked registry", () => {
    const view = buildPacingView(DEMO_REGISTRY, { minimax: "catch_up" }, () => null);
    expect(view.pacing.find((r) => r.provider_id === "minimax")).toMatchObject({ mode: "catch_up", session_override: true });
    const blocked = buildPacingView({ ...DEMO_REGISTRY, ok: false, providers: {} }, { minimax: "hold" }, () => null);
    expect(blocked.pacing).toEqual([]);
  });

  it("sets and clears a local override, and refuses unknown ids", () => {
    const held = applyPacingLocal(DEMO_PROVIDERS_PACING, "anthropic", "hold");
    expect(held.pacing.find((r) => r.provider_id === "anthropic")).toMatchObject({ mode: "hold", session_override: true });
    const back = applyPacingLocal(held, "anthropic", "normal");
    expect(back.pacing.find((r) => r.provider_id === "anthropic")?.session_override).toBe(false);
    expect(() => applyPacingLocal(DEMO_PROVIDERS_PACING, "nope", "hold")).toThrow(expect.objectContaining({ code: UNKNOWN_PROVIDER.code }));
    // The source view is never mutated.
    expect(DEMO_PROVIDERS_PACING.pacing.every((r) => !r.session_override)).toBe(true);
  });

  it("explains the slow override in the selector", () => {
    expect(PACING_LABEL.never_hold_slow).toBe("Never hold (slow)");
    expect(PACING_HINT.never_hold_slow).toContain("one worker");
    expect(PACING_LABEL.never_hold_auto).toBe("Never hold (auto)");
    expect(PACING_HINT.never_hold_auto).toContain("one worker when the host is idle and over pace");
  });

  it("lists all daemon modes", () => {
    expect(PACING_MODES).toEqual(["auto", "normal", "catch_up", "slow", "burn", "hold", "never_hold", "never_hold_slow", "never_hold_auto"]);
    expect(Object.keys(paceModes).sort()).toEqual([...PACING_MODES].sort());
  });
});

describe("changePacing", () => {
  it("changes demo data locally when offline, without calling Tauri", async () => {
    const result = await changePacing(demoState(), "minimax", "catch_up", true);
    expect(result.actionError).toBeNull();
    expect(result.state?.offline).toBe(OFFLINE.message);
    expect(result.state?.data?.pacing.find((r) => r.provider_id === "minimax")?.mode).toBe("catch_up");
    expect(tauriMocks.invoke).not.toHaveBeenCalled();
  });

  it("reports an unknown provider offline and keeps the view", async () => {
    const prev = demoState();
    const result = await changePacing(prev, "nope", "hold", true);
    expect(result.state).toBe(prev);
    expect(result.actionError).toBe(`Pacing not changed. ${UNKNOWN_PROVIDER.message}`);
  });

  it("calls set_provider_pacing_mode with camelCase providerId when live", async () => {
    tauriMocks.isTauri.mockReturnValue(true);
    const reply = rawView();
    reply.overrides_persisted = true;
    reply.persisted_modes = { claude: "hold" };
    const row = reply.pacing.find((r: { provider_id: string }) => r.provider_id === "anthropic");
    row.mode = "hold";
    tauriMocks.invoke.mockResolvedValue(reply);
    const result = await changePacing(liveState(), "anthropic", "hold", false);
    expect(tauriMocks.invoke).toHaveBeenCalledWith("set_provider_pacing_mode", { providerId: "anthropic", mode: "hold" });
    expect(result.actionError).toBeNull();
    expect(result.state?.offline).toBeNull();
    expect(result.state?.data?.pacing.find((r) => r.provider_id === "anthropic")).toMatchObject({ mode: "hold", session_override: true });
  });

  it.each([
    { scenario: "an empty map", persisted_modes: {} },
    { scenario: "a contradictory alias hold", persisted_modes: { anthropic: "normal", claude: "hold" } },
  ])("does not confirm a default-matching native row with $scenario", async ({ persisted_modes }) => {
    tauriMocks.isTauri.mockReturnValue(true);
    tauriMocks.invoke.mockResolvedValue({ ...rawView(), overrides_persisted: true, persisted_modes });
    const prev = liveState();
    const result = await changePacing(prev, "anthropic", "normal", false);
    expect(result.state).toBe(prev);
    expect(result.actionError).toBe("The pacing change is unconfirmed. Refresh to check the active mode.");
  });

  it("checks a custom provider's persisted mode before sanitizing the native view", async () => {
    tauriMocks.isTauri.mockReturnValue(true);
    const reply = rawView();
    reply.overrides_persisted = true;
    reply.persisted_modes = { "local-lm": "slow" };
    reply.pacing.find((r: { provider_id: string }) => r.provider_id === "local-lm").mode = "slow";
    tauriMocks.invoke.mockResolvedValue(reply);
    const result = await changePacing(liveState(), "local-lm", "slow", false);
    expect(result.actionError).toBeNull();
    expect(result.state?.data?.pacing.find(r => r.provider_id === "local-lm")?.mode).toBe("slow");
    expect(result.state?.data?.persisted_modes).toBeUndefined();
  });

  it("never changes demo data locally inside the window; a live error keeps the previous view", async () => {
    tauriMocks.isTauri.mockReturnValue(true);
    tauriMocks.invoke.mockRejectedValue({ code: "unknown_provider", message: UNKNOWN_PROVIDER.message });
    const prev = liveState();
    const result = await changePacing(prev, "anthropic", "hold", false);
    expect(result.state).toBe(prev);
    expect(result.actionError).toBe(`Pacing not changed. ${UNKNOWN_PROVIDER.message}`);
  });

  it.each(["absent", "http_disabled", "invalid_endpoint"])("keeps the pre-write refusal reason for %s", async code => {
    tauriMocks.isTauri.mockReturnValue(true);
    tauriMocks.invoke.mockRejectedValue({ code, message: "The daemon is unavailable." });
    const prev = liveState();
    const result = await changePacing(prev, "anthropic", "hold", false);
    expect(result.state).toBe(prev);
    expect(result.actionError).toBe("Pacing not changed. The daemon is unavailable.");
  });

  it("only treats native config_unavailable as a definite refusal on HTTP 503", async () => {
    tauriMocks.isTauri.mockReturnValue(true);
    const prev = liveState();
    const error = {
      code: "http_error", daemon_code: "config_unavailable", next_action: "check_status",
      message: "The daemon could not read its configuration, so the setting was not saved.",
    };
    tauriMocks.invoke.mockRejectedValueOnce({ ...error, http_status: 503 })
      .mockRejectedValueOnce({ ...error, http_status: 500 });
    const refused = await changePacing(prev, "anthropic", "hold", false);
    expect(refused.actionError).toBe(`Pacing not changed. ${error.message} (config_unavailable)`);
    const uncertain = await changePacing(prev, "anthropic", "hold", false);
    expect(uncertain.actionError).toBe("The pacing change is unconfirmed. Refresh to check the active mode.");
  });

  it("keeps a generic native HTTP 503 without a daemon code unconfirmed", async () => {
    tauriMocks.isTauri.mockReturnValue(true);
    tauriMocks.invoke.mockRejectedValue({
      code: "http_error", http_status: 503, next_action: "wait",
      message: "The daemon harness is busy right now. Wait a moment before trying again.",
    });
    const prev = liveState();
    const result = await changePacing(prev, "anthropic", "hold", false);
    expect(result.state).toBe(prev);
    expect(result.actionError).toBe("The pacing change is unconfirmed. Refresh to check the active mode.");
  });

  it.each(["timeout", "unreachable", "malformed_response", "unconfigured"])(
    "leaves a native pacing change unconfirmed on %s", async (code) => {
      tauriMocks.isTauri.mockReturnValue(true);
      tauriMocks.invoke.mockRejectedValue({ code, message: "Unable to confirm the result" });
      const prev = liveState();
      const result = await changePacing(prev, "anthropic", "hold", false);
      expect(result.state).toBe(prev);
      expect(result.actionError).toBe("The pacing change is unconfirmed. Refresh to check the active mode.");
    },
  );

  it.each(["malformed", "unverified", "stale", "missing provider"])("does not confirm a %s native readback", async (kind) => {
    tauriMocks.isTauri.mockReturnValue(true);
    const reply = rawView();
    reply.overrides_persisted = true;
    reply.persisted_modes = { anthropic: "hold" };
    const row = reply.pacing.find((r: { provider_id: string }) => r.provider_id === "anthropic");
    row.mode = kind === "stale" ? "normal" : "hold";
    if (kind === "malformed") reply.registry.schema_version = 2;
    if (kind === "unverified") reply.effective_verified = false;
    if (kind === "missing provider") reply.pacing = [];
    tauriMocks.invoke.mockResolvedValue(reply);
    const prev = liveState();
    const result = await changePacing(prev, "anthropic", "hold", false);
    expect(result.state).toBe(prev);
    expect(result.actionError).toBe("The pacing change is unconfirmed. Refresh to check the active mode.");
  });

  it("loads the live view through get_providers_pacing and sanitizes it", async () => {
    tauriMocks.isTauri.mockReturnValue(true);
    const reply = rawView();
    reply.registry.providers.openrouter.api_key = SECRET;
    tauriMocks.invoke.mockResolvedValue(reply);
    const view = await api.providersPacing();
    expect(tauriMocks.invoke).toHaveBeenCalledWith("get_providers_pacing");
    expect(JSON.stringify(view)).not.toContain(SECRET);
  });

  it("reports offline outside the window", async () => {
    await expect(api.providersPacing()).rejects.toEqual(OFFLINE);
    await expect(api.setPacingMode("anthropic", "hold")).rejects.toEqual(OFFLINE);
  });
});

describe("readouts", () => {
  it("shows cap states and never treats unknown usage as 0", () => {
    expect(capReadout(50, null)).toEqual({ state: "none", text: "No cap" });
    expect(capReadout(null, 95)).toEqual({ state: "unknown", text: "Cap 95% · usage ?" });
    expect(capReadout(Number.NaN, 95).state).toBe("unknown");
    expect(capReadout(50, 95)).toEqual({ state: "ok", text: "50% of 95% cap · 45% headroom" });
    expect(capReadout(95 - NEAR_CAP_PTS, 95).state).toBe("near");
    expect(capReadout(95 - NEAR_CAP_PTS - 1, 95).state).toBe("ok");
    expect(capReadout(95, 95)).toEqual({ state: "at_cap", text: "95% of 95% cap · at cap" });
    expect(capReadout(120, 95).state).toBe("at_cap");
    expect(capReadout(0, 95).state).toBe("ok");
  });

  it("shows a monthly cap as a limit only (no spend data)", () => {
    expect(monthlyReadout(null)).toEqual({ state: "none", text: "No monthly cap" });
    expect(monthlyReadout(150)).toEqual({ state: "unknown", text: "$150 monthly cap · spend not tracked" });
    expect(monthlyReadout(12.5).text).toBe("$12.5 monthly cap · spend not tracked");
  });

  it("finds the meter by source", () => {
    const meters: MeterRow[] = [
      { name: "Claude", source: "claude", five_hour: 10, week: 20, resets_at: null, as_of: null, live: true, note: null },
    ];
    expect(usageFor("claude", meters)?.week).toBe(20);
    expect(usageFor("codex", meters)).toBeNull();
    expect(usageFor(null, meters)).toBeNull();
    expect(usageFor("claude", null)).toBeNull();
  });

  it("references keys by env name and presence only", () => {
    expect(keyRef(provider({ api_key_env: "OPENROUTER_API_KEY", api_key_present: true }))).toBe("$OPENROUTER_API_KEY · set");
    expect(keyRef(provider({ api_key_env: "MINIMAX_API_KEY", api_key_present: false }))).toBe("$MINIMAX_API_KEY · not set");
    expect(keyRef(provider({ auth_mode: "subscription", api_key_env: null }))).toBe("Subscription sign-in (no key)");
    expect(keyRef(provider({ auth_mode: "local", api_key_env: null }))).toBe("No key (local)");
    expect(keyRef(provider({ auth_mode: "api_key", api_key_env: null }))).toBe("?");
  });

  it("collapses long model lists", () => {
    expect(modelsText([])).toBe("Any (not listed)");
    expect(modelsText(["a", "b"])).toBe("a, b");
    const many = Array.from({ length: MODELS_SHOWN + 2 }, (_, i) => `m${i}`);
    expect(modelsText(many)).toBe(`${many.slice(0, MODELS_SHOWN).join(", ")} +2 more`);
  });
});
