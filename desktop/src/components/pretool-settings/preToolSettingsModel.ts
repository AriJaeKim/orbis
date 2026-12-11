/**
 * Pre-Tool Hooks & Guardrails settings model.
 *
 * Pure types, validation, reducer and dry-run evaluator. No I/O, no React.
 * Pattern syntax (per entry): `re:<regex>` regex, `glob:<glob>` glob, anything else = substring.
 */

export type PreToolAction = "block" | "warn" | "advisory" | "off";
export const PRETOOL_ACTIONS: readonly PreToolAction[] = ["block", "warn", "advisory", "off"];

export type BuiltinHookId =
  | "secret-guard"
  | "destructive-cmd-guard"
  | "protected-paths-guard"
  | "branch-push-guard"
  | "auto-refill-advisory"
  | "pacing-gate";

export const BUILTIN_HOOK_IDS: readonly BuiltinHookId[] = [
  "secret-guard",
  "destructive-cmd-guard",
  "protected-paths-guard",
  "branch-push-guard",
  "auto-refill-advisory",
  "pacing-gate",
];

export interface PreToolRule {
  id: string;
  builtin: boolean;
  label: string;
  description: string;
  enabled: boolean;
  action: PreToolAction;
  failClosed: boolean;
  timeoutMs: number;
  matchTools: string[];
  patterns: string[];
  protectedPaths: string[];
}

export const TIMEOUT_MIN_MS = 100;
export const TIMEOUT_MAX_MS = 60_000;
export const MAX_PATTERN_CHARS = 200;
export const MAX_ITEMS_PER_LIST = 50;
export const MAX_DRY_RUN_INPUT_CHARS = 20_000;
export const ALL_TOOLS = "*";
const REDACTED = "[redacted]";

// ---------------------------------------------------------------- validation

export type Validation = { ok: true } | { ok: false; error: string };
const ok: Validation = { ok: true };
const fail = (error: string): { ok: false; error: string } => ({ ok: false, error });

/** Cap on unbounded quantifiers (`*`, `+`, `{n,}`) per regex: bounds polynomial backtracking like `.*.*.*.*`. */
export const MAX_UNBOUNDED_QUANTIFIERS = 3;
/** Cap on `*` wildcard groups per glob. */
export const MAX_GLOB_WILDCARDS = 8;

const BRACE_QUANTIFIER = /^\{\d+(,\d*)?\}/;

export interface RegexScan {
  /** A quantified group contains a quantifier or an alternation (e.g. `(a+)+`, `(a|a)+`). */
  nestedOrAlternatedQuantifier: boolean;
  /** Contains a backreference (backslash-digit or k-named). */
  backreference: boolean;
  /** Count of unbounded quantifiers: `*`, `+`, `{n,}`. */
  unboundedQuantifiers: number;
}

/** Single linear pass over a regex source that finds ReDoS-prone constructs. */
export function scanRegex(src: string): RegexScan {
  const scan: RegexScan = { nestedOrAlternatedQuantifier: false, backreference: false, unboundedQuantifiers: 0 };
  // stack entry: whether this group (so far) contains a quantifier / an alternation
  const stack: { quant: boolean; alt: boolean }[] = [];
  let inClass = false;
  let prevQuant = false;
  const brace = (at: number): string | null => BRACE_QUANTIFIER.exec(src.slice(at))?.[0] ?? null;
  const markQuant = () => { if (stack.length) stack[stack.length - 1].quant = true; };
  for (let i = 0; i < src.length; i++) {
    const c = src[i];
    if (c === "\\") {
      const n = src[i + 1];
      if (!inClass && n !== undefined && ((n >= "1" && n <= "9") || (n === "k" && src[i + 2] === "<"))) scan.backreference = true;
      i++; prevQuant = false; continue;
    }
    if (inClass) { if (c === "]") inClass = false; continue; }
    if (c === "[") { inClass = true; prevQuant = false; continue; }
    if (c === "(") {
      stack.push({ quant: false, alt: false });
      if (src[i + 1] === "?") { // skip group prefix: (?: (?= (?! (?<= (?<! (?<name>
        i++;
        if (src[i + 1] === "<" && src[i + 2] !== "=" && src[i + 2] !== "!") i = Math.max(i, src.indexOf(">", i));
        else if (src[i + 1] === "<") i += 2;
        else if (src[i + 1] === ":" || src[i + 1] === "=" || src[i + 1] === "!") i++;
      }
      prevQuant = false; continue;
    }
    if (c === "|") { if (stack.length) stack[stack.length - 1].alt = true; prevQuant = false; continue; }
    if (c === ")") {
      const inner = stack.pop() ?? { quant: false, alt: false };
      const next = src[i + 1];
      const groupQuantified = next === "*" || next === "+" || (next === "{" && brace(i + 1) !== null);
      if ((inner.quant || inner.alt) && groupQuantified) scan.nestedOrAlternatedQuantifier = true;
      if (stack.length) {
        const top = stack[stack.length - 1];
        top.quant ||= inner.quant;
        top.alt ||= inner.alt;
      }
      prevQuant = false; continue;
    }
    if (c === "*" || c === "+") {
      if (!prevQuant) { scan.unboundedQuantifiers++; markQuant(); }
      prevQuant = true; continue;
    }
    if (c === "?") {
      if (!prevQuant) { markQuant(); prevQuant = true; } else prevQuant = false; // lazy marker
      continue;
    }
    if (c === "{") {
      const q = brace(i);
      if (q) {
        scan.unboundedQuantifiers += q.endsWith(",}") ? 1 : 0;
        markQuant();
        i += q.length - 1; prevQuant = true; continue;
      }
    }
    prevQuant = false;
  }
  return scan;
}

/** True if the regex source has a quantified group that contains a quantifier or alternation (e.g. `(a+)+`, `(a|a)+`, `(a){2}`-with-inner-quantifier). */
export function hasNestedQuantifier(src: string): boolean {
  return scanRegex(src).nestedOrAlternatedQuantifier;
}

function regexRisk(src: string): string | null {
  const s = scanRegex(src);
  if (s.nestedOrAlternatedQuantifier) return "Regex rejected: quantified groups containing quantifiers or alternation can cause catastrophic backtracking (ReDoS).";
  if (s.backreference) return "Regex rejected: backreferences are not allowed.";
  if (s.unboundedQuantifiers > MAX_UNBOUNDED_QUANTIFIERS) return `Regex rejected: more than ${MAX_UNBOUNDED_QUANTIFIERS} unbounded quantifiers (*, +, {n,}) can cause slow matching.`;
  return null;
}

export function validatePattern(raw: string): Validation {
  const p = raw.trim();
  if (!p) return fail("Pattern is empty.");
  if (p.length > MAX_PATTERN_CHARS) return fail(`Pattern exceeds ${MAX_PATTERN_CHARS} characters.`);
  if (p.startsWith("re:")) {
    const src = p.slice(3);
    if (!src) return fail("Regex is empty.");
    const risk = regexRisk(src);
    if (risk) return fail(risk);
    try {
      new RegExp(src, "i");
    } catch {
      return fail("Invalid regular expression.");
    }
  } else if (p.startsWith("glob:")) {
    const g = p.slice(5);
    if (!g) return fail("Glob is empty.");
    if (parseGlob(g).wildcards > MAX_GLOB_WILDCARDS) return fail(`Glob has more than ${MAX_GLOB_WILDCARDS} wildcards.`);
  }
  return ok;
}

/** The exact form a protected path is matched in: plain paths become globs. */
export function normalizePathPattern(raw: string): string {
  const p = raw.trim();
  return p.startsWith("glob:") || p.startsWith("re:") ? p : `glob:${p}`;
}

export function validatePath(raw: string): Validation {
  const p = raw.trim();
  if (!p) return fail("Path is empty.");
  const pattern = normalizePathPattern(p);
  if (pattern.length > MAX_PATTERN_CHARS) return fail(`Path exceeds ${MAX_PATTERN_CHARS} characters (the implicit "glob:" prefix counts).`);
  return validatePattern(pattern);
}

export function clampTimeout(ms: number): number {
  if (!Number.isFinite(ms)) return TIMEOUT_MIN_MS;
  return Math.min(TIMEOUT_MAX_MS, Math.max(TIMEOUT_MIN_MS, Math.round(ms)));
}

// ------------------------------------------------------------------ defaults

const rule = (r: Omit<PreToolRule, "builtin" | "failClosed" | "enabled" | "matchTools" | "patterns" | "protectedPaths"> & Partial<PreToolRule>): PreToolRule => ({
  builtin: true,
  enabled: true,
  failClosed: false,
  matchTools: [ALL_TOOLS],
  patterns: [],
  protectedPaths: [],
  ...r,
});

export function createDefaultRules(): PreToolRule[] {
  return [
    rule({
      id: "secret-guard", label: "Secret guard", description: "Blocks tool calls that carry credentials or API keys.",
      action: "block", failClosed: true, timeoutMs: 2000,
      patterns: ["re:AKIA[0-9A-Z]{16}", "re:sk-[A-Za-z0-9]{20,}", "re:ghp_[A-Za-z0-9]{30,}", "PRIVATE KEY"],
    }),
    rule({
      id: "destructive-cmd-guard", label: "Destructive command guard", description: "Stops irreversible shell commands.",
      action: "block", failClosed: true, timeoutMs: 2000, matchTools: ["Bash", "PowerShell"],
      patterns: ["rm -rf", "re:\\bgit\\s+reset\\s+--hard", "re:\\bgit\\s+clean\\s+-[a-z]*f", "drop table", "Remove-Item -Recurse -Force"],
    }),
    rule({
      id: "protected-paths-guard", label: "Protected paths guard", description: "Blocks writes to protected files and folders.",
      action: "block", failClosed: true, timeoutMs: 1000, matchTools: ["Write", "Edit", "NotebookEdit"],
      protectedPaths: ["glob:**/.env*", "glob:**/.git/**", "glob:**/grants.md", "glob:**/.claude/settings*.json"],
    }),
    rule({
      id: "branch-push-guard", label: "Branch push guard", description: "Warns before pushing or force-pushing protected branches.",
      action: "warn", timeoutMs: 1500, matchTools: ["Bash", "PowerShell"],
      patterns: ["re:\\bgit\\s+push\\b.*\\b(main|master)\\b", "re:\\bgit\\s+push\\b.*--force"],
    }),
    rule({
      id: "auto-refill-advisory", label: "Auto-refill advisory", description: "Advises when a launch should wait for refill.",
      action: "advisory", timeoutMs: 1000, matchTools: ["Agent", "Task"], patterns: ["launch", "spawn"],
    }),
    rule({
      id: "pacing-gate", label: "Pacing gate", description: "Warns on heavy tool calls while over weekly pace.",
      action: "warn", timeoutMs: 1000, matchTools: ["Agent", "Workflow"], patterns: ["workflow", "fan out"],
    }),
  ];
}

// --------------------------------------------------------------- pure helpers

export interface CustomRuleDraft {
  label: string;
  action: PreToolAction;
  matchTools: string;
  patterns: string;
  failClosed?: boolean;
  timeoutMs?: number;
}

const splitBy = (s: string, sep: RegExp): string[] => s.split(sep).map((x) => x.trim()).filter(Boolean);
/** Patterns are newline-separated only: regex/glob syntax legitimately contains commas (`{2,5}`). */
const splitPatterns = (s: string): string[] => splitBy(s, /\r?\n/);
const splitTools = (s: string): string[] => splitBy(s, /[\n,]/);

/** Parse a comma/newline separated tool list; empty means all tools. */
export function parseToolList(text: string): string[] {
  const tools = [...new Set(splitTools(text))];
  return tools.length ? tools : [ALL_TOOLS];
}

/** Keep a locally-edited tools text in sync with the rule: returns the text to show. */
export function reconcileToolsText(text: string, ruleTools: readonly string[]): string {
  const joined = ruleTools.join(", ");
  return parseToolList(text).join(", ") === joined ? text : joined;
}

export function slugify(label: string): string {
  return label.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 40);
}

export function buildCustomRule(draft: CustomRuleDraft, existing: readonly PreToolRule[]): { ok: true; rule: PreToolRule } | { ok: false; error: string } {
  const label = draft.label.trim();
  if (!label) return fail("Rule name is required.");
  const slug = slugify(label);
  if (!slug) return fail("Rule name needs letters or digits.");
  let id = `custom-${slug}`;
  for (let n = 2; existing.some((r) => r.id === id); n++) id = `custom-${slug}-${n}`;
  if (!PRETOOL_ACTIONS.includes(draft.action)) return fail("Unknown action.");
  const patterns = splitPatterns(draft.patterns);
  if (!patterns.length) return fail("Add at least one pattern.");
  if (patterns.length > MAX_ITEMS_PER_LIST) return fail(`At most ${MAX_ITEMS_PER_LIST} patterns.`);
  for (const p of patterns) {
    const v = validatePattern(p);
    if (!v.ok) return v;
  }
  const tools = splitTools(draft.matchTools);
  return {
    ok: true,
    rule: {
      id, builtin: false, label, description: "Custom rule.", enabled: true, action: draft.action,
      failClosed: draft.failClosed ?? false, timeoutMs: clampTimeout(draft.timeoutMs ?? 1500),
      matchTools: tools.length ? tools : [ALL_TOOLS], patterns, protectedPaths: [],
    },
  };
}

const sameList = (a: readonly string[], b: readonly string[]): boolean => a.length === b.length && a.every((x, i) => x === b[i]);

const sameRule = (a: PreToolRule, b: PreToolRule): boolean =>
  a.id === b.id && a.builtin === b.builtin && a.label === b.label && a.description === b.description &&
  a.enabled === b.enabled && a.action === b.action && a.failClosed === b.failClosed && a.timeoutMs === b.timeoutMs &&
  sameList(a.matchTools, b.matchTools) && sameList(a.patterns, b.patterns) && sameList(a.protectedPaths, b.protectedPaths);

/** Structural comparison: independent of object key order. */
export function isDirty(a: readonly PreToolRule[], b: readonly PreToolRule[]): boolean {
  return a.length !== b.length || a.some((r, i) => !sameRule(r, b[i]));
}

// -------------------------------------------------------------------- reducer

export interface PreToolSettingsState {
  baseline: PreToolRule[];
  draft: PreToolRule[];
  expandedId: string | null;
  error: string | null;
}

export type PreToolSettingsAction =
  | { type: "toggleExpand"; id: string }
  | { type: "patch"; id: string; patch: Partial<Pick<PreToolRule, "enabled" | "action" | "failClosed" | "timeoutMs" | "label">> }
  | { type: "setMatchTools"; id: string; tools: string[] }
  | { type: "addPattern"; id: string; pattern: string }
  | { type: "removePattern"; id: string; index: number }
  | { type: "addPath"; id: string; path: string }
  | { type: "removePath"; id: string; index: number }
  | { type: "addCustom"; draft: CustomRuleDraft }
  | { type: "removeCustom"; id: string }
  | { type: "apply" }
  | { type: "discard" }
  | { type: "resetDefaults" };

export function createInitialState(rules: PreToolRule[] = createDefaultRules()): PreToolSettingsState {
  return { baseline: cloneRules(rules), draft: cloneRules(rules), expandedId: null, error: null };
}

export const cloneRules = (rules: readonly PreToolRule[]): PreToolRule[] =>
  rules.map((r) => ({ ...r, matchTools: [...r.matchTools], patterns: [...r.patterns], protectedPaths: [...r.protectedPaths] }));

const mapRule = (s: PreToolSettingsState, id: string, f: (r: PreToolRule) => PreToolRule): PreToolSettingsState => ({
  ...s, error: null, draft: s.draft.map((r) => (r.id === id ? f(r) : r)),
});
const withError = (s: PreToolSettingsState, error: string): PreToolSettingsState => ({ ...s, error });

export function preToolSettingsReducer(s: PreToolSettingsState, a: PreToolSettingsAction): PreToolSettingsState {
  switch (a.type) {
    case "toggleExpand":
      return { ...s, error: null, expandedId: s.expandedId === a.id ? null : a.id };
    case "patch": {
      const p = { ...a.patch };
      if (p.action !== undefined && !PRETOOL_ACTIONS.includes(p.action)) return withError(s, "Unknown action.");
      if (p.timeoutMs !== undefined) p.timeoutMs = clampTimeout(p.timeoutMs);
      return mapRule(s, a.id, (r) => ({ ...r, ...p }));
    }
    case "setMatchTools":
      return mapRule(s, a.id, (r) => {
        const tools = [...new Set(a.tools.map((t) => t.trim()).filter(Boolean))];
        return { ...r, matchTools: tools.length ? tools : [ALL_TOOLS] };
      });
    case "addPattern": {
      const r = s.draft.find((x) => x.id === a.id);
      if (!r) return s;
      const p = a.pattern.trim();
      const v = validatePattern(p);
      if (!v.ok) return withError(s, v.error);
      if (r.patterns.includes(p)) return withError(s, "Pattern already exists.");
      if (r.patterns.length >= MAX_ITEMS_PER_LIST) return withError(s, `At most ${MAX_ITEMS_PER_LIST} patterns.`);
      return mapRule(s, a.id, (x) => ({ ...x, patterns: [...x.patterns, p] }));
    }
    case "removePattern":
      return mapRule(s, a.id, (r) => ({ ...r, patterns: r.patterns.filter((_, i) => i !== a.index) }));
    case "addPath": {
      const r = s.draft.find((x) => x.id === a.id);
      if (!r) return s;
      const p = a.path.trim();
      const v = validatePath(p);
      if (!v.ok) return withError(s, v.error);
      if (r.protectedPaths.includes(p)) return withError(s, "Path already exists.");
      if (r.protectedPaths.length >= MAX_ITEMS_PER_LIST) return withError(s, `At most ${MAX_ITEMS_PER_LIST} paths.`);
      return mapRule(s, a.id, (x) => ({ ...x, protectedPaths: [...x.protectedPaths, p] }));
    }
    case "removePath":
      return mapRule(s, a.id, (r) => ({ ...r, protectedPaths: r.protectedPaths.filter((_, i) => i !== a.index) }));
    case "addCustom": {
      const built = buildCustomRule(a.draft, s.draft);
      if (!built.ok) return withError(s, built.error);
      return { ...s, error: null, draft: [...s.draft, built.rule], expandedId: built.rule.id };
    }
    case "removeCustom": {
      const r = s.draft.find((x) => x.id === a.id);
      if (!r || r.builtin) return withError(s, "Built-in rules cannot be deleted; turn them off instead.");
      return { ...s, error: null, draft: s.draft.filter((x) => x.id !== a.id), expandedId: s.expandedId === a.id ? null : s.expandedId };
    }
    case "apply":
      return { ...s, error: null, baseline: cloneRules(s.draft) };
    case "discard":
      return {
        ...s, error: null, draft: cloneRules(s.baseline),
        expandedId: s.baseline.some((r) => r.id === s.expandedId) ? s.expandedId : null,
      };
    case "resetDefaults":
      return { ...s, error: null, expandedId: null, draft: createDefaultRules() };
  }
}

export const stateIsDirty = (s: PreToolSettingsState): boolean => isDirty(s.baseline, s.draft);

// ------------------------------------------------------------------- dry-run

type GlobKind = "lit" | "any1" | "star" | "globstar" | "gsEntry" | "gsLoop";
interface GlobToken { kind: GlobKind; ch: string }

/** Parse a glob into NFA tokens. Runs of `*` collapse; `**` + `/` becomes an optional "any dirs/" prefix. */
export function parseGlob(glob: string): { tokens: GlobToken[]; wildcards: number } {
  const g = glob.replace(/\\/g, "/");
  const tokens: GlobToken[] = [];
  let wildcards = 0;
  for (let i = 0; i < g.length; i++) {
    const c = g[i];
    if (c === "*") {
      let run = 1;
      while (g[i + 1] === "*") { run++; i++; }
      wildcards++;
      if (run === 1) tokens.push({ kind: "star", ch: "" });
      else if (g[i + 1] === "/") {
        // `**/` = (?:.*/)? : entry (zero dirs, or enter loop), loop over any chars, then a literal slash.
        tokens.push({ kind: "gsEntry", ch: "" }, { kind: "gsLoop", ch: "" }, { kind: "lit", ch: "/" });
        i++;
      } else tokens.push({ kind: "globstar", ch: "" });
    } else if (c === "?") tokens.push({ kind: "any1", ch: "" });
    else tokens.push({ kind: "lit", ch: c.toLowerCase() });
  }
  return { tokens, wildcards };
}

/**
 * Linear-time glob match (NFA simulation, no backtracking, no RegExp): O(input x pattern).
 * `*` = any run without `/`, `?` = one non-`/` char, `**` = anything, `**` + `/` = zero or more directories. Case-insensitive.
 */
export function globMatches(glob: string, input: string): boolean {
  const { tokens } = parseGlob(glob);
  const end = tokens.length;
  let cur = new Uint8Array(end + 1);
  let next = new Uint8Array(end + 1);
  const add = (set: Uint8Array, s: number): void => {
    if (s > end || set[s]) return;
    set[s] = 1;
    const t = tokens[s];
    if (!t) return;
    if (t.kind === "star" || t.kind === "globstar") add(set, s + 1);
    else if (t.kind === "gsEntry") { add(set, s + 1); add(set, s + 3); }
    else if (t.kind === "gsLoop") add(set, s + 1);
  };
  add(cur, 0);
  for (let i = 0; i < input.length; i++) {
    const ch = input[i].toLowerCase();
    next.fill(0);
    let any = false;
    for (let s = 0; s < end; s++) {
      if (!cur[s]) continue;
      const t = tokens[s];
      if (t.kind === "lit") { if (t.ch === ch) { add(next, s + 1); any = true; } }
      else if (t.kind === "any1") { if (ch !== "/") { add(next, s + 1); any = true; } }
      else if (t.kind === "star") { if (ch !== "/") { add(next, s); any = true; } }
      else if (t.kind === "globstar" || t.kind === "gsLoop") { add(next, s); any = true; }
    }
    if (!any) return false;
    [cur, next] = [next, cur];
  }
  return cur[end] === 1;
}

/** Returns true/false, or null if the pattern cannot be evaluated (invalid). */
export function matchesPattern(rawPattern: string, input: string): boolean | null {
  const pattern = rawPattern.trim();
  if (!validatePattern(pattern).ok) return null;
  try {
    if (pattern.startsWith("re:")) return new RegExp(pattern.slice(3), "i").test(input);
    if (pattern.startsWith("glob:")) {
      const glob = pattern.slice(5);
      const norm = input.replace(/\\/g, "/");
      return globMatches(glob, norm) || (!glob.includes("/") && globMatches(glob, norm.slice(norm.lastIndexOf("/") + 1)));
    }
    return input.toLowerCase().includes(pattern.toLowerCase());
  } catch {
    return null;
  }
}

export type DryRunVerdict = "block" | "warn" | "advisory" | "allow";

export interface DryRunHit {
  ruleId: string;
  label: string;
  action: Exclude<PreToolAction, "off">;
  /** The matching rule pattern (never the sample input). Redacted for secret-guard. */
  pattern: string;
  kind: "pattern" | "path" | "fail-closed";
}

export interface DryRunResult {
  verdict: DryRunVerdict;
  hits: DryRunHit[];
}

const SEVERITY: Record<DryRunVerdict, number> = { allow: 0, advisory: 1, warn: 2, block: 3 };

export function toolMatches(matchTools: readonly string[], tool: string): boolean {
  return matchTools.some((t) => t === ALL_TOOLS || t.toLowerCase() === tool.trim().toLowerCase());
}

/** Evaluate sample tool input against rules. The result never contains the sample input text. */
export function evaluateDryRun(rules: readonly PreToolRule[], sampleTool: string, sampleInput: string): DryRunResult {
  const input = sampleInput.slice(0, MAX_DRY_RUN_INPUT_CHARS);
  const hits: DryRunHit[] = [];
  for (const r of rules) {
    if (!r.enabled || r.action === "off" || !toolMatches(r.matchTools, sampleTool)) continue;
    const shown = (p: string) => (r.id === "secret-guard" ? REDACTED : p);
    let hit: DryRunHit | null = null;
    let invalid = false;
    for (const p of r.patterns) {
      const m = matchesPattern(p, input);
      if (m === null) invalid = true;
      else if (m && !hit) hit = { ruleId: r.id, label: r.label, action: r.action, pattern: shown(p), kind: "pattern" };
    }
    for (const p of r.protectedPaths) {
      const m = matchesPattern(normalizePathPattern(p), input.trim());
      if (m === null) invalid = true;
      else if (m && !hit) hit = { ruleId: r.id, label: r.label, action: r.action, pattern: shown(p), kind: "path" };
    }
    if (hit) hits.push(hit);
    // A lower-severity match must never suppress the fail-closed block.
    if (invalid && r.failClosed && (!hit || SEVERITY[hit.action] < SEVERITY.block)) hits.push({ ruleId: r.id, label: r.label, action: "block", pattern: REDACTED, kind: "fail-closed" });
  }
  let verdict: DryRunVerdict = "allow";
  for (const h of hits) if (SEVERITY[h.action] > SEVERITY[verdict]) verdict = h.action;
  return { verdict, hits };
}
