import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import { PreToolSettingsView } from "./PreToolSettingsPanel";
import {
  buildCustomRule,
  createDefaultRules,
  createInitialState,
  evaluateDryRun,
  globMatches,
  hasNestedQuantifier,
  isDirty,
  matchesPattern,
  MAX_PATTERN_CHARS,
  parseToolList,
  preToolSettingsReducer as reduce,
  reconcileToolsText,
  stateIsDirty,
  validatePath,
  validatePattern,
  type PreToolSettingsAction,
  type PreToolSettingsState,
} from "./preToolSettingsModel";

const run = (s: PreToolSettingsState, ...a: PreToolSettingsAction[]) => a.reduce(reduce, s);
const fresh = () => createInitialState();
const FAKE_KEY = "AKIA" + "ABCDEFGHIJKLMNOP";

describe("rule editing", () => {
  it("ships all six built-ins", () => {
    expect(createDefaultRules().map((r) => r.id)).toEqual([
      "secret-guard", "destructive-cmd-guard", "protected-paths-guard", "branch-push-guard", "auto-refill-advisory", "pacing-gate",
    ]);
  });
  it("patches action/enabled/timeout (clamped) and tracks dirty", () => {
    let s = fresh();
    expect(stateIsDirty(s)).toBe(false);
    s = run(s, { type: "patch", id: "pacing-gate", patch: { action: "off", enabled: false, timeoutMs: 999999, failClosed: true } });
    const r = s.draft.find((x) => x.id === "pacing-gate")!;
    expect([r.action, r.enabled, r.timeoutMs, r.failClosed]).toEqual(["off", false, 60000, true]);
    expect(stateIsDirty(s)).toBe(true);
  });
  it("adds and removes patterns/paths, rejects duplicates", () => {
    let s = run(fresh(), { type: "addPattern", id: "branch-push-guard", pattern: "deploy --prod" }, { type: "addPath", id: "protected-paths-guard", path: "secrets/" });
    expect(s.draft.find((x) => x.id === "branch-push-guard")!.patterns).toContain("deploy --prod");
    s = run(s, { type: "addPattern", id: "branch-push-guard", pattern: "deploy --prod" });
    expect(s.error).toMatch(/already/);
    s = run(s, { type: "removePattern", id: "branch-push-guard", index: 2 }, { type: "removePath", id: "protected-paths-guard", index: 0 });
    expect(s.draft.find((x) => x.id === "branch-push-guard")!.patterns).not.toContain("deploy --prod");
  });
  it("setMatchTools falls back to * when empty", () => {
    const s = run(fresh(), { type: "setMatchTools", id: "secret-guard", tools: [" ", ""] });
    expect(s.draft[0].matchTools).toEqual(["*"]);
  });
});

describe("custom rules", () => {
  it("adds then deletes a custom rule; built-ins cannot be deleted", () => {
    let s = run(fresh(), { type: "addCustom", draft: { label: "No curl pipe", action: "block", matchTools: "Bash", patterns: "re:curl .*\\| *sh" } });
    const c = s.draft.find((r) => r.id === "custom-no-curl-pipe")!;
    expect(c.builtin).toBe(false);
    expect(evaluateDryRun(s.draft, "Bash", "curl http://x | sh").verdict).toBe("block");
    s = run(s, { type: "removeCustom", id: c.id });
    expect(s.draft.some((r) => r.id === c.id)).toBe(false);
    s = run(s, { type: "removeCustom", id: "secret-guard" });
    expect(s.error).toMatch(/Built-in/);
    expect(s.draft.some((r) => r.id === "secret-guard")).toBe(true);
  });
  it("dedupes ids and validates the form", () => {
    const base = createDefaultRules();
    const d = { label: "X", action: "warn" as const, matchTools: "", patterns: "foo" };
    const a = buildCustomRule(d, base);
    if (!a.ok) throw new Error("expected ok");
    const b = buildCustomRule(d, [...base, a.rule]);
    expect(b.ok && b.rule.id).toBe("custom-x-2");
    expect(buildCustomRule({ ...d, label: " " }, base).ok).toBe(false);
    expect(buildCustomRule({ ...d, patterns: "" }, base).ok).toBe(false);
    expect(buildCustomRule({ ...d, patterns: "re:(" }, base).ok).toBe(false);
  });
});

describe("pattern validation", () => {
  it("rejects invalid regex", () => {
    expect(validatePattern("re:(")).toEqual({ ok: false, error: "Invalid regular expression." });
    const s = run(fresh(), { type: "addPattern", id: "secret-guard", pattern: "re:[" });
    expect(s.error).toBe("Invalid regular expression.");
    expect(stateIsDirty(s)).toBe(false);
  });
  it("rejects ReDoS-prone nested quantifiers but allows safe regex", () => {
    for (const p of ["(a+)+", "(a*)*", "(.*a){2,}", "(x+x+)+y", "((a+))+"]) {
      expect(hasNestedQuantifier(p), p).toBe(true);
      expect(validatePattern(`re:${p}`).ok).toBe(false);
    }
    for (const p of ["a+b+", "(ab)+", "[a+]+", "\\(a+\\)+", "AKIA[0-9A-Z]{16}", "(foo|bar)\\s+baz"]) expect(validatePattern(`re:${p}`).ok, p).toBe(true);
  });
  it("rejects empty and oversized", () => {
    expect(validatePattern("  ").ok).toBe(false);
    expect(validatePattern("x".repeat(500)).ok).toBe(false);
  });
});

describe("dry run", () => {
  const rules = createDefaultRules();
  it("block / warn / advisory / allow", () => {
    expect(evaluateDryRun(rules, "Bash", "rm -rf /tmp/x").verdict).toBe("block");
    expect(evaluateDryRun(rules, "Bash", "git push origin main").verdict).toBe("warn");
    expect(evaluateDryRun(rules, "Agent", "launch a helper").verdict).toBe("advisory");
    expect(evaluateDryRun(rules, "Bash", "ls -la").verdict).toBe("allow");
  });
  it("respects tool matching and protected paths", () => {
    expect(evaluateDryRun(rules, "Read", "rm -rf /").verdict).toBe("allow");
    expect(evaluateDryRun(rules, "Write", "C:\\repo\\sub\\.env.local").verdict).toBe("block");
    expect(evaluateDryRun(rules, "Write", "C:/repo/src/app.ts").verdict).toBe("allow");
  });
  it("off and disabled rules never fire; edits change outcome", () => {
    let s = run(fresh(), { type: "patch", id: "destructive-cmd-guard", patch: { action: "off" } });
    expect(evaluateDryRun(s.draft, "Bash", "rm -rf /").verdict).toBe("allow");
    s = run(s, { type: "patch", id: "destructive-cmd-guard", patch: { action: "warn", enabled: false } });
    expect(evaluateDryRun(s.draft, "Bash", "rm -rf /").verdict).toBe("allow");
    s = run(s, { type: "patch", id: "destructive-cmd-guard", patch: { enabled: true } });
    expect(evaluateDryRun(s.draft, "Bash", "rm -rf /").verdict).toBe("warn");
  });
  it("fail-closed rules block on an unevaluable pattern", () => {
    const bad = createDefaultRules().map((r) => (r.id === "secret-guard" ? { ...r, patterns: ["re:(a+)+"] } : r));
    const res = evaluateDryRun(bad, "Bash", "hello");
    expect(res.verdict).toBe("block");
    expect(res.hits[0].kind).toBe("fail-closed");
  });
  it("never echoes secret input or secret-guard patterns", () => {
    const res = evaluateDryRun(rules, "Bash", `echo ${FAKE_KEY}`);
    expect(res.verdict).toBe("block");
    expect(JSON.stringify(res)).not.toContain(FAKE_KEY);
    expect(JSON.stringify(res)).not.toContain("AKIA[");
    const html = renderToStaticMarkup(
      <PreToolSettingsView state={fresh()} dispatch={() => {}} dryTool="Bash" dryInput={`echo ${FAKE_KEY}`} onDryTool={() => {}} onDryInput={() => {}} onApply={() => {}} />,
    );
    expect(html).toContain("Verdict: block");
    expect(html.replace(/<textarea[^>]*>[^<]*<\/textarea>/g, "")).not.toContain(FAKE_KEY);
  });
});

describe("apply / discard / reset", () => {
  it("apply commits, discard reverts, reset is dirty until applied", () => {
    let s = run(fresh(), { type: "patch", id: "secret-guard", patch: { action: "warn" } });
    expect(stateIsDirty(s)).toBe(true);
    const discarded = run(s, { type: "discard" });
    expect(stateIsDirty(discarded)).toBe(false);
    expect(discarded.draft[0].action).toBe("block");
    s = run(s, { type: "apply" });
    expect(stateIsDirty(s)).toBe(false);
    expect(s.baseline[0].action).toBe("warn");
    s = run(s, { type: "resetDefaults" });
    expect(s.draft[0].action).toBe("block");
    expect(stateIsDirty(s)).toBe(true);
  });
  it("renders sticky bar state, drawer, and custom form", () => {
    const view = (s: PreToolSettingsState) =>
      renderToStaticMarkup(<PreToolSettingsView state={s} dispatch={() => {}} dryTool="Bash" dryInput="" onDryTool={() => {}} onDryInput={() => {}} onApply={() => {}} />);
    const clean = view(fresh());
    expect(clean).toContain("No changes");
    expect(clean).toContain("+ Add Custom Pre-Tool Rule");
    expect(clean).toContain("Dry-Run Test");
    const edited = view(run(fresh(), { type: "patch", id: "secret-guard", patch: { enabled: false } }, { type: "toggleExpand", id: "secret-guard" }));
    expect(edited).toContain("Unsaved changes");
    expect(edited).toContain("Apply Changes");
    expect(edited).toContain("Fail closed");
  });
});

const view = (s: PreToolSettingsState) =>
  renderToStaticMarkup(<PreToolSettingsView state={s} dispatch={() => {}} dryTool="Bash" dryInput="" onDryTool={() => {}} onDryInput={() => {}} onApply={() => {}} />);

describe("review fixes: ReDoS validation", () => {
  it("treats {n} as a quantifier and rejects alternation in quantified groups", () => {
    for (const p of ["(a{2})+", "(a+){3}", "(a|a)+", "(a|a){2,}", "(a|b)*c", "((a|b)c)+", "(?:a|aa)+"]) {
      expect(hasNestedQuantifier(p), p).toBe(true);
      expect(validatePattern(`re:${p}`).ok, p).toBe(false);
    }
    for (const p of ["(foo|bar)", "(foo|bar)?x", "(ab){2}", "a{2}b{3}", "x{2,5}"]) expect(validatePattern(`re:${p}`).ok, p).toBe(true);
  });
  it("rejects backreferences", () => {
    for (const p of ["(a)\\1", "(?<n>a)\\k<n>"]) {
      const v = validatePattern(`re:${p}`);
      expect(v.ok, p).toBe(false);
      expect(!v.ok && v.error).toMatch(/backreference/);
    }
    expect(validatePattern("re:\\d+").ok).toBe(true);
    expect(validatePattern("re:[\\1]").ok).toBe(true);
  });
  it("rejects repeated unbounded quantifiers", () => {
    for (const p of [".*.*.*.*", "a+a+a+a+", "a*b*c*d*", "x{1,}y{1,}z{1,}w{1,}"]) expect(validatePattern(`re:${p}`).ok, p).toBe(false);
    expect(validatePattern("re:a+b+c+").ok).toBe(true);
    for (const r of createDefaultRules()) for (const p of r.patterns) expect(validatePattern(p).ok, p).toBe(true);
  });
  it("globs: caps wildcards and matches in linear time", () => {
    expect(validatePattern(`glob:${"*a".repeat(9)}`).ok).toBe(false);
    expect(validatePattern(`glob:${"*a".repeat(8)}`).ok).toBe(true);
    const t = Date.now();
    expect(matchesPattern("glob:*a*a*a*a*a*a*a*b", "a".repeat(20000))).toBe(false);
    expect(matchesPattern("glob:**a**a**a**a**b", "a".repeat(20000))).toBe(false);
    expect(Date.now() - t).toBeLessThan(2000);
    expect(globMatches("a***b", "axxb")).toBe(true);
  });
});

describe("review fixes: validatePath", () => {
  it("validates the exact normalized pattern form", () => {
    expect(validatePath("re:(a+)+").ok).toBe(false);
    expect(validatePath("re:(").ok).toBe(false);
    expect(validatePath("glob:").ok).toBe(false);
    expect(validatePath(`glob:${"*a".repeat(9)}`).ok).toBe(false);
    expect(validatePath("secrets/").ok).toBe(true);
    expect(validatePath("re:^/etc/passwd$").ok).toBe(true);
  });
  it("rejects plain paths that exceed the limit once prefixed with glob:", () => {
    expect(validatePath("x".repeat(MAX_PATTERN_CHARS - 4)).ok).toBe(false);
    expect(validatePath("x".repeat(MAX_PATTERN_CHARS - 5)).ok).toBe(true);
    const s = run(fresh(), { type: "addPath", id: "protected-paths-guard", path: "x".repeat(198) });
    expect(s.error).toMatch(/exceeds/);
    expect(stateIsDirty(s)).toBe(false);
    const bad = run(fresh(), { type: "addPath", id: "protected-paths-guard", path: "re:(a+)+" });
    expect(bad.error).toMatch(/catastrophic/);
  });
});

describe("review fixes: fail-closed precedence", () => {
  it("a warn match cannot suppress the fail-closed block", () => {
    const rules = createDefaultRules().map((r) =>
      r.id === "branch-push-guard" ? { ...r, failClosed: true, patterns: ["push", "re:(a+)+"] } : r);
    const res = evaluateDryRun(rules, "Bash", "git push origin dev");
    expect(res.verdict).toBe("block");
    expect(res.hits.map((h) => h.kind)).toEqual(["pattern", "fail-closed"]);
    const notClosed = rules.map((r) => (r.id === "branch-push-guard" ? { ...r, failClosed: false } : r));
    expect(evaluateDryRun(notClosed, "Bash", "git push origin dev").verdict).toBe("warn");
  });
  it("an existing block match is not duplicated by fail-closed", () => {
    const rules = createDefaultRules().map((r) => (r.id === "secret-guard" ? { ...r, patterns: ["hello", "re:(a+)+"] } : r));
    expect(evaluateDryRun(rules, "Bash", "hello").hits).toHaveLength(1);
  });
});

describe("review fixes: custom rule patterns", () => {
  it("splits patterns on newlines only; matchTools on commas and newlines", () => {
    const b = buildCustomRule({ label: "Ports", action: "warn", matchTools: "Bash, Write\nEdit", patterns: "re:\\d{2,5}\r\nfoo, bar\n\n" }, createDefaultRules());
    if (!b.ok) throw new Error(b.error);
    expect(b.rule.patterns).toEqual(["re:\\d{2,5}", "foo, bar"]);
    expect(b.rule.matchTools).toEqual(["Bash", "Write", "Edit"]);
    expect(evaluateDryRun([b.rule], "Bash", "port 8080").verdict).toBe("warn");
  });
});

describe("review fixes: glob boundaries", () => {
  it("**/ matches directories only, not suffixes of a name", () => {
    expect(matchesPattern("glob:**/.env*", "my.env.ts")).toBe(false);
    expect(matchesPattern("glob:**/.env*", ".env.local")).toBe(true);
    expect(matchesPattern("glob:**/.env*", "C:\\repo\\sub\\.env")).toBe(true);
    expect(matchesPattern("glob:**/grants.md", "not-grants.md")).toBe(false);
    expect(matchesPattern("glob:**/grants.md", "a/b/grants.md")).toBe(true);
    expect(matchesPattern("glob:**/grants.md", "grants.md")).toBe(true);
    expect(matchesPattern("glob:**/.git/**", "repo/.git/config")).toBe(true);
    expect(matchesPattern("glob:src/*.ts", "src/a/b.ts")).toBe(false);
    expect(matchesPattern("glob:src/**", "src/a/b.ts")).toBe(true);
    const rules = createDefaultRules();
    expect(evaluateDryRun(rules, "Write", "my.env.ts").verdict).toBe("allow");
    expect(evaluateDryRun(rules, "Write", "docs/not-grants.md").verdict).toBe("allow");
    expect(evaluateDryRun(rules, "Write", "docs/grants.md").verdict).toBe("block");
  });
  it("trims the pattern before checking prefixes", () => {
    expect(matchesPattern("  re:^foo$  ", "foo")).toBe(true);
    expect(matchesPattern("  glob:*.ts ", "a.ts")).toBe(true);
  });
});

describe("review fixes: Match tools controlled", () => {
  it("text stays in sync with the rule through edit, Discard, Apply and Reset", () => {
    expect(parseToolList("Bash, ,Bash,Write")).toEqual(["Bash", "Write"]);
    expect(reconcileToolsText("Bash, ", ["Bash"])).toBe("Bash, "); // mid-typing keeps the trailing comma
    let s = run(fresh(), { type: "setMatchTools", id: "secret-guard", tools: parseToolList("Bash, Write") });
    expect(stateIsDirty(s)).toBe(true);
    expect(view(run(s, { type: "toggleExpand", id: "secret-guard" }))).toContain('value="Bash, Write"');
    const discarded = run(s, { type: "discard" });
    expect(stateIsDirty(discarded)).toBe(false);
    expect(reconcileToolsText("Bash, Write", discarded.draft[0].matchTools)).toBe("*");
    s = run(s, { type: "apply" });
    expect(stateIsDirty(s)).toBe(false);
    expect(s.baseline[0].matchTools).toEqual(["Bash", "Write"]);
    expect(reconcileToolsText("Bash, Write", run(s, { type: "resetDefaults" }).draft[0].matchTools)).toBe("*");
  });
});

describe("review fixes: structural isDirty and state hygiene", () => {
  it("ignores object key order", () => {
    const a = createDefaultRules();
    const reordered = a.map((r) => Object.fromEntries(Object.entries(r).reverse()) as typeof r);
    expect(JSON.stringify(a)).not.toBe(JSON.stringify(reordered));
    expect(isDirty(a, reordered)).toBe(false);
    expect(isDirty(a, a.slice(1))).toBe(true);
    expect(isDirty(a, a.map((r, i) => (i === 0 ? { ...r, patterns: [...r.patterns, "x"] } : r)))).toBe(true);
  });
  it("discard clears expandedId of a discarded custom rule", () => {
    let s = run(fresh(), { type: "addCustom", draft: { label: "Tmp", action: "warn", matchTools: "", patterns: "foo" } });
    expect(s.expandedId).toBe("custom-tmp");
    s = run(s, { type: "discard" });
    expect(s.expandedId).toBeNull();
    expect(run(fresh(), { type: "toggleExpand", id: "secret-guard" }, { type: "discard" }).expandedId).toBe("secret-guard");
  });
  it("apply keeps baseline independent from later draft edits", () => {
    const s = run(fresh(), { type: "patch", id: "secret-guard", patch: { action: "warn" } }, { type: "apply" }, { type: "addPattern", id: "secret-guard", pattern: "zzz" });
    expect(s.baseline[0].patterns).not.toContain("zzz");
  });
  it("built-in rules show no delete button; custom ones do", () => {
    expect(view(run(fresh(), { type: "toggleExpand", id: "secret-guard" }))).not.toContain("Delete rule");
    const s = run(fresh(), { type: "addCustom", draft: { label: "Tmp", action: "warn", matchTools: "", patterns: "foo" } });
    expect(view(s)).toContain("Delete rule");
  });
});
