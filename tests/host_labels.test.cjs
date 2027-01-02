const { test } = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const vm = require("node:vm");

const ROOT = join(__dirname, "..");
const source = readFileSync(join(ROOT, "web/assets/host_labels.js"), "utf8");
const page = require("./support/web_page.cjs").dashboardPage().replace(/\r\n/g, "\n");

function load(rows = [], delegates = []) {
  const badge = { hidden: true, textContent: "", title: "" };
  const window = { __fwAllThreads: rows, __fwAllDelegates: delegates };
  const document = {
    getElementById: id => id === "orchHost" ? badge : null,
    createElement: tag => ({ tag }),
  };
  vm.runInNewContext(source, { window, document });
  return { host: window.fwHost, badge };
}

test("rows name the local or remote computer that runs them", () => {
  const { host } = load();
  assert.equal(host.name({ id: "new" }), "", "nothing is claimed before the daemon names itself");
  host.learn([
    { id: "delegate:d1", host_name: "office" },
    { id: "r1", host_name: "office", target_node: "office.example" },
    { id: "thread_1", host_name: "desk" },
  ]);
  assert.equal(host.name({ id: "new" }), "desk");
  assert.equal(host.name({ host_name: "office", target_node: "office.example" }), "office");
  assert.equal(host.name({ target_node: "office.example.ts.net" }), "office");
  assert.equal(host.name({ target_node: "100.64.0.2" }), "100.64.0.2");
  assert.equal(host.name({ _t3Thread: { host_name: "laptop" } }), "laptop");
  assert.equal(
    host.name({
      host_name: "Ariels-PC",
      remoteChild: { label: "DESKTOP-5PR6M9A", environmentId: "env-5pr" },
    }),
    "DESKTOP-5PR6M9A",
    "remoteChild.label overrides parent host_name",
  );
  assert.equal(
    host.name({ host_name: "Ariels-PC", remote_host: "DESKTOP-5PR6M9A.tail.ts.net" }),
    "DESKTOP-5PR6M9A",
    "remote_host overrides parent host_name",
  );
  assert.equal(
    host.name({ host_name: "Ariels-PC", target_node: "DESKTOP-5PR6M9A.tail.ts.net" }),
    "DESKTOP-5PR6M9A",
    "remote target_node overrides parent host_name",
  );
  assert.equal(
    host.name({ host_name: "Ariels-PC", remote_environment_id: "env-remote-5pr" }),
    "env-remote-5pr",
    "remote_environment_id is used when no remote host label is set",
  );
  assert.equal(
    host.name({ host_name: "Ariels-PC", target_node: "local" }),
    "Ariels-PC",
    "local target_node falls back to parent/local host_name",
  );
  assert.equal(
    host.name({ target_node: "auto" }),
    "desk",
    "auto target_node falls back to learned local host",
  );
  const badge = host.node({ host_name: "office" });
  assert.deepEqual([badge.tag, badge.textContent, badge.title], ["span", "office", "Runs on office"]);
});

test("a computer name cannot add markup", () => {
  const markup = load().host.html({ host_name: `<img src=x onerror="a('b')">&` });
  assert.equal((markup.match(/</g) || []).length, 2, markup);
  assert.doesNotMatch(markup, /onerror="/);
  assert.equal(load().host.html({}), "");
});

test("the thread header follows the open thread", () => {
  const { host, badge } = load(
    [{ id: "main-console", host_name: "desk" }], [{ id: "d1", host_name: "office", target_node: "office" }]);
  host.learn([{ id: "main-console", host_name: "desk" }]);
  host.header("main-console");
  assert.deepEqual([badge.hidden, badge.textContent, badge.title], [false, "desk", "Runs on desk"]);
  host.header("delegate:d1");
  assert.equal(badge.textContent, "office");
  host.header(null);
  assert.deepEqual([badge.hidden, badge.textContent], [true, ""]);
});

test("Running now, thread lists, workers and the header use the label", () => {
  const between = (start, end) => {
    const from = page.indexOf(start);
    assert.ok(from >= 0, start);
    return page.slice(from, page.indexOf(end, from));
  };
  assert.match(between('row.className = "orch-feed-run"', "row.appendChild(snipSpan)"), /fwHost\?\.node\(it\)/);
  assert.match(between("  function t3Row(thread)", "  function t3Recent()"), /fwHost\?\.html\(thread\)/);
  assert.match(between("  function renderThreadList(items, isSearch) {", "const rowBtnHtml"), /fwHost\?\.html\(t\)/);
  assert.match(between("  function buildDelegateItem(", "  function collectRunningIdSet("), /host_name: d\.host_name/);
  assert.match(between("  function setActiveChatThread(tid)", "  function clearThreadLoad("), /fwHost\?\.header\(tid\)/);
  assert.match(between("sbWorkersList.innerHTML = filtered.map", "sbWorkersList.querySelectorAll"), /it\.host/);
});
