const assert = require("node:assert/strict");
const { execFileSync, spawnSync } = require("node:child_process");
const { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { test } = require("node:test");

const REPO_ROOT = path.resolve(__dirname, "..");
const LINT_SCRIPT = path.join(REPO_ROOT, "tools", "lint_sources.mjs");

function findEslintDir() {
  if (process.env.ORBIS_ESLINT_DIR && existsSync(path.join(process.env.ORBIS_ESLINT_DIR, "node_modules", "eslint"))) {
    return process.env.ORBIS_ESLINT_DIR;
  }
  const local = path.join(REPO_ROOT, "desktop");
  if (existsSync(path.join(local, "node_modules", "eslint"))) return local;
  return null;
}

const ESLINT_DIR = findEslintDir();

function runLint(args) {
  const full = [LINT_SCRIPT, ...args];
  if (ESLINT_DIR && !args.includes("--eslint-dir")) {
    full.push("--eslint-dir", ESLINT_DIR);
  }
  return spawnSync(process.execPath, full, { encoding: "utf8", timeout: 30000 });
}

function write(root, rel, content, crlf = false) {
  const full = path.join(root, rel);
  mkdirSync(path.dirname(full), { recursive: true });
  writeFileSync(full, crlf ? content.replace(/\n/g, "\r\n") : content, "utf8");
}

function withTemp(fn) {
  const dir = mkdtempSync(path.join(os.tmpdir(), "fw-q202-"));
  try {
    return fn(dir);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

test("Q202 flags duplicate keys, duplicate imports, and unreachable code", { skip: !ESLINT_DIR }, () => {
  withTemp((root) => {
    write(root, "desktop/src/bad.ts", [
      'import { a } from "./x";',
      'import { b } from "./x";',
      "export function demo() {",
      "  const obj = { k: a, k: b };",
      "  return obj;",
      "  console.log(1);",
      "}",
      "",
    ].join("\n"));
    const res = runLint(["--all", "--jsonl", "--repo-root", root]);
    assert.equal(res.status, 1, res.stderr);
    const rules = new Set(res.stdout.trim().split("\n").map((l) => JSON.parse(l).alias));
    assert.ok(rules.has("no-duplicate-imports"));
    assert.ok(rules.has("no-dupe-keys"));
    assert.ok(rules.has("no-unreachable"));
  });
});

test("Q202 ignores inline eslint-disable directives without false ruleless errors", { skip: !ESLINT_DIR }, () => {
  withTemp((root) => {
    write(root, "desktop/src/suppressed.ts", "export function f() {\n  return 1;\n  // eslint-disable-next-line no-unreachable\n  const dead = 2;\n}\n");
    const res = runLint(["--all", "--jsonl", "--repo-root", root]);
    assert.equal(res.status, 1, res.stderr);
    const items = res.stdout.trim().split("\n").map((l) => JSON.parse(l));
    assert.ok(items.some((item) => item.alias === "no-unreachable"));
    assert.ok(items.every((item) => item.alias && item.symbol !== "syntax"));
  });
  withTemp((root) => {
    write(root, "desktop/src/clean_with_disable.ts", [
      "/* eslint-disable no-console */",
      "// eslint-disable-next-line react-hooks/exhaustive-deps",
      "export function ok() { return 1; }",
      "",
    ].join("\n"));
    const res = runLint(["--all", "--jsonl", "--repo-root", root]);
    assert.equal(res.status, 0, res.stderr);
    assert.equal(res.stdout, "");
  });
});

test("Q202 clean fixture exits 0", { skip: !ESLINT_DIR }, () => {
  withTemp((root) => {
    write(root, "desktop/src/ok.ts", 'import { a, b } from "./x";\nexport const obj = { a, b };\n');
    const res = runLint(["--all", "--jsonl", "--repo-root", root]);
    assert.equal(res.status, 0, res.stderr);
    assert.equal(res.stdout, "");
  });
});

test("Q202 maps #part bundle diagnostics (incl. no trailing newline & empty lead part) to exact fragment file and line", { skip: !ESLINT_DIR }, () => {
  withTemp((root) => {
    write(root, "web/assets/bundles/app.js", "//#part parts/p1.js\n//#part parts/p2.js");
    write(root, "web/assets/bundles/parts/p1.js", "const ok = 1;\n");
    write(root, "web/assets/bundles/parts/p2.js", "function f() {\n  return 1;\n  const dead = 2;\n}\n");
    const res = runLint(["--all", "--jsonl", "--repo-root", root]);
    assert.equal(res.status, 1, res.stderr);
    const item = JSON.parse(res.stdout.trim());
    assert.equal(item.path, "web/assets/bundles/parts/p2.js");
    assert.equal(item.line, 3);
    assert.equal(item.alias, "no-unreachable");
  });
  withTemp((root) => {
    write(root, "web/assets/bundles/app.js", "//#part parts/empty.js\n//#part parts/bad.js\n");
    write(root, "web/assets/bundles/parts/empty.js", "");
    write(root, "web/assets/bundles/parts/bad.js", "const obj = { a: 1, a: 2 };\n");
    const res = runLint(["--all", "--jsonl", "--repo-root", root]);
    assert.equal(res.status, 1, res.stderr);
    const item = JSON.parse(res.stdout.trim());
    assert.equal(item.path, "web/assets/bundles/parts/bad.js");
    assert.equal(item.line, 1);
    assert.equal(item.alias, "no-dupe-keys");
  });
});

test("Q202 rejects unsafe #part traversal and non-.js extensions with exit 2", { skip: !ESLINT_DIR }, () => {
  withTemp((root) => {
    write(root, "web/assets/bundles/app.js", "//#part ../../secret.js\n");
    assert.equal(runLint(["--all", "--repo-root", root]).status, 2);
  });
  withTemp((root) => {
    write(root, "web/assets/bundles/app.js", "//#part parts/bad.txt\n");
    assert.equal(runLint(["--all", "--repo-root", root]).status, 2);
  });
});

test("Q202 exits 2 on malformed syntax and missing base-sha", { skip: !ESLINT_DIR }, () => {
  withTemp((root) => {
    write(root, "desktop/src/broken.ts", "export function ( { \n");
    const bad = runLint(["--all", "--repo-root", root]);
    assert.equal(bad.status, 2);
    assert.match(bad.stderr, /parse error/);
  });
  withTemp((root) => {
    execFileSync("git", ["init", "-q"], { cwd: root });
    const badBase = runLint(["--base-sha", "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef", "--repo-root", root]);
    assert.equal(badBase.status, 2);
  });
});

test("Q202 --head checks the committed diff of the checked-out commit only", { skip: !ESLINT_DIR }, () => {
  withTemp((root) => {
    const git = (...args) => execFileSync("git", ["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false", ...args], { cwd: root, encoding: "utf8" }).trim();
    const dead = "export function f() {\n  return 1;\n  const dead = 2;\n}\n";
    git("init", "-q");
    write(root, "desktop/src/old.ts", dead);
    git("add", ".");
    git("commit", "-qm", "base");
    const base = git("rev-parse", "HEAD");
    write(root, "desktop/src/new.ts", dead);
    git("add", ".");
    git("commit", "-qm", "head");
    const args = ["--base-sha", base, "--jsonl", "--repo-root", root];

    const res = runLint([...args, "--head", "HEAD"]);
    assert.equal(res.status, 1, res.stderr);
    assert.deepEqual(res.stdout.trim().split("\n").map((l) => JSON.parse(l).path), ["desktop/src/new.ts"]);

    for (const head of [base, "", "no-such-ref"]) assert.equal(runLint([...args, "--head", head]).status, 2);
    write(root, "desktop/src/old.ts", "export const ok = 1;\n");
    const dirty = runLint([...args, "--head", "HEAD"]);
    assert.equal(dirty.status, 2);
    assert.match(dirty.stderr, /uncommitted changes/);
  });
});

test("Q202 CRLF and LF produce byte-identical JSONL output", { skip: !ESLINT_DIR }, () => {
  const src = "export function f() {\n  return 1;\n  const dead = 2;\n}\n";
  withTemp((r1) => withTemp((r2) => {
    write(r1, "desktop/src/x.ts", src, false);
    write(r2, "desktop/src/x.ts", src, true);
    const o1 = runLint(["--all", "--jsonl", "--repo-root", r1]);
    const o2 = runLint(["--all", "--jsonl", "--repo-root", r2]);
    assert.equal(o1.status, 1);
    assert.equal(o2.status, 1);
    assert.equal(o1.stdout, o2.stdout);
  }));
});
