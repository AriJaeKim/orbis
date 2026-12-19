import { expect, it } from "vitest";
import { delegateFields, delegateTargets } from "./delegateTargets";
import { providerFromDaemon } from "./daemonPersistence";

it("offers configured text endpoints, blocks executable-only records and keeps built-ins unique", () => {
  const records = ["studio", "raw_cli", "agy"].map((id, i) => providerFromDaemon({
    id, display_name: id, default_model: "tiny", base_url: i ? "" : "http://127.0.0.1:7000",
  })!);
  const choices = delegateTargets(records);
  expect(choices.filter(t => t.provider === "agy")).toHaveLength(1);
  expect(choices.find(t => t.provider === "raw_cli")?.disabled).toBe(true);
  for (const provider of ["studio", "qwen4", "bonsai", "colab"]) {
    expect(delegateFields(choices.find(t => t.provider === provider)!)).toEqual({
      provider, model: provider === "studio" ? "tiny" : "auto", text_only: true, permission_mode: "read_only",
    });
  }
});

it("reserves built-in aliases, including aliases hidden from the picker", () => {
  const aliases = ["anthropic", "openai", "gemini", "antigravity", "agy", "claude", "codex", "qwen4", "bonsai", "colab", "auto"];
  const saved = aliases.map(id => providerFromDaemon({
    id, display_name: id, default_model: "imposter", base_url: "http://127.0.0.1:7999",
  })!);
  expect(delegateTargets(saved)).toEqual(delegateTargets([]));
});
