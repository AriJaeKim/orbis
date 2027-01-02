// web/index.html is a shell that lists the page partials. The daemon joins them
// (rust/crates/fw-daemon/src/web_host_routes/web_ui/index_variants.rs).
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync, readdirSync } from "node:fs";
import test from "node:test";
import { rawPage, rawShell } from "./support/web_page.cjs";

const MAX_FILE_LINES = 500;
const MAX_PAGE_BYTES = 350_000;
const DAEMON_SRC = "rust/crates/fw-daemon/src/web_host_routes/web_ui/";
const DIRECTIVE = /^<!--#part (partials\/[\w.-]+\.html)-->$/gm;
const VOID = new Set("area base br col embed hr img input link meta source track wbr".split(" "));
// Elements whose end tag HTML lets an author leave out.
const OPTIONAL_END = new Set("dd dt li optgroup option p tbody td tfoot th thead tr".split(" "));

const shell = rawShell();
const page = rawPage();
const parts = [...shell.matchAll(DIRECTIVE)].map(match => match[1]);
const files = ["index.html", ...parts].map(name => [name, readFileSync("web/" + name, "utf8")]);

// Comments and script bodies are found by indexOf scans, not by regex filters.
function withoutComments(source) {
  let kept = "";
  let done = 0;
  for (let at = source.indexOf("<!--"); at >= 0; at = source.indexOf("<!--", done)) {
    const close = source.indexOf("-->", at + 4);
    if (close < 0) break;
    kept += source.slice(done, at);
    done = close + 3;
  }
  return kept + source.slice(done);
}

/** Empties the named elements, in any letter case. Without keepTags their tags go too. */
function withoutRawText(source, names, keepTags) {
  const lower = source.replace(/[A-Z]/g, letter => letter.toLowerCase());
  let kept = "";
  let done = 0;
  for (let at = lower.indexOf("<"); at >= 0; at = lower.indexOf("<", Math.max(at + 1, done))) {
    const name = names.find(tag => lower.startsWith(tag, at + 1) && !/\w/.test(lower[at + 1 + tag.length] ?? ""));
    if (!name) continue;
    const open = lower.indexOf(">", at);
    const close = open < 0 ? -1 : lower.indexOf("</" + name + ">", open + 1);
    if (close < 0) continue;
    const end = close + name.length + 3;
    kept += keepTags ? source.slice(done, open + 1) + source.slice(close, end) : source.slice(done, at);
    done = end;
  }
  return kept + source.slice(done);
}

/** Every element closes inside the file that opens it, except the document wrapper of the shell. */
function unbalanced(source) {
  const markup = withoutRawText(withoutComments(source), ["script", "style"], true);
  const open = [];
  const problems = [];
  for (const [tag, slash, raw] of markup.matchAll(/<(\/?)([a-zA-Z][\w:-]*)(?:"[^"]*"|'[^']*'|[^'">])*>/g)) {
    const name = raw.toLowerCase();
    if (!slash) {
      if (!VOID.has(name) && !tag.endsWith("/>")) open.push(name);
      continue;
    }
    while (open.length && open.at(-1) !== name && OPTIONAL_END.has(open.at(-1))) open.pop();
    if (open.at(-1) === name) open.pop();
    else problems.push("stray </" + name + ">");
  }
  return [...problems, ...open.filter(name => !OPTIONAL_END.has(name)).map(name => "unclosed <" + name + ">")];
}

test("the shell lists every partial once, in the order the daemon embeds them", () => {
  assert.ok(parts.length > 0);
  assert.equal(shell.split("<!--#part").length - 1, parts.length, "a directive must be alone on its line");
  assert.equal(new Set(parts).size, parts.length);
  assert.deepEqual(readdirSync("web/partials").map(name => "partials/" + name).sort(), [...parts].sort());
  const table = readFileSync(DAEMON_SRC + "embedded_partials.rs", "utf8");
  const embedded = [...table.matchAll(/\(\s*"(partials\/[^"]+)",\s*include_bytes!\(\s*"[./]*web\/([^"]+)"/g)];
  assert.deepEqual(embedded.map(([, name]) => name), parts);
  assert.deepEqual(embedded.map(([, , file]) => file), parts);
});

// Line width is the file_size gate's job, which skips SVG path and data URL text.
test("the shell and each partial are short LF files with balanced tags", () => {
  for (const [name, source] of files) {
    assert.ok(source.endsWith("\n") && !source.includes("\r"), name + " must use LF and end with one");
    assert.ok(source.split("\n").length - 1 <= MAX_FILE_LINES, name + " is too long");
    assert.deepEqual(unbalanced(source), [], name);
  }
});

test("the stitched page is whole", () => {
  assert.ok(!page.includes("<!--#part"), "unresolved or nested directive");
  assert.ok(Buffer.byteLength(page) <= MAX_PAGE_BYTES);
  assert.deepEqual(unbalanced(page), []);
  const ids = [...withoutRawText(page, ["script"], false).matchAll(/<[a-z][^<>]*?\sid="([^"]+)"/g)];
  const seen = new Set();
  assert.deepEqual(ids.map(match => match[1]).filter(id => seen.size === seen.add(id).size), []);
});

test("the inline import map still matches the script hash the daemon allows", () => {
  const importmap = page.match(/<script type="importmap">([\s\S]*?)<\/script>/)[1];
  const hash = "'sha256-" + createHash("sha256").update(importmap).digest("base64") + "'";
  assert.ok(readFileSync(DAEMON_SRC + "boot.rs", "utf8").includes(hash), hash);
});
