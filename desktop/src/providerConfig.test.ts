import { describe, expect, it } from "vitest";

import {
  buildPreview, editorReducer, emptyDraft, looksLikeLocalPath, looksLikeRawSecret, rejectionKey, validateConfig,
  validateDraft, type EditorState, type ProviderDraft,
} from "./providerConfig";

const byok = (over: Partial<ProviderDraft> = {}): ProviderDraft => ({
  ...emptyDraft(),
  id: "openrouter",
  display_name: "OpenRouter",
  auth_mode: "byok",
  protocol: "openai",
  api_key_env: "OPENROUTER_API_KEY",
  base_url: "https://openrouter.example/api/v1",
  burn_policy: "higher_effort",
  weekly_cap_pct: "90",
  five_hour_cap_pct: "95.5",
  ...over,
});
const byoSub = (over: Partial<ProviderDraft> = {}): ProviderDraft => ({
  ...emptyDraft(), id: "claude-sub", display_name: "Claude Subscription", auth_mode: "byo_sub", protocol: "cli",
  burn_policy: "highest", weekly_cap_pct: "99", ...over,
});
const local = (over: Partial<ProviderDraft> = {}): ProviderDraft => ({
  ...emptyDraft(), id: "lmstudio", auth_mode: "local", protocol: "openai", base_url: "http://127.0.0.1:1234/v1", ...over,
});

const codes = (d: ProviderDraft) => validateDraft(d).errors.map((e) => `${e.field}:${e.code}`);

// Fake credential shapes, built so no literal key sits in source.
const RAW_KEYS = [
  "sk-" + "a1B2c3D4e5F6g7H8i9J0",
  "sk-ant-" + "api03-abcdefghijklmnopqrstuvwxyz",
  "sk-proj-" + "abcdefghijklmnop",
  "AIza" + "SyA1234567890abcdefghij",
  "ghp_" + "abcdefghijklmnopqrstuvwxyz0123",
  "github_pat_" + "11ABCDEFG0123456789_abcdef",
  "xoxb-" + "1234567890-abcdef",
  "AKIA" + "IOSFODNN7EXAMPLE",
  "Bearer " + "abc.def",
  "bearer " + "xyz",
  "eyJ" + "hbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0",
  "OPENAI_API_KEY=" + "abc",
  "hf_" + "abcdefghijklmnopqrstu",
  "sk-" + "abc",
];

describe("looksLikeRawSecret", () => {
  it("flags every raw key shape in the env-var-name field", () => {
    for (const k of RAW_KEYS) expect(looksLikeRawSecret(k, true), k.slice(0, 6)).toBe(true);
  });

  it("passes plain environment variable names", () => {
    for (const n of ["OPENAI_API_KEY", "ANTHROPIC_API_KEY", "HF_TOKEN", "MY_PROVIDER_KEY_2", "SK_NAME"]) {
      expect(looksLikeRawSecret(n, true), n).toBe(false);
    }
  });

  it("matches key prefixes only at word starts, like providers.rs", () => {
    expect(looksLikeRawSecret("Task-aligned-higher-effort-model")).toBe(false);
    expect(looksLikeRawSecret("Desk-" + "abcdefghijklmnopqrstuvwxyz")).toBe(false);
    expect(looksLikeRawSecret("key " + "sk-" + "abcdefghijklmnop")).toBe(true);
  });

  it("detects machine-local paths", () => {
    for (const p of ["C:\\Users\\example\\key.txt", "D:/keys", "~/secrets", "/home/example/x", "/Users/example/x", "file:///etc/x"]) {
      expect(looksLikeLocalPath(p), p).toBe(true);
    }
    expect(looksLikeLocalPath("OpenAI / Codex")).toBe(false);
  });
});

describe("validateDraft", () => {
  it("accepts a BYOK entry and maps it to config.json names", () => {
    const r = validateDraft(byok());
    expect(r.errors).toEqual([]);
    expect(r.entry).toEqual({
      id: "openrouter", display_name: "OpenRouter", auth_mode: "api_key", protocol: "openai",
      base_url: "https://openrouter.example/api/v1", api_key_env: "OPENROUTER_API_KEY", burn_model_policy: "higher_effort",
      weekly_pct: 90, five_hour_pct: 95.5,
    });
  });

  it("accepts a BYO-sub entry with no key and no URL", () => {
    const r = validateDraft(byoSub());
    expect(r.errors).toEqual([]);
    expect(r.entry).toMatchObject({ auth_mode: "subscription", api_key_env: null, base_url: null, weekly_pct: 99, five_hour_pct: null });
  });

  it("accepts local loopback endpoints, with or without a key name", () => {
    for (const url of ["http://127.0.0.1:1234/v1", "http://localhost:11434", "https://[::1]:8443/v1"]) {
      expect(codes(local({ base_url: url })), url).toEqual([]);
    }
    expect(codes(local({ api_key_env: "LOCAL_KEY" }))).toEqual([]);
    expect(validateDraft(local({ base_url: "http://localhost:11434" })).entry?.base_url).toBe("http://localhost:11434");
  });

  it("rejects raw API keys in api_key_env without echoing them", () => {
    for (const k of RAW_KEYS) {
      const r = validateDraft(byok({ api_key_env: k }));
      expect(r.entry).toBeNull();
      expect(r.errors.map((e) => e.code)).toContain("embedded_secret");
      for (const e of r.errors) expect(e.message).not.toContain(k);
    }
  });

  it("rejects malformed env-var names", () => {
    for (const n of ["openai_api_key", "1KEY", "MY-KEY", "MY KEY", "K", "$OPENAI_API_KEY"]) {
      expect(codes(byok({ api_key_env: n })), n).toEqual(["api_key_env:invalid_api_key_env"]);
    }
  });

  it("requires a key name for BYOK and forbids one for BYO-sub", () => {
    expect(codes(byok({ api_key_env: "" }))).toEqual(["api_key_env:missing_api_key_env"]);
    expect(codes(byoSub({ api_key_env: "CLAUDE_KEY" }))).toEqual(["api_key_env:unexpected_api_key_env"]);
  });

  it("rejects invalid caps", () => {
    for (const v of ["0", "-5", "100.5", "abc", "1e2", "NaN", "Infinity", "0.00001"]) {
      expect(codes(byok({ weekly_cap_pct: v })), v).toEqual(["weekly_cap_pct:invalid_cap_value"]);
      expect(codes(byok({ five_hour_cap_pct: v })), v).toEqual(["five_hour_cap_pct:invalid_cap_value"]);
    }
    expect(codes(byok({ weekly_cap_pct: "100", five_hour_cap_pct: " " }))).toEqual([]);
  });

  it("rejects invalid or unsafe base URLs", () => {
    const bad: Array<[Partial<ProviderDraft>, string]> = [
      [{ base_url: "http://openrouter.example/v1" }, "invalid_base_url"],
      [{ base_url: "ftp://openrouter.example" }, "invalid_base_url"],
      [{ base_url: "file:///C:/keys" }, "invalid_base_url"],
      [{ base_url: "not a url" }, "invalid_base_url"],
      [{ base_url: "openrouter.example/v1" }, "invalid_base_url"],
      [{ base_url: "https://openrouter.example/v1?key=abc" }, "embedded_secret"],
      [{ base_url: "https://openrouter.example/v1?model=x" }, "invalid_base_url"],
      [{ base_url: "https://openrouter.example/v1#frag" }, "invalid_base_url"],
      [{ base_url: "https://user:pw@openrouter.example/v1" }, "embedded_secret"],
      [{ base_url: "https://openrouter.example/" + "sk-" + "abcdefghijklmnop" }, "embedded_secret"],
      [{ base_url: "https://0.0.0.0/v1" }, "invalid_base_url"],
      [{ base_url: "https://a.example\\v1" }, "invalid_base_url"],
    ];
    for (const [over, code] of bad) expect(codes(byok(over)), over.base_url).toEqual([`base_url:${code}`]);
    expect(codes(local({ base_url: "" }))).toEqual(["base_url:missing_base_url"]);
    expect(codes(local({ base_url: "http://" + "192.168.1.5:1234/v1" }))).toEqual(["base_url:invalid_base_url"]);
    expect(codes(local({ base_url: "http://lmstudio.example/v1" }))).toEqual(["base_url:invalid_base_url"]);
  });

  it("rejects bad IDs, secret-shaped or path-shaped display names, and a CLI protocol outside BYO-sub", () => {
    expect(codes(byok({ id: "" }))).toEqual(["id:missing_id"]);
    expect(codes(byok({ id: "Open Router" }))).toEqual(["id:invalid_id"]);
    expect(codes(byok({ id: "sk-" + "abcdef" }))).toEqual(["id:embedded_secret"]);
    expect(codes(byok({ display_name: "My " + "sk-" + "abcdefghijklmnop" }))).toEqual(["display_name:embedded_secret"]);
    expect(codes(byok({ display_name: "C:\\Users\\example\\provider" }))).toEqual(["display_name:local_path"]);
    expect(codes(byok({ protocol: "cli" }))).toEqual(["protocol:invalid_protocol"]);
  });
});

describe("validateConfig and preview", () => {
  it("builds a deterministic, sorted snippet with nulls omitted", () => {
    const a = validateConfig([local(), byok(), byoSub()]);
    const b = validateConfig([byoSub(), local(), byok()]);
    expect(a.errorCount).toBe(0);
    expect(a.preview).not.toBeNull();
    expect(a.preview).toBe(b.preview);
    const parsed = JSON.parse(a.preview!);
    expect(Object.keys(parsed.providers)).toEqual(["claude-sub", "lmstudio", "openrouter"]);
    expect(Object.keys(parsed.providers.openrouter)).toEqual([
      "schema_version", "enabled", "display_name", "auth_mode", "protocol", "base_url", "api_key_env", "burn_model_policy", "caps",
    ]);
    expect(parsed.providers.openrouter.caps).toEqual({ weekly_pct: 90, five_hour_pct: 95.5 });
    expect(parsed.providers["claude-sub"]).toEqual({
      schema_version: 1, enabled: true, display_name: "Claude Subscription", auth_mode: "subscription", protocol: "cli",
      burn_model_policy: "highest", caps: { weekly_pct: 99 },
    });
    expect("caps" in parsed.providers.lmstudio).toBe(false);
  });

  it("never carries a raw secret or a local path in the preview", () => {
    const { preview } = validateConfig([byok(), byoSub(), local()]);
    expect(looksLikeRawSecret(preview!)).toBe(false);
    expect(looksLikeLocalPath(preview!)).toBe(false);
    for (const k of RAW_KEYS) expect(preview).not.toContain(k);
  });

  it("fails closed: one invalid entry or a duplicate ID means no preview", () => {
    const bad = validateConfig([byok(), local({ base_url: "http://" + "10.0.0.2/v1" })]);
    expect(bad.preview).toBeNull();
    expect(bad.errorCount).toBe(1);
    const dup = validateConfig([byok(), byok({ display_name: "Second" })]);
    expect(dup.preview).toBeNull();
    expect(dup.results[1].errors.map((e) => e.code)).toEqual(["duplicate_id"]);
    expect(validateConfig([]).preview).toBeNull();
  });

  it("buildPreview refuses text that would carry a secret and allows quoted display names", () => {
    const entry = validateDraft(byok()).entry!;
    const quoted = validateConfig([byok({ display_name: 'My "fast" model' })]);
    expect(quoted.errorCount).toBe(0);
    expect(quoted.preview).not.toBeNull();
    expect(JSON.parse(quoted.preview!).providers.openrouter.display_name).toBe('My "fast" model');
    expect(looksLikeRawSecret("AKIAABCDEFGHIJKLMNOPQ")).toBe(false);
    expect(buildPreview([{ ...entry, display_name: "Bearer x", id: "z" }])).toBeNull();
    expect(buildPreview([{ ...entry, display_name: "sk-" + "abcdefghijklmnop" }])).toBeNull();
    expect(buildPreview([{ ...entry, display_name: "C:\\keys" }])).toBeNull();
  });
});

describe("editorReducer", () => {
  const start: EditorState = { drafts: [emptyDraft()], rejected: [] };

  it("adds, edits and removes drafts", () => {
    let s = editorReducer(start, { type: "add" });
    expect(s.drafts).toHaveLength(2);
    s = editorReducer(s, { type: "edit", index: 1, field: "api_key_env", value: "OPENAI_API_KEY" });
    expect(s.drafts[1].api_key_env).toBe("OPENAI_API_KEY");
    s = editorReducer(s, { type: "remove", index: 0 });
    expect(s.drafts).toHaveLength(1);
    expect(s.drafts[0].api_key_env).toBe("OPENAI_API_KEY");
    expect(editorReducer(s, { type: "edit", index: 9, field: "id", value: "x" })).toBe(s);
  });

  it("discards a pasted raw key instead of storing it, and clears the flag on a clean edit", () => {
    const key = "sk-ant-" + "api03-abcdefghijklmnopqrstuvwxyz";
    let s = editorReducer(start, { type: "edit", index: 0, field: "api_key_env", value: key });
    expect(s.drafts[0].api_key_env).toBe("");
    expect(s.rejected).toEqual([rejectionKey(0, "api_key_env")]);
    expect(JSON.stringify(s)).not.toContain(key);
    s = editorReducer(s, { type: "edit", index: 0, field: "base_url", value: "https://x.example/" + key });
    expect(s.drafts[0].base_url).toBe("");
    expect(s.rejected).toHaveLength(2);
    s = editorReducer(s, { type: "edit", index: 0, field: "api_key_env", value: "ANTHROPIC_API_KEY" });
    expect(s.rejected).toEqual([rejectionKey(0, "base_url")]);
    expect(editorReducer(s, { type: "dismiss" }).rejected).toEqual([]);
  });

  it("does not run the guard on closed-choice fields", () => {
    const s = editorReducer(start, { type: "edit", index: 0, field: "auth_mode", value: "local" });
    expect(s.drafts[0].auth_mode).toBe("local");
    expect(s.rejected).toEqual([]);
  });
});
