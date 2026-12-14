const {test} = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("node:fs").readFileSync("web/index.html", "utf8");

function between(start, end) {
  const from = html.indexOf(start);
  assert.ok(from >= 0, "missing: " + start);
  const to = html.indexOf(end, from);
  assert.ok(to > from, "missing: " + end);
  return html.slice(from, to);
}

test("loops UI treats only an executing scheduler as running", () => {
  const source = between("  let loopsScheduler = null;", "  let loopsLiveMap");
  const probe = (status) =>
    vm.runInNewContext(source + "\nloopsScheduler = " + JSON.stringify(status) + ";\nloopsNotRunning()");
  assert.equal(probe(null), false, "older daemon without the field is not flagged");
  assert.equal(probe({mode: "executing", executes: true}), false);
  assert.equal(probe({mode: "record_only", executes: false}), true);
  assert.equal(probe({mode: "edit_only", executes: false}), true);
  assert.equal(probe({mode: "disabled", executes: false}), true);
});

test("enabled loops the daemon will not run are not counted active", () => {
  const counted = between("const activeCount = allItems.filter(", ";");
  const filter = vm.runInNewContext("(allItems) => " + counted.replace("const activeCount = ", ""));
  const items = [
    {enabled: true, runs: true},
    {enabled: true, runs: null},
    {enabled: true, runs: false},
    {enabled: false, runs: false},
  ];
  assert.equal(filter(items), 2);
});

test("loop catalog reads daemon scheduler status and effective_active", () => {
  const fetchSource = between("  async function fetchLoopsCatalog()", "  // Wire Loop Editor controls");
  assert.match(fetchSource, /loopsScheduler = \(res\.ok && res\.data && res\.data\.scheduler\) \|\| null/);
  assert.match(fetchSource, /NOT running: scheduler is/);
  assert.match(html, /live\.effective_active/);
  assert.match(html, /"Not running · "/);
});
