import type { SavedProviderPayload } from "./components/add-provider";

export interface DelegateTarget {
  provider: string;
  label: string;
  model: string;
  textOnly?: boolean;
  disabled?: boolean;
}

export function delegateTargets(saved: SavedProviderPayload[]): DelegateTarget[] {
  const targets: DelegateTarget[] = [
    { provider: "auto", label: "Auto", model: "auto" },
    { provider: "codex", label: "Codex", model: "gpt-6.3-astra" },
    { provider: "agy", label: "Gemini (Agy)", model: "gemini-4-neon" },
    { provider: "claude", label: "Claude", model: "claude-sonnet-5-6" },
    ...["qwen4", "bonsai", "colab"].map(provider => ({ provider, label: provider, model: "auto", textOnly: true })),
  ];
  const reserved = new Set([...targets.map(t => t.provider), "anthropic", "openai", "gemini", "antigravity", "freehand",
    "local", "qwen4_local", "colibri", "qwen4_colab", "colab_t4"]);
  for (const p of saved) {
    const id = p.providerId.trim().toLowerCase();
    if (reserved.has(id)) continue;
    reserved.add(id);
    targets.push({
      provider: p.providerId, label: p.name, model: p.defaultModel, textOnly: true,
      disabled: !p.hosts[0]?.startsWith("http://"),
    });
  }
  return targets;
}

export function delegateFields(target: DelegateTarget) {
  return {
    provider: target.provider, model: target.model,
    ...(target.textOnly ? { text_only: true, permission_mode: "read_only" as const } : {}),
  };
}
