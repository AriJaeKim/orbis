const test = require("node:test");
const assert = require("node:assert/strict");
const read = file => require("node:fs").readFileSync(require("node:path").join(__dirname, "../web", file), "utf8");
const html = require("./support/web_page.cjs").dashboardPage();

test("both pickers snapshot all files before WebView resets the live list", () => {
  const menu = read("assets/safe_attach_menu.js");
  const inputs = [{}, {}].map(() => ({ addEventListener(type, fn) { this[type] = fn; } }));
  let sent;
  new Function("imgInput", "fileInput", "closePopover", "handlePickedFiles",
    menu.slice(menu.indexOf("[imgInput, fileInput]"), menu.indexOf("function safeTriggerPicker")))(
    ...inputs, () => {}, files => { sent = files; });
  for (const input of inputs) {
    const files = ["a", "b", "c"];
    input.change({ target: { files, set value(v) { files.length = 0; } } });
    assert.deepEqual(sent, ["a", "b", "c"]);
    assert.equal(files.length, 0);
  }
});

test("automation timeout restores panel interaction", async () => {
  const start = html.indexOf("const AUTOMATION_TIMEOUT_MS");
  const panel = {}, output = {};
  const run = new Function("panel", "output", "AbortSignal", "fetch", "harnessBearer",
    html.slice(start, html.indexOf("const panel =", start)) +
    html.slice(html.indexOf("async function request(", start), html.indexOf("function button(", start)) +
    'return perform(() => request("/test"));');
  await run(panel, output, { timeout: ms => AbortSignal.abort(new Error("Timeout " + ms)) },
    async (_, opts) => opts.signal.throwIfAborted(), false);
  assert.equal(output.textContent, "Timeout 15000");
  assert.equal(panel.inert, false);
});

test("mobile target wraps before shrinking below its label budget", () => {
  const css = read("assets/styles/model-sheet-and-mobile-fix.css");
  assert.match(css, /#composerTargetWrap\s*\{[^}]*min-width: min\(100%, 210px\)/);
});

test("SideChat warns and retains explicitly supplied attachments", () => {
  const start = html.indexOf("if (submitOpts?.sideChat && submitOpts.attachments");
  const send = new Function("submitOpts", "showToast", html.slice(start, html.indexOf("const sentAttachments", start)));
  let notice;
  const attachments = ["a", "b"];
  assert.equal(send({ sideChat: true, attachments }, text => { notice = text; }).ok, false);
  assert.match(notice, /SideChat cannot send attachments/);
  assert.equal(attachments.length, 2);
});

test("T3 receives the selected batch and leaves unrelated drafts alone", async () => {
  const start = html.indexOf("async function sendT3Draft(");
  const selected = [{ upload_id: "a" }, { upload_id: "b" }];
  let sent, removed;
  const send = new Function("state", "window", "removeAttachments",
    html.slice(start, html.indexOf("window.__fwAttachmentsUploading =", start)) + "return sendT3Draft;")(
    { attachments: [{ upload_id: "other" }] },
    { __fwReplyT3: async (_, message, items) => { sent = items; return true; } },
    items => { removed = items; });
  assert.equal(await send({}, "", selected), true);
  assert.deepEqual(sent, selected);
  assert.notEqual(sent, selected);
  assert.deepEqual(removed, selected);
});
