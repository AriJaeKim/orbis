const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const { bundle } = require("./support/web_page.cjs");

const dashboard = bundle("dashboard.js");
const composer = new vm.Script(dashboard.slice(dashboard.indexOf("function syncPromptConsoleWithLive("),
  dashboard.indexOf("const onboardingDraft =")));

function setup(t) {
  const dom = new JSDOM(`
    <input id="orbitPromptInput"><textarea id="composerTextarea"></textarea>
    <input id="composerEnv"><div id="composerOutput"></div>
    <div id="composerOutputMeta"></div><div id="composerOutputBody"></div>
    <div id="orbitPromptReceipt"><span id="orbitPromptReceiptText"></span></div>
  `, { runScripts: "outside-only" });
  const { window } = dom;
  t.after(() => window.close());
  const $ = id => window.document.getElementById(id);
  const requests = [];
  const creation = Promise.withResolvers();
  const started = Promise.withResolvers();
  const input = $("orbitPromptInput");
  input.value = "  First prompt  ";
  Object.assign(window, {
    $, state: { attachments: [] }, apiProfiles: new Map(), __fwActiveChatThreadId: "a",
    __fwEnsureConversationThread(prompt) {
      started.resolve(prompt);
      return creation.promise;
    },
    fwReplySettings: { projectFor() {}, notify() {} },
    resolveComposerSelection: () => ({ provider: "Auto", model: "Auto" }),
    showToast() {}, getAskClarify() {}, getDelegationSummary() {}, updateGoalClarity() {},
    async fetch(url, init) {
      requests.push(JSON.parse(init.body).prompt);
      return Response.json({ ok: true, reply: "Answer" });
    }
  });
  composer.runInContext(dom.getInternalVMContext());
  window.initPromptConsoleUi();
  return { window, input, creation, started: started.promise, requests,
    edit(value) {
      input.value = value;
      input.dispatchEvent(new window.Event("input", { bubbles: true }));
    }
  };
}

for (const [name, change, expected] of [
  ["clears an untouched submission", () => {}, ""],
  ["keeps a new draft", h => h.edit("Next draft"), "Next draft"],
  ["keeps identical text typed again", h => { h.edit(""); h.edit("  First prompt  "); }, "  First prompt  "],
  ["keeps a programmatic whitespace edit", h => { h.input.value = "First prompt "; }, "First prompt "]
]) {
  test("Orbit " + name + " while the first prompt creates a thread", async t => {
    const h = setup(t);
    const result = h.window.submitComposer(h.input.value);
    assert.equal(await h.started, "First prompt");
    assert.deepEqual(h.requests, []);
    change(h);
    h.creation.resolve({ threadId: "a" });
    const response = await result;
    assert.equal(response.ok, true, response.error);
    assert.deepEqual(h.requests, ["First prompt"]);
    assert.equal(h.input.value, expected);
    assert.match(h.window.document.getElementById("orbitPromptReceiptText").textContent, /Answer/);
  });
}

test("a failed thread creation keeps the submitted Orbit draft", async t => {
  const h = setup(t);
  const result = h.window.submitComposer(h.input.value);
  await h.started;
  h.creation.reject(new Error("Thread unavailable"));
  assert.equal((await result).error, "Thread unavailable");
  assert.deepEqual(h.requests, []);
  assert.equal(h.input.value, "  First prompt  ");
});

test("the original send leaves a replacement Orbit input alone", async t => {
  const h = setup(t);
  const result = h.window.submitComposer(h.input.value);
  await h.started;
  const replacement = h.input.cloneNode();
  h.input.replaceWith(replacement);
  h.creation.resolve({ threadId: "a" });
  assert.equal((await result).ok, true);
  assert.equal(replacement.value, "  First prompt  ");
});

test("a side chat redirect keeps an identical retyped Orbit draft", async t => {
  const h = setup(t);
  const result = h.window.submitComposer(h.input.value);
  await h.started;
  h.edit("");
  h.edit("  First prompt  ");
  h.creation.resolve({ routedToSideChat: true });
  assert.equal((await result).routedToSideChat, true);
  assert.deepEqual(h.requests, []);
  assert.equal(h.input.value, "  First prompt  ");
});

test("a project submission does not own the Orbit input", async t => {
  const h = setup(t);
  const result = await h.window.fwSubmitProjectPrompt({ id: "p", mainThreadId: "a" }, h.input.value);
  assert.equal(result.ok, true, result.error);
  assert.equal(h.input.value, "  First prompt  ");
});

test("a destination receipt cannot clear an identical retyped Orbit draft", async t => {
  const h = setup(t);
  h.window.__fwSelectedDestination = () => ({ mainThreadId: "project" });
  h.window.__fwOrchDispatchPrompt = () => h.creation.promise;
  const result = h.window.submitComposer(h.input.value);
  h.edit("");
  h.edit("  First prompt  ");
  h.creation.resolve({ ok: true });
  assert.equal((await result).ok, true);
  assert.equal(h.input.value, "  First prompt  ");
});
