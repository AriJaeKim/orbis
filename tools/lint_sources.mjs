#!/usr/bin/env node
/**
 * Q202: Static TS/JS & #part-mapped web/ ESLint checker using existing desktop node_modules.
 * Rules: no-dupe-keys, no-duplicate-imports, no-unreachable.
 * Exit codes: 0 clean, 1 violation(s), 2 malformed input / missing base / setup error.
 */
import { createRequire } from "node:module";
import { existsSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url));
const DEFAULT_ROOT = path.resolve(SCRIPT_DIR, "..");
const PART_RE = /^(?:\/\/|\/\*)#part ([\w./-]+?)[ \t]*(?:\*\/)?[ \t]*\n/gm;
const JS_EXTS = new Set([".js", ".jsx", ".mjs", ".cjs", ".ts", ".tsx", ".mts", ".cts"]);
const SKIP_DIRS = new Set([".git", "node_modules", "target", "dist", "build", "__pycache__"]);

const Q202_RULES = {
  "no-dupe-keys": "error",
  "no-duplicate-imports": "error",
  "no-unreachable": "error",
};

const normLf = (s) => s.replace(/\r\n/g, "\n").replace(/\r/g, "\n");
const toPosix = (p) => p.replace(/\\/g, "/");

function parseArgs(argv) {
  const opts = { all: false, baseSha: null, jsonl: null, repoRoot: DEFAULT_ROOT, desktopRoot: null };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--all") opts.all = true;
    else if (a === "--base-sha") opts.baseSha = argv[++i] ?? "";
    else if (a === "--repo-root") opts.repoRoot = path.resolve(argv[++i] ?? "");
    else if (a === "--desktop-root") opts.desktopRoot = path.resolve(argv[++i] ?? "");
    else if (a === "--jsonl") {
      const nxt = argv[i + 1];
      if (nxt && !nxt.startsWith("--")) { opts.jsonl = nxt; i++; }
      else opts.jsonl = "-";
    } else {
      throw new Error(`unknown argument: ${a}`);
    }
  }
  return opts;
}

function loadEslintTools(repoRoot, explicitDesktopRoot) {
  const candidates = [
    explicitDesktopRoot && path.join(explicitDesktopRoot, "package.json"),
    process.env.ORBIS_DESKTOP_NODE_MODULES && path.join(path.dirname(process.env.ORBIS_DESKTOP_NODE_MODULES), "package.json"),
    path.join(repoRoot, "desktop", "package.json"),
  ].filter(Boolean);
  for (const pkgPath of candidates) {
    if (!existsSync(pkgPath)) continue;
    try {
      const req = createRequire(pkgPath);
      const eslintPkg = req("eslint");
      const tsParser = req("@typescript-eslint/parser");
      return { Linter: eslintPkg.Linter, tsParser };
    } catch {
      continue;
    }
  }
  throw new Error("cannot resolve eslint and @typescript-eslint/parser via desktop/package.json");
}

function listFiles(dir, root, exts) {
  if (!existsSync(dir)) return [];
  const out = [];
  const walk = (cur) => {
    for (const entry of readdirSync(cur)) {
      if (SKIP_DIRS.has(entry)) continue;
      const full = path.join(cur, entry);
      const st = statSync(full);
      if (st.isDirectory()) walk(full);
      else if (exts.has(path.extname(entry))) out.push(full);
    }
  };
  walk(dir);
  return out.sort((a, b) => toPosix(path.relative(root, a)).localeCompare(toPosix(path.relative(root, b))));
}

function resolveBaseCommit(repoRoot, rev) {
  if (!rev) throw new Error("empty --base-sha");
  try {
    const sha = execFileSync("git", ["rev-parse", "--verify", `${rev}^{commit}`], {
      cwd: repoRoot, encoding: "utf8", timeout: 30000, stdio: ["ignore", "pipe", "pipe"],
    }).trim();
    if (sha.length !== 40) throw new Error(`invalid commit SHA: ${sha}`);
    return sha;
  } catch (err) {
    throw new Error(`missing or invalid --base-sha ${rev}: ${err.message}`);
  }
}

function changedFiles(repoRoot, baseSha) {
  const out = execFileSync("git", ["diff", "--name-only", "--no-renames", baseSha], {
    cwd: repoRoot, encoding: "utf8", timeout: 30000, stdio: ["ignore", "pipe", "pipe"],
  });
  return new Set(normLf(out).split("\n").map((s) => s.trim()).filter(Boolean).map(toPosix));
}

function buildWebEntries(repoRoot) {
  const webRoot = path.join(repoRoot, "web");
  if (!existsSync(webRoot)) return [];
  const entries = [];
  const bundlesDir = path.join(webRoot, "assets", "bundles");
  const coveredParts = new Set();

  if (existsSync(bundlesDir)) {
    for (const name of readdirSync(bundlesDir).sort()) {
      if (!name.endsWith(".js") && !name.endsWith(".mjs")) continue;
      const full = path.join(bundlesDir, name);
      if (!statSync(full).isFile()) continue;
      const text = normLf(readFileSync(full, "utf8"));
      const parts = [...text.matchAll(PART_RE)].map((m) => m[1]);
      if (parts.length > 0) {
        let code = "";
        const origins = [];
        for (const part of parts) {
          const partFull = path.join(bundlesDir, part);
          const partRel = toPosix(path.relative(repoRoot, partFull));
          if (!existsSync(partFull)) {
            throw new Error(`missing #part fragment ${partRel} referenced by web/assets/bundles/${name}`);
          }
          coveredParts.add(partRel);
          const partText = normLf(readFileSync(partFull, "utf8"));
          const lines = partText.split("\n");
          if (partText.endsWith("\n")) lines.pop();
          for (let i = 0; i < lines.length; i++) {
            origins.push({ path: partRel, line: i + 1 });
          }
          code += partText.endsWith("\n") ? partText : partText + "\n";
        }
        entries.push({
          displayPath: toPosix(path.relative(repoRoot, full)),
          code,
          origins,
          sourceType: name.endsWith(".mjs") ? "module" : "script",
        });
      }
    }
  }

  for (const full of listFiles(path.join(webRoot, "assets"), repoRoot, new Set([".js", ".mjs", ".cjs"]))) {
    const rel = toPosix(path.relative(repoRoot, full));
    if (coveredParts.has(rel)) continue;
    const text = normLf(readFileSync(full, "utf8"));
    if ([...text.matchAll(PART_RE)].length > 0) continue;
    const isModule = full.endsWith(".mjs") || /^\s*(?:import|export)\s/m.test(text);
    entries.push({
      displayPath: rel,
      code: text,
      origins: null,
      sourceType: isModule ? "module" : "script",
    });
  }
  return entries;
}

function runLint(opts) {
  const { Linter, tsParser } = loadEslintTools(opts.repoRoot, opts.desktopRoot);
  const linter = new Linter({ configType: "flat", cwd: opts.repoRoot });
  let filterSet = null;
  if (opts.baseSha) {
    const sha = resolveBaseCommit(opts.repoRoot, opts.baseSha);
    if (!opts.all) filterSet = changedFiles(opts.repoRoot, sha);
  } else if (!opts.all) {
    throw new Error("pass either --all or --base-sha <SHA>");
  }

  const targets = [];
  for (const sub of ["desktop/src", "mobile/src"]) {
    for (const full of listFiles(path.join(opts.repoRoot, sub), opts.repoRoot, JS_EXTS)) {
      const rel = toPosix(path.relative(opts.repoRoot, full));
      if (filterSet && !filterSet.has(rel)) continue;
      targets.push({
        displayPath: rel,
        code: normLf(readFileSync(full, "utf8")),
        origins: null,
        sourceType: "module",
      });
    }
  }
  for (const entry of buildWebEntries(opts.repoRoot)) {
    if (filterSet && !filterSet.has(entry.displayPath) && !(entry.origins && entry.origins.some((o) => filterSet.has(o.path)))) {
      continue;
    }
    targets.push(entry);
  }

  const diags = [];
  for (const target of targets) {
    const config = [{
      files: ["**/*.{js,jsx,mjs,cjs,ts,tsx,mts,cts}"],
      languageOptions: {
        parser: tsParser,
        ecmaVersion: "latest",
        sourceType: target.sourceType,
        parserOptions: { ecmaFeatures: { jsx: /\.[jt]sx$/.test(target.displayPath) } },
      },
      rules: Q202_RULES,
    }];
    const messages = linter.verify(target.code, config, { filename: path.basename(target.displayPath) });
    for (const m of messages) {
      if (m.fatal) {
        const origin = target.origins?.[Math.max(0, (m.line || 1) - 1)] ?? { path: target.displayPath, line: m.line || 1 };
        throw new Error(`parse error in ${origin.path}:${origin.line}:${m.column || 1}: ${m.message}`);
      }
      const origin = target.origins?.[Math.max(0, (m.line || 1) - 1)] ?? { path: target.displayPath, line: m.line || 1 };
      diags.push({
        rule: "Q202",
        alias: m.ruleId || "",
        severity: "error",
        path: origin.path,
        line: origin.line,
        column: m.column || 1,
        symbol: m.ruleId || "syntax",
        base: 0,
        actual: 1,
        baselined: false,
        fix: `${m.ruleId || "eslint"}: ${m.message}`,
      });
    }
  }

  diags.sort((a, b) =>
    a.rule.localeCompare(b.rule) ||
    a.path.localeCompare(b.path) ||
    a.line - b.line ||
    a.column - b.column ||
    a.symbol.localeCompare(b.symbol),
  );
  return diags;
}

try {
  const opts = parseArgs(process.argv.slice(2));
  const diags = runLint(opts);
  if (opts.jsonl !== null) {
    const payload = diags.map((d) => JSON.stringify(d, Object.keys(d).sort())).join("\n") + (diags.length ? "\n" : "");
    if (opts.jsonl === "-") process.stdout.write(payload);
    else writeFileSync(opts.jsonl, payload, "utf8");
    for (const d of diags.slice(0, 20)) {
      process.stderr.write(`Q202/${d.alias} error ${d.path}:${d.line}:${d.column}: ${d.fix}\n`);
    }
  } else {
    for (const d of diags) {
      process.stderr.write(`Q202/${d.alias} error ${d.path}:${d.line}:${d.column}: ${d.fix}\n`);
    }
  }
  process.exit(diags.length ? 1 : 0);
} catch (err) {
  process.stderr.write(`error: ${err.message}\n`);
  process.exit(2);
}
