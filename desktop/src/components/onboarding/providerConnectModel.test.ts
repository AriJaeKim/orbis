
import { describe, expect, it } from "vitest";
import { buildProviderConnectModel, normalizeProviderStatus, resolveProviderNextAction, type ProviderStatus } from "./providerConnectModel";

const checkedAt = "2024-02-29T00:00:00.000Z";
const nowMs = Date.parse(checkedAt);
const observation = { status: "connected", checkedAt };

describe("provider observations", () => {
  it.each(["connected", "needs_sign_in", "cli_missing", "offline", "unknown"])("handles %s", (status) => {
    expect(normalizeProviderStatus({ ...observation, status }, { nowMs })).toBe(status);
  });

  it.each([undefined, null, 0, true, "0", "Connected", "connected ", "con\u200bnected",
    "connected\u{E0001}", "connected\n", "\uD800", "😀".repeat(17)])(
    "fails closed for an invalid status (%j)", (status) => {
      expect(normalizeProviderStatus({ ...observation, status }, { nowMs })).toBe("unknown");
    },
  );

  it.each([undefined, null, 0, "", "2024-02-29", "2024-02-29T00:00:00",
    "2023-02-29T00:00:00Z", "1900-02-29T00:00:00Z", "2024-04-31T00:00:00Z",
    "2024-02-29T24:00:00Z", "2024-02-29T00:00:60Z", "2024-02-29T00:00:00+24:00",
    "2024-02-29T00:00:00Z\n", "2024-02-29T00:00:00\u200dZ"])(
    "rejects an invalid timestamp (%j)", (timestamp) => {
      expect(normalizeProviderStatus({ ...observation, checkedAt: timestamp }, { nowMs })).toBe("unknown");
    },
  );

  it("requires an explicit usable clock and accepts the Unix epoch", () => {
    expect(normalizeProviderStatus(observation)).toBe("unknown");
    expect(normalizeProviderStatus(observation, { nowMs: Infinity })).toBe("unknown");
    expect(normalizeProviderStatus({ ...observation, checkedAt: "1970-01-01T00:00:00Z" }, { nowMs: 0 }))
      .toBe("connected");
    expect(normalizeProviderStatus(undefined, { nowMs: 0 })).toBe("unknown");
  });

  it.each([0n, Symbol()])("rejects a non-number clock (%s)", (value) => {
    expect(normalizeProviderStatus(observation, { nowMs: value as unknown as number })).toBe("unknown");
  });

  it("applies freshness bounds inclusively after resolving timezone offsets", () => {
    const offset = { ...observation, checkedAt: "2024-02-28T19:00:00-05:00" };
    const bounds = { staleAfterMs: 10, futureSkewToleranceMs: 20 };
    expect(normalizeProviderStatus(offset, { ...bounds, nowMs: nowMs + 10 })).toBe("connected");
    expect(normalizeProviderStatus(offset, { ...bounds, nowMs: nowMs + 11 })).toBe("unknown");
    expect(normalizeProviderStatus(offset, { ...bounds, nowMs: nowMs - 20 })).toBe("connected");
    expect(normalizeProviderStatus(offset, { ...bounds, nowMs: nowMs - 21 })).toBe("unknown");
    expect(normalizeProviderStatus(offset, { nowMs, staleAfterMs: 0, futureSkewToleranceMs: 0 })).toBe("connected");
  });

  it.each([-1, 0.1, NaN, Infinity, Number.MAX_SAFE_INTEGER + 1])("rejects invalid durations (%s)", (value) => {
    expect(normalizeProviderStatus(observation, { nowMs, staleAfterMs: value })).toBe("unknown");
    expect(normalizeProviderStatus(observation, { nowMs, futureSkewToleranceMs: value })).toBe("unknown");
  });

  it.each([["windows", "PowerShell"], ["macos", "Terminal"], ["linux", "your terminal"]] as const)(
    "provides fixed commands and API key options on %s", (platform, terminal) => {
      const providers = buildProviderConnectModel({ codex: observation }, { nowMs, platform });
      expect(providers.map(({ id, command, key, status }) => [id, command, key, status])).toEqual([
        ["claude", "claude", "Anthropic API key", "unknown"],
        ["codex", "codex login", "OpenAI API key", "connected"],
        ["gemini", 'agy -p "/usage"', "Gemini API key", "unknown"],
        ["local", undefined, "Server API key, if required", "unknown"],
      ]);
      expect(providers.every((provider) => provider.terminal === terminal)).toBe(true);
    },
  );
});

describe("resolveProviderNextAction", () => {
  it.each(["claude", "codex", "gemini"] as const)("routes missing CLI for %s to host setup without external URLs", (provider) => {
    expect(resolveProviderNextAction("cli_missing", true, { provider }))
      .toEqual({ kind: "setup", provider });
  });

  it("offers the existing sign-in command for a fresh signed-out CLI", () => {
    expect(resolveProviderNextAction("needs_sign_in", true, { provider: "codex" }))
      .toMatchObject({ kind: "sign_in", command: "codex login" });
  });

  it.each<ProviderStatus>(["connected", "needs_sign_in", "cli_missing", "offline", "unknown"])(
    "refreshes stale %s observations", (status) => {
      expect(resolveProviderNextAction(status, false, { provider: "local", localBackend: "bonsai" }))
        .toEqual({ kind: "refresh" });
      expect(resolveProviderNextAction(status, false, { provider: "claude" })).toEqual({ kind: "refresh" });
    },
  );

  it("refreshes unknown observations and treats fresh connected observations as ready", () => {
    expect(resolveProviderNextAction("unknown", true, { provider: "claude" })).toEqual({ kind: "refresh" });
    expect(resolveProviderNextAction("connected", true, { provider: "claude" })).toEqual({ kind: "ready" });
  });

  it.each(["bonsai", "ollama"] as const)("checks the configured %s backend when offline", (localBackend) => {
    expect(resolveProviderNextAction("offline", true, { provider: "local", localBackend }))
      .toEqual({ kind: "local_health", backend: localBackend });
  });

  it("routes an unspecified offline backend to configuration", () => {
    expect(resolveProviderNextAction("offline", true, { provider: "local" }))
      .toEqual({ kind: "local_configure" });
  });
});
