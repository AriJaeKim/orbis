const {test} = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("node:fs").readFileSync("web/index.html", "utf8");
test("all dashboard scripts parse", () => {
  let count = 0;
  for (const [,attrs,source] of html.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/gi)) {
    if (/json|importmap/.test(attrs)) continue;
    new vm.Script(source);
    count++;
  }
  assert.ok(count);
});
test("project labels distinguish assigned providers from a resolved Auto route", () => {
  const source = html.slice(html.indexOf("  function targetLabel(t)"),html.indexOf("  function projectRecord(raw)"));
  const label = vm.runInNewContext(source + "\nprojectProviderLabel");
  assert.equal(label({target:null}),"Auto");
  assert.equal(label({}, "codex"),"Auto → codex");
  assert.equal(label({providers:["codex","claude"]}),"codex, claude");
  assert.equal(label({target:{provider:"Claude",model:"Sonnet",effort:"high"}}),"Claude · Sonnet · high");
});
test("target labels tolerate a missing provider", () => {
  const source = html.slice(html.indexOf("  function targetLabel(t)"),html.indexOf("  function projectRecord(raw)"));
  const label = vm.runInNewContext(source + "\nprojectProviderLabel");
  assert.equal(label({target:{model:"Sonnet"}}),"Auto");
  assert.equal(label({target:{}}),"Auto");
});
