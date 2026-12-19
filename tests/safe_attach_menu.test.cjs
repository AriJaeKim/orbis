const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const menu = fs.readFileSync(path.join(__dirname, "../web/assets/safe_attach_menu.js"), "utf8");

function setup(clipboard = {}) {
  const elements = new Map();
  const attached = [], notices = [];
  function element() {
    return {
      style: {}, value: "", events: {},
      addEventListener(name, handler) { this.events[name] = handler; },
      setAttribute() {}, click() {}, focus() {},
      dispatchEvent(event) { this.lastEvent = event.type; },
      querySelector(selector) {
        const button = element();
        elements.set(selector.slice(1), button);
        return button;
      },
      cloneNode() { return Object.assign(element(), { id: this.id }); },
      replaceWith(next) { elements.set(this.id, next); },
    };
  }
  const get = id => elements.get(id);
  const document = {
    body: { appendChild(node) { elements.set(node.id, node); } },
    createElement: element, getElementById: get, querySelectorAll: () => [], addEventListener() {},
  };
  const textarea = element();
  elements.set("composerTextarea", textarea);
  let draft = {};
  const window = {
    __fwActiveChatThreadId: "A", __fwAttachmentDraft: () => draft,
    fwAttachFiles(files) { attached.push(...files); },
    showToast(message) { notices.push(message); },
  };
  new Function("window", "document", "navigator", menu)(window, document, { clipboard });
  const click = id => get(id).events.click({ preventDefault() {}, stopPropagation() {} });
  return {
    get, click, textarea, attached, notices, window,
    switchDraft(thread = "B") { draft = {}; window.__fwActiveChatThreadId = thread; },
    paste: () => click("fwAttachPasteBtn"),
  };
}

const image = { types: ["image/png"], getType: async () => new Blob(["photo"]) };

test("a thread change while reading the clipboard refuses the image and allows retry", async () => {
  const read = Promise.withResolvers();
  const ui = setup({ read: () => read.promise });
  const paste = ui.paste();
  ui.switchDraft();
  read.resolve([image]);
  await paste;
  assert.deepEqual(ui.attached, []);
  assert.match(ui.notices[0], /changed.*try again/i);
  await ui.paste();
  assert.deepEqual(ui.attached.map(file => file.name), ["clipboard-1.png"]);
});

test("a replacement draft during image decoding cancels the whole batch", async () => {
  const started = Promise.withResolvers(), blob = Promise.withResolvers();
  const ui = setup({ read: async () => [image, {
    ...image, getType() { started.resolve(); return blob.promise; },
  }] });
  const paste = ui.paste();
  await started.promise;
  ui.switchDraft("A");
  blob.resolve(new Blob(["second"]));
  await paste;
  assert.deepEqual(ui.attached, []);
  assert.match(ui.notices[0], /changed.*try again/i);
});

test("delayed text never edits the next thread even if the draft object is still shared", async () => {
  const text = Promise.withResolvers();
  const ui = setup({ readText: () => text.promise });
  const paste = ui.paste();
  ui.window.__fwActiveChatThreadId = "B";
  ui.textarea.value = "B's draft";
  text.resolve("private");
  await paste;
  assert.equal(ui.textarea.value, "B's draft");
  assert.equal(ui.textarea.lastEvent, undefined);
  assert.match(ui.notices[0], /changed.*try again/i);
  await ui.paste();
  assert.equal(ui.textarea.value, "B's draft\nprivate");
  assert.equal(ui.textarea.lastEvent, "input");
});

for (const [button, id] of [["fwAttachPhotosBtn", "fwSafeImageInput"], ["fwAttachFilesBtn", "fwSafeFileInput"]]) {
  test(`${id} refuses a delayed choice after switching threads and resets for retry`, () => {
    const ui = setup();
    ui.click(button);
    ui.switchDraft();
    const input = ui.get(id);
    input.files = ["private"];
    input.value = "private";
    input.events.change({ target: input });
    assert.equal(input.value, "");
    assert.deepEqual(ui.attached, []);
    assert.match(ui.notices[0], /changed.*try again/i);
    ui.click(button);
    ui.get(id).events.change({ target: { files: ["one", "two"] } });
    assert.deepEqual(ui.attached, ["one", "two"]);
  });

  test(`${id} cannot retarget an outstanding selection when reopened in B`, () => {
    const ui = setup();
    ui.click(button);
    const first = ui.get(id);
    ui.switchDraft();
    ui.click(button);
    first.events.change({ target: { files: ["from A"] } });
    assert.deepEqual(ui.attached, []);
    assert.match(ui.notices[0], /changed.*try again/i);
    ui.get(id).events.change({ target: { files: ["from B"] } });
    assert.deepEqual(ui.attached, ["from B"]);
  });
}
