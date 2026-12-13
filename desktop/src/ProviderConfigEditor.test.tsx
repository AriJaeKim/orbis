import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import { emptyDraft, looksLikeRawSecret, rejectionKey, validateConfig, type EditorState, type ProviderDraft } from "./providerConfig";
import { ProviderConfigEditor, ProviderConfigEditorView } from "./ProviderConfigEditor";

const valid: ProviderDraft = {
  ...emptyDraft(), id: "openrouter", display_name: "OpenRouter", api_key_env: "OPENROUTER_API_KEY",
  base_url: "https://openrouter.example/api/v1", weekly_cap_pct: "90",
};

function view(state: EditorState, extra: { onCopy?: () => void; copy?: "idle" | "copied" | "failed" } = {}) {
  return renderToStaticMarkup(
    <ProviderConfigEditorView state={state} dispatch={() => undefined} validation={validateConfig(state.drafts)} {...extra} />,
  );
}

const count = (html: string, needle: string) => html.split(needle).length - 1;

describe("ProviderConfigEditor", () => {
  it("starts empty with an add button and no preview", () => {
    const html = renderToStaticMarkup(<ProviderConfigEditor />);
    expect(html).toContain("Provider config editor");
    expect(html).toContain("Add provider");
    expect(html).toContain("No draft providers.");
    expect(html).not.toContain("config.json preview");
    expect(html).not.toContain('role="alert"');
  });

  it("labels every control and links it to its hint", () => {
    const html = renderToStaticMarkup(<ProviderConfigEditor initialDrafts={[valid]} />);
    const ids = [...html.matchAll(/<label for="([^"]+)"/g)].map((m) => m[1]);
    expect(ids).toHaveLength(9);
    for (const id of ids) {
      expect(html).toContain(`id="${id}"`);
      expect(html).toMatch(new RegExp(`id="${id}"[^>]*aria-describedby="${id}-hint"|aria-describedby="${id}-hint"[^>]*id="${id}"`));
      expect(html).toContain(`id="${id}-hint"`);
    }
    expect(count(html, 'aria-invalid="true"')).toBe(0);
    expect(html).toMatch(/<section[^>]*aria-labelledby="[^"]+"/);
    expect(html).toContain('aria-label="Remove OpenRouter"');
  });

  it("shows a valid entry's redacted preview with a copy button and polite status", () => {
    const html = view({ drafts: [valid], rejected: [] }, { onCopy: () => undefined, copy: "copied" });
    expect(html).toContain("config.json preview (draft only, not applied)");
    expect(html).toContain("&quot;api_key_env&quot;: &quot;OPENROUTER_API_KEY&quot;");
    expect(html).toContain("&quot;auth_mode&quot;: &quot;api_key&quot;");
    expect(html).toContain("Copy snippet");
    expect(html).toMatch(/role="status" aria-live="polite"[^>]*> Copied\./);
  });

  it("marks invalid fields with aria-invalid and an error description, and withholds the preview", () => {
    const html = view({ drafts: [{ ...valid, weekly_cap_pct: "150", base_url: "http://openrouter.example" }], rejected: [] });
    expect(count(html, 'aria-invalid="true"')).toBe(3); // two fields + the fieldset
    expect(html).toMatch(/aria-describedby="[^"]+-weekly_cap_pct-err"/);
    expect(html).toContain("Weekly cap % must be a number above 0 and at most 100");
    expect(html).toContain("No preview while 2 problems remain.");
    expect(html).not.toContain("Copy snippet");
  });

  it("raises an assertive alert banner when a raw key was discarded", () => {
    const state: EditorState = { drafts: [{ ...valid, api_key_env: "" }], rejected: [rejectionKey(0, "api_key_env")] };
    const html = view(state);
    expect(html).toContain('role="alert"');
    expect(html).toContain('aria-live="assertive"');
    expect(html).toContain("Raw secret rejected.");
    expect(html).toContain("Provider 1: API key env var");
    expect(html).toContain("Raw secret discarded.");
    expect(html).toMatch(/aria-invalid="true"[^>]*aria-describedby="[^"]+-api_key_env-err"/);
    expect(html).toContain("Dismiss");
  });

  it("singular problem text and no secret in any rendered output", () => {
    const html = view({ drafts: [{ ...valid, api_key_env: "" }], rejected: [] });
    expect(html).toContain("No preview while 1 problem remains.");
    expect(looksLikeRawSecret(html)).toBe(false);
  });
});
