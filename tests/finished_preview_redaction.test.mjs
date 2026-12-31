import test from "node:test";
import assert from "node:assert/strict";
import path from "node:path";
import vm from "node:vm";
import { dashboardPage } from "./support/web_page.cjs";

const htmlPath = path.resolve("web/index.html");
const html = dashboardPage().replace(/\r\n/g, "\n");

function extractBlock(source, signature, endMarker) {
  const start = source.indexOf(signature);
  assert.ok(start >= 0, `Could not find ${signature}`);
  const end = source.indexOf(endMarker, start);
  assert.ok(end > start, `Could not find end marker for ${signature}`);
  return source.slice(start, end + endMarker.length);
}

test("finishedClip redacts credentials before clipping (DCA1 P1)", () => {
  const redactFn = extractBlock(html, "  function redactAgentPreview(value) {", "\n  }");
  const clipFn = extractBlock(html, "  function feedText(value) {", "\n  const outputClip =");
  const finished = clipFn.slice(0, clipFn.lastIndexOf("\n"));
  const ctx = {};
  vm.createContext(ctx);
  vm.runInContext(
    `const FINISHED_PREVIEW_CHARS = 400;\n${redactFn}\n${finished}\nthis.finishedClip = finishedClip;`,
    ctx
  );

  const synthetic = [
    "Done: Authorization: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjMifQ.sig12345678",
    "api_key=sk-testsecret987654321",
    "https://user:supersecretpass@example.com/repo",
    "ghp_1234567890abcdef1234567890"
  ].join(" | ");

  const out = ctx.finishedClip(synthetic);
  assert.ok(!out.includes("eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9"), "JWT must be redacted");
  assert.ok(!out.includes("sk-testsecret987654321"), "API key must be redacted");
  assert.ok(!out.includes("supersecretpass"), "URL password must be redacted");
  assert.ok(!out.includes("ghp_1234567890abcdef1234567890"), "GitHub token must be redacted");
  assert.ok(out.includes("[REDACTED]"), "Redacted placeholder must appear");
  assert.equal(ctx.finishedClip("  normal reply  "), "normal reply");
});
