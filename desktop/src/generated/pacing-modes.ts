// GENERATED â€” DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
export const PACING_MODE_CATALOG = [
  {"hint": "Let the daemon choose the pace.", "label": "Auto", "wire": "auto"},
  {"hint": "Follow even pace for the week.", "label": "Normal", "wire": "normal"},
  {"hint": "Spend faster until usage is back on pace.", "label": "Catch-up", "wire": "catch_up"},
  {"hint": "Reduce spending to conserve quota.", "label": "Slow", "wire": "slow"},
  {"hint": "Ignore over-pace holds under the hard cap.", "label": "Burn", "wire": "burn"},
  {"hint": "Hold new work on this provider.", "label": "Hold", "wire": "hold"},
  {"hint": "Skip pacing delays. Explicit holds and hard limits still apply.", "label": "Never hold", "wire": "never_hold"},
  {"hint": "Skip pacing delays. Start one worker when the host is idle. Hard limits still apply.", "label": "Never hold (slow)", "wire": "never_hold_slow"},
  {"hint": "Ignores pacing holds. Runs one worker when the host is idle and over pace, several when under.", "label": "Never hold (auto)", "wire": "never_hold_auto"},
] as const;

export type PacingMode = (typeof PACING_MODE_CATALOG)[number]["wire"];
