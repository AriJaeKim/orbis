import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import { ConnectorsPanel, ConnectorsView } from "./ConnectorsPanel";
import {
  buildCustomConnector,
  buildPreviewEnvelope,
  CONNECTOR_PROVIDERS,
  CONNECTORS_STORAGE_KEY,
  connectorsReducer as reduce,
  countEnabledConnectors,
  createDefaultConnectors,
  createInitialState,
  filterConnectorsByKind,
  hasCredentialBearingWebhookPath,
  loadConnectorsConfig,
  looksLikeRawSecret,
  MAX_CONNECTORS,
  REDACTED_MARKER,
  redactText,
  saveConnectorsConfig,
  stateIsDirty,
  validateEndpointUrl,
  validateEnvVarName,
  type ConnectorsAction,
  type ConnectorsState,
  type StorageLike,
} from "./connectorsModel";

const run = (s: ConnectorsState, ...actions: ConnectorsAction[]) => actions.reduce(reduce, s);
const fresh = () => createInitialState();

function makeMemoryStorage(): StorageLike & { store: Map<string, string> } {
  const store = new Map<string, string>();
  return {
    store,
    getItem: (k) => store.get(k) ?? null,
    setItem: (k, v) => {
      store.set(k, v);
    },
    removeItem: (k) => {
      store.delete(k);
    },
  };
}

// Synthetic test-only secret shapes (assembled dynamically so scanners never confuse them with real tokens).
const FAKE_OPENAI = "sk-" + "proj-AbCdEf1234567890";
const FAKE_GHP = "ghp_" + "1234567890AbCdEfGhIjKlMnOpQrSt";
const FAKE_AKIA = "AKIA" + "0123456789ABCDEF";
const FAKE_ASIA = "ASIA" + "FEDCBA9876543210";
const FAKE_BEARER = "Bearer " + "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0In0";
const FAKE_HEX32 = "a1b2c3d4e5f60718293a4b5c6d7e8f90";

describe("provider catalog and safe defaults", () => {
  it("supports all 7 agnostic Notification Sinks and Work Tracker Sources", () => {
    expect(CONNECTOR_PROVIDERS.map((p) => p.name)).toEqual([
      "Slack",
      "Discord",
      "Telegram",
      "Generic Webhook",
      "Jira",
      "Linear",
      "GitHub Issues",
    ]);
    const sinks = filterConnectorsByKind(createDefaultConnectors(), "notification_sink");
    const trackers = filterConnectorsByKind(createDefaultConnectors(), "work_tracker");
    expect(sinks.map((c) => c.providerId)).toEqual([
      "slack",
      "discord",
      "telegram",
      "generic_webhook",
    ]);
    expect(trackers.map((c) => c.providerId)).toEqual(["jira", "linear", "github_issues"]);
  });

  it("initializes every connector disabled, human-approval-required, and redactPayloads locked ON", () => {
    const defaults = createDefaultConnectors();
    expect(defaults).toHaveLength(7);
    expect(countEnabledConnectors(defaults)).toBe(0);
    for (const c of defaults) {
      expect(c.enabled).toBe(false);
      expect(c.requireHumanApproval).toBe(true);
      expect(c.redactPayloads).toBe(true);
      expect(c.credentialEnv).toBe("");
    }
  });

  it("locks redactPayloads to true even when a patch attempts to disable it", () => {
    const s = run(fresh(), {
      type: "patch",
      id: "builtin-slack",
      patch: { redactPayloads: false, credentialEnv: "FW_SLACK_WEBHOOK_ENV" },
    });
    const slack = s.draft.find((c) => c.id === "builtin-slack")!;
    expect(slack.redactPayloads).toBe(true);
    expect(slack.credentialEnv).toBe("FW_SLACK_WEBHOOK_ENV");
  });
});

describe("env-var-name-only credential validation", () => {
  it("accepts valid uppercase environment variable names", () => {
    for (const name of [
      "FW_SLACK_WEBHOOK_ENV",
      "JIRA_API_ENV",
      "LINEAR_TEAM_2_ENV",
      "TELEGRAM_BOT_ENV",
      "GITHUB_ISSUES_ENV",
    ]) {
      expect(validateEnvVarName(name), name).toEqual({ ok: true });
    }
  });

  it("rejects raw secrets, Bearer tokens, AWS keys, 32-hex keys, and URLs with ? or #", () => {
    const forbidden = [
      FAKE_OPENAI,
      FAKE_GHP,
      FAKE_AKIA,
      FAKE_ASIA,
      FAKE_BEARER,
      FAKE_HEX32,
      FAKE_HEX32.toUpperCase(),
      "FW_KEY=secret123",
      "https://hooks.example.test/services/T0/B0?token=1",
      "https://hooks.example.test/services/T0/B0#frag",
      "lower_case_env",
      "ENV WITH SPACE",
    ];
    for (const bad of forbidden) {
      expect(validateEnvVarName(bad).ok, bad).toBe(false);
    }
    expect(looksLikeRawSecret(FAKE_OPENAI, true)).toBe(true);
    expect(looksLikeRawSecret(FAKE_GHP, true)).toBe(true);
    expect(looksLikeRawSecret(FAKE_AKIA, true)).toBe(true);
    expect(looksLikeRawSecret(FAKE_ASIA, true)).toBe(true);
    expect(looksLikeRawSecret(FAKE_BEARER, true)).toBe(true);
    expect(looksLikeRawSecret(FAKE_HEX32, true)).toBe(true);
  });

  it("blocks enabling a connector without a valid credential env var name", () => {
    let s = run(fresh(), {
      type: "patch",
      id: "builtin-slack",
      patch: { enabled: true },
    });
    expect(s.error).toMatch(/Cannot enable Slack/);
    expect(s.draft.find((c) => c.id === "builtin-slack")!.enabled).toBe(false);

    s = run(
      s,
      { type: "patch", id: "builtin-slack", patch: { credentialEnv: "FW_SLACK_WEBHOOK_ENV" } },
      { type: "patch", id: "builtin-slack", patch: { enabled: true } },
    );
    expect(s.error).toBeNull();
    expect(s.draft.find((c) => c.id === "builtin-slack")!.enabled).toBe(true);
  });
});

describe("endpoint URL validation", () => {
  it("accepts clean HTTPS and loopback HTTP URLs", () => {
    expect(validateEndpointUrl("")).toEqual({ ok: true });
    expect(validateEndpointUrl("https://hooks.example.test/v1/notify")).toEqual({ ok: true });
    expect(validateEndpointUrl("https://relay.example.test/fleet-notification-receiver")).toEqual({
      ok: true,
    });
    expect(validateEndpointUrl("http://127.0.0.1:8787/hook")).toEqual({ ok: true });
    expect(validateEndpointUrl("http://localhost:8080/events")).toEqual({ ok: true });
    expect(validateEndpointUrl("http://[::1]:8080/events")).toEqual({ ok: true });
  });

  it("agrees with the daemon: lowercase scheme, ASCII host, port 1-65535, no '@', backslash or whitespace", () => {
    for (const url of [
      "HTTPS://hooks.example.test/v1",
      "Https://hooks.example.test/v1",
      "HTTP://localhost:8080/events",
      "https://bücher.example/v1",
      "https://xn--bcher-kva.example:0/v1",
      "https://hooks.example.test:65536/v1",
      "https://hooks_x.example.test/v1",
      "https://hooks.example.test/a b",
      "https://hooks.example.test/a@b",
      "https://hooks.example.test\\v1",
      "https:/hooks.example.test/v1",
    ]) {
      expect(validateEndpointUrl(url).ok, url).toBe(false);
    }
    expect(validateEndpointUrl("https://xn--bcher-kva.example:8443/v1")).toEqual({ ok: true });
    expect(validateEndpointUrl("http://LocalHost:8080/events")).toEqual({ ok: true });
  });

  it("rejects query strings, fragments, userinfo, raw secrets, and non-local HTTP", () => {
    const badUrls = [
      "https://hooks.example.test/v1?key=abc",
      "https://hooks.example.test/v1#section",
      "https://user:pass@hooks.example.test/v1",
      `https://hooks.example.test/${FAKE_HEX32}`,
      "http://hooks.example.test/v1",
      "ftp://hooks.example.test/v1",
      "not-a-url",
    ];
    for (const url of badUrls) {
      expect(validateEndpointUrl(url).ok, url).toBe(false);
    }
  });

  it("rejects unspecified/wildcard bind hosts (0.0.0.0 and [::]) even over HTTPS", () => {
    const wildcardUrls = [
      "https://0.0.0.0/hook",
      "https://0.0.0.0:8443/hook",
      "https://[::]/hook",
      "https://[::]:8443/hook",
      "https://[0:0:0:0:0:0:0:0]/hook",
      "http://0.0.0.0:8080/hook",
      "http://[::]:8080/hook",
    ];
    for (const url of wildcardUrls) {
      const res = validateEndpointUrl(url);
      expect(res.ok, url).toBe(false);
      if (!res.ok) {
        expect(res.error).toMatch(/unspecified|wildcard/i);
      }
    }
  });

  it("rejects credential-bearing webhook URL paths and directs users to the env-var field", () => {
    const secretWebhookUrls = [
      "https://hooks.example.test/services/T00000000/B00000000/AbCdEf1234567890GhIjKlMn",
      "https://hooks.example.test/services/T1/B2/short",
      "https://discord.example.test/api/webhooks/123456789012345678/AbCdEfGhIjKlMnOpQrStUvWxYz",
      "https://discord.example.test/api/v10/webhooks/123456/token",
      "https://telegram.example.test/bot123456789:AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw/sendMessage",
      "https://hooks.example.test/webhook/aB3dE6gH9jK2mN5pQ8rS",
      "https://hooks.example.test/hook/tok_9f8e7d6c5b4a3210fedc",
      "https://hooks.example.test/hook/abcdefghijklmnopqrstuvwx",
    ];
    for (const url of secretWebhookUrls) {
      expect(hasCredentialBearingWebhookPath(url), url).toBe(true);
      const res = validateEndpointUrl(url);
      expect(res.ok, url).toBe(false);
      if (!res.ok) {
        expect(res.error).toMatch(/Credential Env Var/i);
      }
    }
  });

  it("rejects dot-segments in endpoint URLs including token-hiding /<token>/../hook bypasses", () => {
    const token = "aB3dE6gH9jK2mN5pQ8rS9tU1";
    const tokenBypassUrls = [
      `https://hooks.example.test/${token}/../hook`,
      `https://hooks.example.test/${token}/%2e%2e/hook`,
      `https://hooks.example.test/${token}\\..\\hook`,
      "https://hooks.example.test/services/T1/B2/../../../hook",
    ];
    for (const url of tokenBypassUrls) {
      expect(hasCredentialBearingWebhookPath(url), url).toBe(true);
      const res = validateEndpointUrl(url);
      expect(res.ok, url).toBe(false);
    }

    const plainDotUrls = [
      "https://hooks.example.test/v1/../hook",
      "https://hooks.example.test/v1/./hook",
      "https://hooks.example.test/./hook",
      "https://hooks.example.test/v1/%2e/hook",
      "https://hooks.example.test/v1/%2e%2e/hook",
      "https://hooks.example.test/v1/..",
      "https://hooks.example.test/v1/.",
    ];
    for (const url of plainDotUrls) {
      const res = validateEndpointUrl(url);
      expect(res.ok, url).toBe(false);
      if (!res.ok) {
        expect(res.error).toMatch(/dot-segments/i);
      }
    }

    // Valid paths with dots inside segment names remain allowed.
    expect(validateEndpointUrl("https://hooks.example.test/v1.2/notify")).toEqual({ ok: true });
  });

  it("rejects embedded ASCII control characters (\\t, \\r, \\n, NUL, DEL) before URL parsing", () => {
    const token = "aB3dE6gH9jK2mN5pQ8rS9tU1";
    const controlBypassUrls = [
      "https://hooks.example.test/.\t./hook",
      "https://hooks.example.test/.\r./hook",
      "https://hooks.example.test/.\n./hook",
      "https://hooks.example.test/v1/.\t./hook",
      `https://hooks.example.test/${token}/.\t./hook`,
      `https://hooks.example.test/${token}/.\r./hook`,
      `https://hooks.example.test/${token}/.\n./hook`,
      "https://hooks.example.test/v1/\u0000hook",
      "https://hooks.example.test/v1/\u007fhook",
    ];
    for (const url of controlBypassUrls) {
      const res = validateEndpointUrl(url);
      expect(res.ok, JSON.stringify(url)).toBe(false);
      if (!res.ok) {
        expect(res.error).toMatch(/control characters/i);
      }
    }
  });
});

describe("custom connectors, reducer lifecycle, and persistence safety", () => {
  it("adds custom connectors disabled by default and protects built-ins from deletion", () => {
    let s = run(fresh(), {
      type: "addCustom",
      draft: {
        providerId: "jira",
        label: "Platform Jira",
        credentialEnv: "FW_JIRA_PLATFORM_ENV",
        target: "PLAT",
        endpointUrl: "https://jira.example.test/rest/api/3",
      },
    });
    expect(s.error).toBeNull();
    const added = s.draft.find((c) => c.id === "custom-jira-platform-jira")!;
    expect(added.builtin).toBe(false);
    expect(added.enabled).toBe(false);
    expect(added.requireHumanApproval).toBe(true);
    expect(added.redactPayloads).toBe(true);

    s = run(s, { type: "removeCustom", id: added.id });
    expect(s.draft.some((c) => c.id === added.id)).toBe(false);

    s = run(s, { type: "removeCustom", id: "builtin-jira" });
    expect(s.error).toMatch(/Built-in/);
    expect(s.draft.some((c) => c.id === "builtin-jira")).toBe(true);
  });

  it("rejects custom connector with raw secret in credentialEnv or label", () => {
    const base = createDefaultConnectors();
    expect(
      buildCustomConnector(
        { providerId: "linear", label: "Ops", credentialEnv: FAKE_OPENAI, target: "OPS", endpointUrl: "" },
        base,
      ).ok,
    ).toBe(false);
    expect(
      buildCustomConnector(
        { providerId: "linear", label: `Team ${FAKE_GHP}`, credentialEnv: "FW_LINEAR_ENV", target: "OPS", endpointUrl: "" },
        base,
      ).ok,
    ).toBe(false);
  });

  it("tracks dirty state across patch, discard, apply, and resetDefaults", () => {
    let s = fresh();
    expect(stateIsDirty(s)).toBe(false);
    s = run(s, {
      type: "patch",
      id: "builtin-linear",
      patch: { credentialEnv: "FW_LINEAR_ENV", requireHumanApproval: false },
    });
    expect(stateIsDirty(s)).toBe(true);

    const discarded = run(s, { type: "discard" });
    expect(stateIsDirty(discarded)).toBe(false);
    expect(discarded.draft.find((c) => c.id === "builtin-linear")!.requireHumanApproval).toBe(true);

    s = run(s, { type: "apply" });
    expect(stateIsDirty(s)).toBe(false);

    s = run(s, { type: "resetDefaults" });
    expect(stateIsDirty(s)).toBe(true);
    expect(s.draft.find((c) => c.id === "builtin-linear")!.requireHumanApproval).toBe(true);
  });

  it("never persists raw secrets and enforces redactPayloads=true on load", () => {
    const mem = makeMemoryStorage();
    const tampered = createDefaultConnectors().map((c) =>
      c.id === "builtin-slack"
        ? {
            ...c,
            enabled: true,
            credentialEnv: FAKE_OPENAI,
            target: `chan-${FAKE_AKIA}`,
            endpointUrl: "https://hooks.example.test/v1?secret=1",
          }
        : c,
    );

    const saved = saveConnectorsConfig(tampered, mem);
    const rawStored = mem.store.get(CONNECTORS_STORAGE_KEY) ?? "";
    expect(rawStored).not.toContain(FAKE_OPENAI);
    expect(rawStored).not.toContain(FAKE_AKIA);
    expect(rawStored).not.toContain("?secret=1");
    expect(saved.connectors.find((c) => c.id === "builtin-slack")!.enabled).toBe(false);
    expect(saved.connectors.find((c) => c.id === "builtin-slack")!.credentialEnv).toBe("");

    // Tamper stored JSON to set redactPayloads: false and verify loader re-locks it to true.
    const hacked = JSON.parse(rawStored);
    hacked.connectors[0].redactPayloads = false;
    mem.store.set(CONNECTORS_STORAGE_KEY, JSON.stringify(hacked));
    const loaded = loadConnectorsConfig(mem);
    expect(loaded[0].redactPayloads).toBe(true);
  });

  it("keeps every stored custom connector and never merges past MAX_CONNECTORS", () => {
    const mem = makeMemoryStorage();
    const stored = Array.from({ length: MAX_CONNECTORS }, (_, i) => ({
      id: `custom-jira-${i}`, providerId: "jira", kind: "work_tracker", builtin: false, label: `Jira ${i}`,
      enabled: false, requireHumanApproval: true, redactPayloads: true, credentialEnv: "", target: "", endpointUrl: "",
    }));
    mem.store.set(CONNECTORS_STORAGE_KEY, JSON.stringify({ schemaVersion: 1, connectors: stored }));
    const loaded = loadConnectorsConfig(mem);
    expect(loaded.map((c) => c.id)).toEqual(stored.map((c) => c.id));
    expect(saveConnectorsConfig(loaded, null).connectors.map((c) => c.id)).toEqual(stored.map((c) => c.id));
  });

  it("scrubs credential-bearing webhook URLs and wildcard bind hosts from persistence and load", () => {
    const mem = makeMemoryStorage();
    const slackSecretUrl =
      "https://hooks.example.test/services/T00000000/B00000000/AbCdEf1234567890GhIjKlMn";
    const discordSecretUrl =
      "https://discord.example.test/api/webhooks/123456789012345678/AbCdEfGhIjKlMnOpQrStUvWxYz";
    const opaqueTokenUrl = "https://hooks.example.test/in/xK9mP2qR7vW4nL8jB5tY";
    const wildcardIpv4 = "https://0.0.0.0/hook";
    const wildcardIpv6 = "https://[::]/hook";

    const poisoned = createDefaultConnectors().map((c) => {
      if (c.id === "builtin-slack") {
        return { ...c, credentialEnv: "FW_SLACK_WEBHOOK_ENV", endpointUrl: slackSecretUrl };
      }
      if (c.id === "builtin-discord") {
        return { ...c, credentialEnv: "FW_DISCORD_WEBHOOK_ENV", endpointUrl: discordSecretUrl };
      }
      if (c.id === "builtin-generic_webhook") {
        return { ...c, credentialEnv: "FW_WEBHOOK_ENV", endpointUrl: opaqueTokenUrl };
      }
      if (c.id === "builtin-jira") {
        return { ...c, credentialEnv: "FW_JIRA_ENV", endpointUrl: wildcardIpv4 };
      }
      if (c.id === "builtin-github_issues") {
        return { ...c, credentialEnv: "FW_GITHUB_ENV", endpointUrl: wildcardIpv6 };
      }
      return c;
    });

    const saved = saveConnectorsConfig(poisoned, mem);
    const rawStored = mem.store.get(CONNECTORS_STORAGE_KEY) ?? "";
    for (const forbidden of [
      slackSecretUrl,
      discordSecretUrl,
      opaqueTokenUrl,
      wildcardIpv4,
      wildcardIpv6,
      "/services/",
      "/api/webhooks/",
      "xK9mP2qR7vW4nL8jB5tY",
      "0.0.0.0",
      "[::]",
    ]) {
      expect(rawStored, forbidden).not.toContain(forbidden);
    }
    for (const id of [
      "builtin-slack",
      "builtin-discord",
      "builtin-generic_webhook",
      "builtin-jira",
      "builtin-github_issues",
    ]) {
      expect(saved.connectors.find((c) => c.id === id)!.endpointUrl, id).toBe("");
    }

    // Also verify loadConnectorsConfig scrubs tampered localStorage entries.
    const tampered = JSON.parse(rawStored);
    tampered.connectors.find((c: { id: string }) => c.id === "builtin-slack").endpointUrl =
      slackSecretUrl;
    tampered.connectors.find((c: { id: string }) => c.id === "builtin-jira").endpointUrl =
      wildcardIpv4;
    tampered.connectors.find((c: { id: string }) => c.id === "builtin-github_issues").endpointUrl =
      wildcardIpv6;
    mem.store.set(CONNECTORS_STORAGE_KEY, JSON.stringify(tampered));

    const loaded = loadConnectorsConfig(mem);
    expect(loaded.find((c) => c.id === "builtin-slack")!.endpointUrl).toBe("");
    expect(loaded.find((c) => c.id === "builtin-jira")!.endpointUrl).toBe("");
    expect(loaded.find((c) => c.id === "builtin-github_issues")!.endpointUrl).toBe("");
  });

  it("never writes or loads /<high-entropy-token>/../hook URLs in localStorage", () => {
    const mem = makeMemoryStorage();
    const token = "aB3dE6gH9jK2mN5pQ8rS9tU1";
    const traversalUrl = `https://hooks.example.test/${token}/../hook`;

    expect(validateEndpointUrl(traversalUrl).ok).toBe(false);
    expect(hasCredentialBearingWebhookPath(traversalUrl)).toBe(true);

    const poisoned = createDefaultConnectors().map((c) =>
      c.id === "builtin-generic_webhook"
        ? { ...c, credentialEnv: "FW_WEBHOOK_ENV", endpointUrl: traversalUrl }
        : c,
    );

    const saved = saveConnectorsConfig(poisoned, mem);
    const rawStored = mem.store.get(CONNECTORS_STORAGE_KEY) ?? "";
    expect(rawStored).not.toContain(token);
    expect(rawStored).not.toContain(traversalUrl);
    expect(saved.connectors.find((c) => c.id === "builtin-generic_webhook")!.endpointUrl).toBe("");

    // Tamper stored JSON directly and verify loadConnectorsConfig scrubs it.
    const tampered = JSON.parse(rawStored);
    tampered.connectors.find((c: { id: string }) => c.id === "builtin-generic_webhook").endpointUrl =
      traversalUrl;
    mem.store.set(CONNECTORS_STORAGE_KEY, JSON.stringify(tampered));

    const loaded = loadConnectorsConfig(mem);
    expect(loaded.find((c) => c.id === "builtin-generic_webhook")!.endpointUrl).toBe("");
  });

  it("scrubs embedded \\t/\\r/\\n dot-segment URLs in saveConnectorsConfig and loadConnectorsConfig", () => {
    const mem = makeMemoryStorage();
    const token = "aB3dE6gH9jK2mN5pQ8rS9tU1";
    const tabDotUrl = "https://hooks.example.test/.\t./hook";
    const crDotUrl = "https://hooks.example.test/.\r./hook";
    const lfDotUrl = "https://hooks.example.test/.\n./hook";
    const tokenTabDotUrl = `https://hooks.example.test/${token}/.\t./hook`;

    const poisoned = createDefaultConnectors().map((c) => {
      if (c.id === "builtin-slack") {
        return { ...c, credentialEnv: "FW_SLACK_WEBHOOK_ENV", endpointUrl: tabDotUrl };
      }
      if (c.id === "builtin-discord") {
        return { ...c, credentialEnv: "FW_DISCORD_WEBHOOK_ENV", endpointUrl: crDotUrl };
      }
      if (c.id === "builtin-jira") {
        return { ...c, credentialEnv: "FW_JIRA_ENV", endpointUrl: lfDotUrl };
      }
      if (c.id === "builtin-generic_webhook") {
        return { ...c, credentialEnv: "FW_WEBHOOK_ENV", endpointUrl: tokenTabDotUrl };
      }
      return c;
    });

    const saved = saveConnectorsConfig(poisoned, mem);
    const rawStored = mem.store.get(CONNECTORS_STORAGE_KEY) ?? "";
    expect(rawStored).not.toContain(token);
    expect(rawStored).not.toContain("\\t");
    expect(rawStored).not.toContain("\\r");
    expect(rawStored).not.toContain("\\n");
    for (const id of [
      "builtin-slack",
      "builtin-discord",
      "builtin-jira",
      "builtin-generic_webhook",
    ]) {
      expect(saved.connectors.find((c) => c.id === id)!.endpointUrl, id).toBe("");
    }

    // Tamper stored JSON directly and verify loadConnectorsConfig scrubs all control-char URLs.
    const tampered = JSON.parse(rawStored);
    tampered.connectors.find((c: { id: string }) => c.id === "builtin-slack").endpointUrl =
      tabDotUrl;
    tampered.connectors.find((c: { id: string }) => c.id === "builtin-discord").endpointUrl =
      crDotUrl;
    tampered.connectors.find((c: { id: string }) => c.id === "builtin-jira").endpointUrl =
      lfDotUrl;
    tampered.connectors.find((c: { id: string }) => c.id === "builtin-generic_webhook").endpointUrl =
      tokenTabDotUrl;
    mem.store.set(CONNECTORS_STORAGE_KEY, JSON.stringify(tampered));

    const loaded = loadConnectorsConfig(mem);
    for (const id of [
      "builtin-slack",
      "builtin-discord",
      "builtin-jira",
      "builtin-generic_webhook",
    ]) {
      expect(loaded.find((c) => c.id === id)!.endpointUrl, id).toBe("");
    }
  });
});

describe("redaction preview and SSR rendering", () => {
  it("redacts raw secrets and URL credentials in preview envelopes", () => {
    const text = `token=${FAKE_OPENAI} aws=${FAKE_AKIA} ${FAKE_BEARER} hex=${FAKE_HEX32} url=https://u:p@host.test/a`;
    const { redacted, count } = redactText(text);
    expect(count).toBeGreaterThanOrEqual(5);
    expect(redacted).toContain(REDACTED_MARKER);
    expect(redacted).not.toContain(FAKE_OPENAI);
    expect(redacted).not.toContain(FAKE_AKIA);
    expect(redacted).not.toContain(FAKE_HEX32);
    expect(redacted).not.toContain("u:p@");

    const slack = createDefaultConnectors()[0];
    const env = buildPreviewEnvelope(slack, text);
    expect(env.redactPayloads).toBe(true);
    expect(env.previewSummary).not.toContain(FAKE_OPENAI);
  });

  it("renders all 7 providers, locked redaction checkbox, and sticky bar state", () => {
    const cleanHtml = renderToStaticMarkup(
      <ConnectorsView
        state={fresh()}
        dispatch={() => {}}
        samplePayload=""
        onSamplePayload={() => {}}
        onApply={() => {}}
      />,
    );
    for (const name of [
      "Slack",
      "Discord",
      "Telegram",
      "Generic Webhook",
      "Jira",
      "Linear",
      "GitHub Issues",
    ]) {
      expect(cleanHtml).toContain(name);
    }
    expect(cleanHtml).toContain("0 / 7 enabled");
    expect(cleanHtml).toContain("Redact payloads: Locked ON");
    expect(cleanHtml).toContain("No changes");

    const expanded = run(
      fresh(),
      { type: "patch", id: "builtin-slack", patch: { credentialEnv: "FW_SLACK_WEBHOOK_ENV" } },
      { type: "toggleExpand", id: "builtin-slack" },
    );
    const expandedHtml = renderToStaticMarkup(
      <ConnectorsView
        state={expanded}
        dispatch={() => {}}
        samplePayload={`Alert with ${FAKE_GHP}`}
        onSamplePayload={() => {}}
        onApply={() => {}}
      />,
    );
    expect(expandedHtml).toContain("Unsaved changes");
    expect(expandedHtml).toContain("Redact payloads before egress (locked ON)");
    expect(expandedHtml).toContain("disabled=\"\"");
    expect(expandedHtml.replace(/<textarea[^>]*>[^<]*<\/textarea>/g, "")).not.toContain(FAKE_GHP);

    const panelHtml = renderToStaticMarkup(<ConnectorsPanel storage={makeMemoryStorage()} />);
    expect(panelHtml).toContain("External Connectors");
  });
});
