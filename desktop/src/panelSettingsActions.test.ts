import { describe, expect, it, vi } from "vitest";
import { createDefaultConnectors, MAX_CONNECTORS, saveConnectorsConfig } from "./components/connectors/connectorsModel";
import { createDefaultRules } from "./components/pretool-settings/preToolSettingsModel";
import type { Json } from "./panelS4Feeds";
import {
  loadDaemonConnectors, loadPreToolRules, refuseUnloadedSave, saveDaemonConnectors, savePreToolRules, SETTINGS_ROUTES,
} from "./panelSettingsActions";
import { WIRING_ROUTES } from "./panelWiringActions";

type Call = [method: string, route: string, body?: Json];
function fakeDaemon(reply: (method: string, route: string, body?: Json) => unknown) {
  const calls: Call[] = [];
  const read = vi.fn(async (method: string, route: string, body?: Json) => {
    calls.push([method, route, body]);
    return reply(method, route, body) as Json;
  });
  return { read, calls };
}
const missingRoute = () => fakeDaemon(() => { throw new Error("daemon 404"); });
const echo = (key: string) => fakeDaemon((_m, _r, body) => ({ schema_version: 1, ok: true, [key]: (body as Record<string, Json>)[key] }));

describe("apply after a failed or pending load", () => {
  it("refuses without sending anything", async () => {
    const refuse = refuseUnloadedSave("Connectors");
    expect(await refuse()).toEqual({ ok: false, message: expect.stringMatching(/did not load from the daemon\. Nothing was sent/) });
  });
});

describe("settings and hook routes", () => {
  it("uses the /v1 daemon routes", () => {
    expect(SETTINGS_ROUTES).toEqual({ connectors: "/v1/connectors", pretoolRules: "/v1/hooks/pretool-rules" });
    expect([WIRING_ROUTES.hooksSafety, WIRING_ROUTES.guardPreview, WIRING_ROUTES.guardRules])
      .toEqual(["/v1/hooks/safety", "/v1/hooks/guard-preview", "/v1/hooks/guard-rules"]);
  });
});

describe("daemon connectors", () => {
  const slack = { ...createDefaultConnectors()[0], enabled: true, credentialEnv: "FW_SLACK_ENV", target: "#ops" };

  it("loads entries through the local sanitizer, so no connector is enabled without an env var name", async () => {
    const { read, calls } = fakeDaemon(() => ({
      schema_version: 1,
      connectors: [
        { id: "builtin-slack", providerId: "slack", enabled: true, credentialEnv: "", label: "Slack" },
        { id: "custom-jira-x", providerId: "jira", enabled: true, credentialEnv: "FW_JIRA", label: "X", redactPayloads: false },
      ],
    }));
    const loaded = await loadDaemonConnectors(read);
    expect(calls).toEqual([["GET", "/v1/connectors", undefined]]);
    expect(loaded.find((c) => c.id === "builtin-slack")?.enabled).toBe(false);
    expect(loaded.find((c) => c.id === "custom-jira-x")).toMatchObject({ enabled: true, redactPayloads: true, builtin: false });
    await expect(loadDaemonConnectors(fakeDaemon(() => ({ schema_version: 1 })).read)).rejects.toThrow(/Invalid/);
  });

  it("saves the sanitized entries and succeeds only on an exact echo", async () => {
    const ok = echo("connectors");
    expect(await saveDaemonConnectors([slack], ok.read)).toEqual({ ok: true, message: "Saved to the daemon." });
    expect(ok.calls[0]).toEqual(["PUT", "/v1/connectors", { connectors: saveConnectorsConfig([slack], null).connectors }]);
    const changed = fakeDaemon((_m, _r, body) => {
      const [entry] = (body as { connectors: Record<string, Json>[] }).connectors;
      return { ok: true, connectors: [{ ...entry, enabled: false }] };
    });
    expect((await saveDaemonConnectors([slack], changed.read)).ok).toBe(false);
    expect((await saveDaemonConnectors([slack], fakeDaemon(() => ({ ok: false })).read)).ok).toBe(false);
  });

  it("fails closed when the daemon does not serve the route", async () => {
    expect(await saveDaemonConnectors([slack], missingRoute().read))
      .toEqual({ ok: false, message: "The daemon could not save connectors. Changes are not saved." });
    await expect(loadDaemonConnectors(missingRoute().read)).rejects.toThrow();
  });

  const customs = (n: number) => Array.from({ length: n }, (_, i) => ({
    id: `custom-jira-${i}`, providerId: "jira", kind: "work_tracker", builtin: false, label: `Jira ${i}`, enabled: false,
    requireHumanApproval: true, redactPayloads: true, credentialEnv: "", target: "", endpointUrl: "",
  }));

  it("keeps all 32 custom connectors the daemon holds and round-trips them with zero loss", async () => {
    const stored = customs(MAX_CONNECTORS);
    const loaded = await loadDaemonConnectors(fakeDaemon(() => ({ schema_version: 1, connectors: stored })).read);
    expect(loaded).toHaveLength(MAX_CONNECTORS);
    expect(loaded.map((c) => c.id)).toEqual(stored.map((c) => c.id));
    const { read, calls } = echo("connectors");
    expect(await saveDaemonConnectors(loaded, read)).toEqual({ ok: true, message: "Saved to the daemon." });
    expect((calls[0][2] as { connectors: { id: string }[] }).connectors.map((c) => c.id)).toEqual(stored.map((c) => c.id));
  });

  it("fills built-in defaults only while room remains under the cap", async () => {
    const loaded = await loadDaemonConnectors(fakeDaemon(() => ({ schema_version: 1, connectors: customs(MAX_CONNECTORS - 2) })).read);
    expect(loaded).toHaveLength(MAX_CONNECTORS);
    expect(loaded.filter((c) => c.builtin)).toHaveLength(2);
    expect(loaded.filter((c) => !c.builtin)).toHaveLength(MAX_CONNECTORS - 2);
  });

  it("refuses an over-cap, duplicate or partly unreadable daemon list instead of trimming it", async () => {
    const reply = (connectors: unknown[]) => fakeDaemon(() => ({ schema_version: 1, connectors })).read;
    await expect(loadDaemonConnectors(reply(customs(MAX_CONNECTORS + 1)))).rejects.toThrow(/Invalid/);
    const [one] = customs(1);
    await expect(loadDaemonConnectors(reply([one, one]))).rejects.toThrow(/Invalid/);
    await expect(loadDaemonConnectors(reply([one, { ...one, id: "custom-smtp", providerId: "smtp" }]))).rejects.toThrow(/Invalid/);
  });

  it("rejects more than 32 connectors on save instead of silently slicing them", async () => {
    const tooMany = [...createDefaultConnectors(), ...customs(MAX_CONNECTORS)] as never[];
    const { read, calls } = echo("connectors");
    const result = await saveDaemonConnectors(tooMany, read);
    expect(result.ok).toBe(false);
    expect(result.message).toMatch(/at most 32 connectors/);
    expect(calls).toHaveLength(0);
  });

  it("never sends a field that looks like a secret", async () => {
    const secret = ["xoxb", "1234567890", "abcdefghijklmnopqrstuv"].join("-");
    const { read, calls } = echo("connectors");
    await saveDaemonConnectors([{ ...slack, target: secret, endpointUrl: `https://${secret}.example.test/x` }], read);
    expect(calls).toHaveLength(1);
    expect(JSON.stringify(calls[0][2])).not.toContain(secret);
  });
});

describe("daemon pre-tool rules", () => {
  const rules = createDefaultRules();

  it("loads valid rules, falls back to the defaults on an empty list and refuses malformed rules", async () => {
    const custom = { ...rules[0], id: "custom-no-curl", builtin: false, label: "No curl" };
    expect(await loadPreToolRules(fakeDaemon(() => ({ rules: [custom] })).read)).toEqual([custom]);
    expect(await loadPreToolRules(fakeDaemon(() => ({ rules: [] })).read)).toEqual(createDefaultRules());
    for (const bad of [
      [{ ...rules[0], extra: 1 }],
      [{ ...rules[0], id: "custom-x" }],
      [{ ...rules[0], action: "allow" }],
      [{ ...rules[0], timeoutMs: 99 }],
      [{ ...rules[0], patterns: [" "] }],
      [rules[0], rules[0]],
    ]) {
      await expect(loadPreToolRules(fakeDaemon(() => ({ rules: bad })).read)).rejects.toThrow(/Invalid/);
    }
    await expect(loadPreToolRules(missingRoute().read)).rejects.toThrow();
  });

  it("saves rules and succeeds only when the daemon echoes them", async () => {
    const ok = echo("rules");
    expect(await savePreToolRules(rules, ok.read)).toEqual({ ok: true, message: "Saved to the daemon." });
    expect(ok.calls[0]).toEqual(["PUT", "/v1/hooks/pretool-rules", { rules }]);
    const changed = fakeDaemon(() => ({ ok: true, rules: [{ ...rules[0], enabled: !rules[0].enabled }, ...rules.slice(1)] }));
    expect((await savePreToolRules(rules, changed.read)).ok).toBe(false);
    expect(await savePreToolRules(rules, missingRoute().read))
      .toEqual({ ok: false, message: "The daemon could not save the rules. Changes are not saved." });
  });

  it("refuses rules outside the saved limits without calling the daemon", async () => {
    const { read } = missingRoute();
    const result = await savePreToolRules([{ ...rules[0], label: "x".repeat(121) }], read);
    expect(result.ok).toBe(false);
    expect(result.message).toMatch(/Nothing was sent/);
    expect(read).not.toHaveBeenCalled();
  });
});
