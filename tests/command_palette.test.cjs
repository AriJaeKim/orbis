const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const test = require("node:test");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");

const read = (file) => readFileSync(join(__dirname, "..", "web", "assets", file), "utf8");

function fixture(t) {
  const dom = new JSDOM('<textarea id="composerTextarea"></textarea>', { runScripts: "outside-only" });
  t.after(() => dom.window.close());
  const w = dom.window;
  w.HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  w.HTMLDialogElement.prototype.close = function () { this.open = false; };
  w.HTMLElement.prototype.scrollIntoView = () => {};
  w.sent = [];
  w.composerTextarea.addEventListener("keydown", (e) => {
    if (e.key === "Enter") w.sent.push(w.composerTextarea.value);
  });
  w.eval(read("slash_score.js"));
  w.eval(read("command_palette.js"));
  w.press = (target, key, opts) => target.dispatchEvent(new w.KeyboardEvent("keydown",
    { key, bubbles: true, cancelable: true, ...opts }));
  w.type = (value) => {
    w.fwCmdInput.value = value;
    w.fwCmdInput.dispatchEvent(new w.Event("input", { bubbles: true }));
  };
  return w;
}

test("slash at the start of the composer opens the palette, elsewhere it types", (t) => {
  const w = fixture(t);
  const ta = w.composerTextarea;
  ta.value = "a";
  ta.setSelectionRange(1, 1);
  assert.equal(w.press(ta, "/"), true);
  assert.equal(w.fwCmdPalette.hidden, true);
  ta.value = "";
  assert.equal(w.press(ta, "/", { isComposing: true }), true);
  assert.equal(w.press(ta, "/"), false);
  assert.equal(w.fwCmdInput.value, "/");
  assert.equal(w.fwCmdInput.getAttribute("aria-expanded"), "true");
});

test("an unmatched slash command is sent as typed", (t) => {
  const w = fixture(t);
  w.press(w.composerTextarea, "/");
  w.type("/compact");
  assert.equal(w.press(w.fwCmdInput, "Enter", { keyCode: 229 }), true);
  assert.equal(w.press(w.fwCmdInput, "Escape", { isComposing: true }), true);
  assert.equal(w.fwCmdPalette.open, true);
  assert.deepEqual(w.sent, []);
  w.press(w.fwCmdInput, "Enter");
  assert.deepEqual([...w.sent], ["/compact"]);
  assert.equal(w.fwCmdPalette.hidden, true);
});

test("Escape returns the typed text to the composer without sending", (t) => {
  const w = fixture(t);
  w.press(w.composerTextarea, "/");
  w.type("/the");
  w.press(w.fwCmdInput, "Escape");
  assert.equal(w.composerTextarea.value, "/the");
  assert.equal(w.sent.length, 0);
});

test("a slash palette sends commands instead of picking a thread or a scattered-letter match", (t) => {
  const titles = ["Compact the logs", "Clean old manifests, prune all cached things", "Steer the release"];
  for (const command of ["/compact", "/steer", "/cmp"]) {
    const w = fixture(t);
    w.document.body.insertAdjacentHTML("beforeend", '<div id="chatsThreadList">' + titles.map((title) =>
      '<button data-chat-tid="x"><span class="fw-chats-thread-title">' + title + "</span></button>").join("") + "</div>");
    let opened = 0;
    w.chatsThreadList.addEventListener("click", () => { opened += 1; });
    w.press(w.composerTextarea, "/");
    w.type(command);
    w.press(w.fwCmdInput, "Enter");
    assert.deepEqual([...w.sent], [command]);
    assert.equal(opened, 0);
  }
});

test("Ctrl/Cmd+K respects handled keys and modal ownership, and toggles the palette itself", t => {
  const w = fixture(t);
  const field = w.composerTextarea;
  field.addEventListener("keydown", ev => ev.preventDefault(), { once: true });
  w.press(field, "k", { ctrlKey: true });
  assert.equal(w.fwCmdPalette.hidden, true);
  assert.equal(w.press(field, "k", { ctrlKey: true, keyCode: 229 }), true);
  for (const markup of [
    '<dialog open><input></dialog>',
    '<div role="dialog" aria-modal="true" class="is-open"><input></div>',
  ]) {
    w.document.body.insertAdjacentHTML("beforeend", markup);
    const modal = w.document.body.lastElementChild;
    const input = modal.querySelector("input");
    input.focus();
    assert.equal(w.press(input, "k", { metaKey: true }), true);
    assert.equal(w.document.activeElement, input);
    assert.equal(w.fwCmdPalette.hidden, true);
    modal.remove();
  }
  assert.equal(w.press(field, "k", { metaKey: true }), false);
  assert.equal(w.fwCmdPalette.open, true);
  assert.equal(w.press(w.fwCmdInput, "k", { ctrlKey: true }), false);
  assert.equal(w.fwCmdPalette.open, false);
});

test("Ctrl+K still finds threads", (t) => {
  const w = fixture(t);
  w.document.body.insertAdjacentHTML("beforeend", '<div id="chatsThreadList"><button data-chat-tid="x">' +
    '<span class="fw-chats-thread-title">Compact the logs</span></button></div>');
  w.press(w.document.body, "k", { ctrlKey: true });
  w.type("compact");
  assert.match(w.fwCmdList.textContent, /Compact the logs/);
});

test("Shift+Enter in the slash palette inserts a newline without running actions or sending", (t) => {
  for (const cmd of ["/new", "/compact"]) {
    const w = fixture(t);
    let actions = 0;
    let inputs = 0;
    w.fwStartNewChat = () => { actions += 1; };
    const ta = w.composerTextarea;
    ta.addEventListener("input", () => { inputs += 1; });
    ta.value = "follow up";
    ta.setSelectionRange(0, 0);
    w.press(ta, "/");
    w.type(cmd);
    assert.equal(w.press(w.fwCmdInput, "Enter", { shiftKey: true, isComposing: true }), true);
    assert.equal(w.fwCmdPalette.open, true);
    assert.equal(w.press(w.fwCmdInput, "Enter", { shiftKey: true }), false);
    assert.equal(w.fwCmdPalette.hidden, true);
    assert.equal(ta.value, cmd + "\nfollow up");
    assert.equal(ta.selectionStart, cmd.length + 1);
    assert.equal(ta.selectionEnd, cmd.length + 1);
    assert.equal(inputs, 1);
    assert.equal(actions, 0);
    assert.deepEqual([...w.sent], []);
  }
});

test("plain Enter in the slash palette still executes /new or sends /compact once", (t) => {
  const w1 = fixture(t);
  let actions = 0;
  w1.fwStartNewChat = () => { actions += 1; };
  w1.composerTextarea.value = "";
  w1.press(w1.composerTextarea, "/");
  w1.type("/new");
  w1.press(w1.fwCmdInput, "Enter");
  assert.equal(actions, 1);
  assert.deepEqual([...w1.sent], []);

  const w2 = fixture(t);
  w2.composerTextarea.value = "";
  w2.press(w2.composerTextarea, "/");
  w2.type("/compact");
  w2.press(w2.fwCmdInput, "Enter");
  assert.deepEqual([...w2.sent], ["/compact"]);
});

