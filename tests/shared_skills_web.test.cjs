const { test } = require("node:test");
const assert = require("node:assert/strict");
const path = require("node:path");
const vm = require("node:vm");

const html = require("./support/web_page.cjs").dashboardPage();
const script = html.match(/<script id="fwCustomConfigScript">([\s\S]*?)<\/script>/)[1];
const entry = { id:"custom-1", name:"notes", description:"Write notes", instructions:"Review notes", enabled:true };
const data = {
  skills: [{ id:"custom-1", name:"notes", path:".agents/skills/notes/SKILL.md",
    enabled:true, trustTier:"untrusted_external", triggerDescription:"Write notes" }],
  instructions: { "custom-1":"Review notes" },
  catalog: [
    { name:"release", desc:"<b>Review</b>", source:"Claude", root:".claude/skills", enabled:false, providers:[] },
    { name:"notes", source:"Custom", enabled:true, providers:["Codex","Gemini"] }
  ]
};

function element() {
  return {
    children: [], attrs: {}, append(...items) { this.children.push(...items); },
    appendChild(child) { this.append(child); }, replaceChildren() { this.children = []; },
    setAttribute(key,value) { this.attrs[key] = value; }, addEventListener(type,cb) { this[type] = cb; }
  };
}

function panel(failPut = false) {
  const host = element();
  const requests = [];
  const document = {
    getElementById: key => key === "fwSharedSkills" ? host : null,
    createElement: element, querySelector: () => null, querySelectorAll: () => [], addEventListener() {}
  };
  const window = { addEventListener() {}, V1_ROUTES: { getSkills: "/v1/skills", putSkills: "/v1/skills" } };
  const fetch = async (url, init) => {
    assert.equal(url, "/v1/skills");
    requests.push(init);
    const failed = failPut && init.method === "PUT";
    return { ok: !failed, status: failed ? 400 : 200, text: async () => JSON.stringify(data) };
  };
  const localStorage = { getItem() { return null; }, setItem() {} };
  vm.runInNewContext(script.replace("window.fwRefreshSkills =", "window.test = {skillEntries, syncSkills}; window.fwRefreshSkills ="),
    { document, window, fetch, localStorage });
  return { host, requests, window };
}

test("installed switches preserve custom instructions and send only canonical fields", async () => {
  const { window, host, requests } = panel();
  await window.fwRefreshSkills();
  const [main, toggle] = host.children[1].children;
  assert.equal(main.children[0].children[0].textContent, "Claude");
  assert.match(main.children[1].textContent, /^\.claude\/skills .*<b>Review<\/b>/);
  assert.equal(toggle.attrs["aria-checked"], "false");
  assert.equal(window.test.skillEntries()[0].sharing, "Codex \u00b7 Gemini");
  await toggle.click();
  const put = requests.at(-1);
  assert.equal(put.method, "PUT");
  const payload = JSON.parse(put.body);
  assert.deepEqual(payload.instructions, data.instructions);
  assert.deepEqual(payload.skills[0], data.skills[0]);
  assert.equal(payload.skills[1].enabled, true);
  assert.equal(payload.skills[1].path, ".agents/skills/release/SKILL.md");
  assert.equal(Object.keys(payload.skills[1]).length, 5);
});

test("create, edit, toggle and delete use daemon bodies keyed by stable ID", async () => {
  const { window, requests } = panel();
  const sync = window.test.syncSkills;
  await sync({ ...entry, id:"new", name:"second" }, "custom");
  assert.equal(JSON.parse(requests.at(-1).body).instructions.new, entry.instructions);
  await sync({ ...entry, instructions:"Changed", enabled:false }, "custom");
  const edited = JSON.parse(requests.at(-1).body);
  assert.equal(edited.skills.length, 1);
  assert.equal(edited.skills[0].trustTier, "untrusted_external");
  assert.equal(edited.skills[0].enabled, false);
  assert.equal(edited.instructions[entry.id], "Changed");
  await sync(entry, "delete");
  assert.deepEqual(JSON.parse(requests.at(-1).body), { skills:[], instructions:{} });
});

test("failed PUT leaves the daemon snapshot intact and reports failure", async () => {
  const { window, host } = panel(true);
  assert.equal(await window.test.syncSkills(entry, "delete"), false);
  assert.equal(window.test.skillEntries().length, 1);
  assert.match(host.children[0].textContent, /Could not save/);
});
