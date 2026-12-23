import { toggles } from "../../panelWorkbench/panelFeeds";

/** The `safety_guardrails` switches of `GET`/`PATCH /v1/toggles`, labelled as in the web panel. */
export const GUARDRAILS = [
  { key: "protected_path_overlay_and_diff_gate", label: "Protected-path overlay & AST diff gate" },
  { key: "signed_junit_merge_receipts", label: "Runner-signed JUnit merge receipts" },
  { key: "claude_ml_context_isolation", label: "Claude ML-context isolation" },
  { key: "commit_reveal_blind_review_receipts", label: "Commit-reveal blind review receipts" },
  { key: "mutation_and_drift_canaries", label: "Mutation spot-checks & drift canaries" },
] as const;

export type GuardrailKey = (typeof GUARDRAILS)[number]["key"];

/** `null` means the daemon did not report the switch; it is never assumed on or off. */
export type Guardrails = Record<GuardrailKey, boolean | null>;

function guardrailsFrom(state: Record<string, unknown>): Guardrails {
  const raw = state.safety_guardrails;
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) {
    throw new Error("Daemon does not report safety guardrails");
  }
  const values = raw as Record<string, unknown>;
  return Object.fromEntries(GUARDRAILS.map(({ key }) => {
    const value = values[key];
    return [key, typeof value === "boolean" ? value : null];
  })) as Guardrails;
}

export const loadGuardrails = async () => guardrailsFrom(await toggles());

/** Writes one switch and rejects unless the daemon echoes the requested value. */
export async function saveGuardrail(key: GuardrailKey, next: boolean): Promise<Guardrails> {
  const values = guardrailsFrom(await toggles({ safety_guardrails: { [key]: next } }));
  if (values[key] !== next) throw new Error("Daemon did not confirm the change");
  return values;
}
