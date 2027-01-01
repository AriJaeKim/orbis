import tsParser from "@typescript-eslint/parser";

const message =
  "Avoid useEffect. Derive values during render, handle events in handlers, or use a custom hook or store subscription. " +
  "For external synchronization, explain why with // eslint-disable-next-line no-restricted-syntax -- <reason>.";

const effectCalls = [
  { selector: 'CallExpression[callee.name="useEffect"]', message },
  { selector: 'CallExpression[callee.property.name="useEffect"]', message },
];

// Every legacy effect is gone. Q102 (tools/ai_lint) and useEffectGuard.test.ts block new entries.
const legacyEffectFiles = [];

export default [
  {
    files: ["src/**/*.{js,jsx,mjs,cjs,ts,tsx,mts,cts}"],
    languageOptions: { parser: tsParser },
    rules: { "no-restricted-syntax": ["error", ...effectCalls] },
  },
  // ESLint rejects an empty files array. A severity-only override preserves both selectors and their guidance.
  ...(legacyEffectFiles.length > 0
    ? [{ files: legacyEffectFiles, rules: { "no-restricted-syntax": "warn" } }]
    : []),
];
