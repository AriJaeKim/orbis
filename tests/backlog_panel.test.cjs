const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");

class Element {
  constructor(tag) { this.tag = tag; this.children = []; this.value = ""; }
  append(...children) { this.children.push(...children); }
  replaceChildren(...children) { this.children = children; }
  setAttribute(name, value) { this[name] = value; }
  reset() { for (const child of this.children) child.value = ""; }
  nodes() { return [this, ...this.children.flatMap(child => child.nodes())]; }
}

test("backlog panel filters, creates, transitions by ID and submits receipts", async () => {
  let panel, fail = false;
  const calls = [];
  const item = {id:"BL-0001", title:"<test>", repo:"org/app", priority:"P0",
    status:"blocked", source:"schedule:test", notes:"check logs"};
  const document = {
    getElementById: id => id === "backlogPanel" && {before: node => { panel = node; }},
    createElement: tag => new Element(tag)
  };
  const fetch = async (url, opts) => {
    calls.push([url, opts.method, opts.body && JSON.parse(opts.body)]);
    return {ok: !fail, status: fail ? 503 : 200, json: async () => ({items:[item], counts:{total:1}})};
  };
  const src = fs.readFileSync(require.resolve("../web/assets/backlog_panel.js"), "utf8");
  vm.runInNewContext(src, {document, fetch, URLSearchParams});
  await new Promise(resolve => setImmediate(resolve));
  const find = label => panel.nodes().find(n => n.textContent === label || n["aria-label"] === label);
  const submit = form => form.onsubmit({preventDefault() {}});
  assert.deepEqual(calls[0].slice(0,2), ["/v1/backlog?limit=25&offset=0","GET"]);
  for (const text of ["P0","schedule:test","check logs"," BL-0001 · <test>"]) assert.ok(find(text));
  const filter = find("Filter by status");
  filter.value = "blocked";
  await filter.onchange();
  assert.match(calls.at(-1)[0], /status=blocked/);
  item.status = "todo";
  await find("Unblock → todo").onclick();
  assert.deepEqual(calls.at(-2), ["/v1/backlog","POST",{id:item.id, action:"unblock"}]);
  await find("Approve → in progress").onclick();
  assert.equal(calls.at(-2)[2].action, "approve");
  find("Title").value = "New";
  find("Repository").value = "org/app";
  await submit(panel.nodes().find(n => n.tag === "form"));
  assert.deepEqual(calls.at(-2)[2], {title:"New", repo:"org/app", priority:"P2",
    status:"todo", notes:null, source:"web_backlog"});
  for (const [label, kind] of [["Complete","merged_pr"],["Drop","dropped_by_ariel"]]) {
    const form = panel.nodes().find(n => n.children.includes(find(label))).children[1];
    form.children[0].value = "org/app#12";
    form.children[1].value = "reviewed";
    await submit(form);
    const [url, method, body] = calls.at(-2);
    assert.equal(url, "/v1/backlog/BL-0001/close");
    assert.equal(method, "POST");
    assert.equal(body.receipt.kind, kind);
    assert.equal(body.receipt.note, "reviewed");
    assert.ok(Date.parse(body.receipt.at));
  }
  fail = true;
  await find("Refresh").onclick();
  assert.match(panel.nodes().find(n => n.role === "status").textContent, /unavailable/);
});
