import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => false, invoke: vi.fn() }));

import type { LoadState } from "./App";
import { OFFLINE } from "./api";
import { DEMO_PROVIDERS_PACING, DEMO_REGISTRY, DEMO_SNAPSHOT } from "./demo";
import { applyPacingLocal, changePacing, PACING_MODES } from "./providersPacing";
import { ProvidersPacing } from "./ProvidersPacingPanel";
import type { MeterRow, ProvidersPacingView } from "./types";

const demo: LoadState<ProvidersPacingView> = { data: DEMO_PROVIDERS_PACING, offline: OFFLINE.message, error: null, errorCode: null };
const meters: MeterRow[] = [
  { name: "Claude", source: "claude", five_hour: 92, week: 60, resets_at: null, as_of: null, live: true, note: null },
];

function render(loaded: LoadState<ProvidersPacingView> | null, extra: Partial<Parameters<typeof ProvidersPacing>[0]> = {}) {
  return renderToStaticMarkup(<ProvidersPacing loaded={loaded} meters={meters} onSetMode={() => undefined} {...extra} />);
}

function countMatches(html: string, needle: string): number {
  return html.split(needle).length - 1;
}

describe("ProvidersPacing panel", () => {
  it("shows loading before anything arrives", () => {
    expect(render(null)).toContain("Loading…");
  });

  it("renders demo providers with masked key references and a session note", () => {
    const html = render(demo);
    expect(html).toContain("Demo data.");
    expect(html).toContain("Providers &amp; Pacing");
    for (const p of Object.values(DEMO_REGISTRY.providers)) expect(html).toContain(p.display_name ?? p.id);
    expect(html).toContain("$OPENROUTER_API_KEY · set");
    expect(html).toContain("$MINIMAX_API_KEY · not set");
    expect(html).toContain("Subscription sign-in (no key)");
    expect(html).toContain("Unmetered (local compute)");
    expect(html).toContain("config.json is not changed");
    expect(html).toContain("$150 monthly cap · spend not tracked");
  });

  it("renders one radiogroup with all supported pacing modes per provider with the active mode checked", () => {
    const html = render(demo);
    const providerCount = DEMO_PROVIDERS_PACING.pacing.length;
    expect(countMatches(html, 'role="radiogroup"')).toBe(providerCount);
    expect(countMatches(html, 'role="radio"')).toBe(providerCount * PACING_MODES.length);
    expect(countMatches(html, 'aria-checked="true"')).toBe(providerCount);
    // OpenRouter's config.json burn flag shows as Burn.
    expect(html).toMatch(/data-provider="openrouter"[\s\S]*?aria-checked="true"[^>]*>Burn</);
  });

  it("shows cap readouts against the mapped live meter", () => {
    const html = render(demo);
    expect(html).toContain("60% of 99% cap · 39% headroom");
    expect(html).toContain("cap-near");
    expect(html).toContain("92% of 95% cap · 3% headroom");
  });

  it("shows an unknown usage readout when no meter is mapped or meter is stale, never 0", () => {
    const html = render(demo, { meters: null });
    expect(html).toContain("Cap 99% · usage ?");
    expect(html).not.toContain("0% of 99%");
    const staleHtml = render(demo, {
      meters: [{ name: "Claude", source: "claude", five_hour: 92, week: 60, resets_at: null, as_of: null, live: false, note: "stale" }],
    });
    expect(staleHtml).toContain("Cap 99% · usage ?");
    expect(staleHtml).not.toContain("60% of 99%");
  });

  it("notes a session preview override against the configured mode", () => {
    const held = applyPacingLocal(DEMO_PROVIDERS_PACING, "anthropic", "hold");
    const html = render({ ...demo, data: held });
    expect(html).toContain("Demo override (not saved); config.json says Normal.");
    expect(html).not.toContain("not yet applied to dispatch");
  });

  it("describes a daemon-persisted override as saved, with no demo wording", () => {
    const held = { ...applyPacingLocal(DEMO_PROVIDERS_PACING, "anthropic", "hold"), overrides_persisted: true };
    const html = render({ data: held, offline: null, error: null, errorCode: null });
    expect(html).toContain("Saved pacing override; config.json says Normal.");
    expect(html).not.toContain("Demo data: pacing changes stay in this window");
    expect(html).not.toContain("not yet applied to dispatch");
  });

  it("disables the toggles while a change is pending", () => {
    const html = render(demo, { pendingId: "anthropic" });
    expect(html).toContain("Applying…");
    expect(countMatches(html, 'disabled=""')).toBe(DEMO_PROVIDERS_PACING.pacing.length * PACING_MODES.length);
  });

  it("fails closed with an alert listing errors when the registry is blocked", () => {
    const blocked: ProvidersPacingView = {
      registry: {
        ...DEMO_REGISTRY, ok: false, source: "present", providers: {},
        errors: [{ code: "forbidden_secret_field", path: "providers.openrouter.api_key", message: "Use api_key_env instead." }],
      },
      pacing: [],
      overrides_persisted: false,
    };
    const html = render({ data: blocked, offline: null, error: null, errorCode: null });
    expect(html).toContain('role="alert"');
    expect(html).toContain("Provider registry blocked.");
    expect(html).toContain("providers.openrouter.api_key");
    expect(html).not.toContain('role="radio"');
  });

  it("flags config-fallback pacing as unverified instead of presenting it as the effective mode", () => {
    const verified = render({ data: { ...DEMO_PROVIDERS_PACING, overrides_persisted: true }, offline: null, error: null, errorCode: null });
    expect(verified).not.toContain("unverified");
    const degraded = render({
      data: { ...DEMO_PROVIDERS_PACING, overrides_persisted: true, effective_verified: false }, offline: null, error: null, errorCode: null,
    });
    expect(degraded).toContain("Could not read the daemon&#x27;s effective pacing");
    expect(degraded).toContain("unverified");
  });

  it("tells a missing config.json apart from an empty registry", () => {
    const empty = (source: string): LoadState<ProvidersPacingView> => ({
      data: { registry: { ...DEMO_REGISTRY, source, providers: {} }, pacing: [], overrides_persisted: false },
      offline: null, error: null, errorCode: null,
    });
    expect(render(empty("missing"))).toContain("No config.json yet");
    expect(render(empty("present"))).toContain("No providers are registered in config.json.");
  });

  it("shows live load errors and keeps the last live view", () => {
    const html = render({ data: DEMO_PROVIDERS_PACING, offline: null, error: "The config file could not be read.", errorCode: "config_unreadable" });
    expect(html).toContain("Refresh failed.");
    expect(html).toContain("Showing last live provider registry.");
    const none = render({ data: null, offline: null, error: "The config file could not be read.", errorCode: "config_unreadable" });
    expect(none).toContain("Could not load provider registry.");
  });

  it("shows a refused pacing change", async () => {
    const { actionError } = await changePacing(demo, "unknown", "hold", true);
    const html = render(demo, { actionError });
    expect(html).toContain("Pacing not changed. That provider is not in the provider registry.");
  });

  it("uses the demo snapshot meters type-compatibly", () => {
    expect(render(demo, { meters: DEMO_SNAPSHOT.meters })).toContain("Anthropic Subscription");
  });
});
