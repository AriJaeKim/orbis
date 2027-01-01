import test from "node:test";
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import vm from "node:vm";
import { createRequire } from "node:module";
import { dashboardPage } from "./support/web_page.cjs";
const html = dashboardPage();
function block(start, end) {
  const i = html.indexOf(start), j = html.indexOf(end, i);
  assert.ok(i >= 0 && j > i);
  return html.slice(i, j);
}
test("provider errors use message, code, string or JSON", () => {
  const format = vm.runInNewContext(block("function providerErrorText(", "root.fwProviderErrorText") + "providerErrorText");
  assert.equal(format({error:{message:"Sign in",code:"unauthorized"}}),"Sign in");
  assert.equal(format({error:{code:"unauthorized"}}),"unauthorized");
  assert.equal(format("offline"),"offline");
  assert.equal(format({status:403}),'{"status":403}');
});
test("only same-host provider 401 reveals unlock", () => {
  const banner = {hidden:true};
  const ctx = {URL, input:"/v1/providers/test", document:{getElementById:()=>banner},location:{origin:"https://peer"}};
  ctx.window = {};
  vm.runInNewContext(block("window.fwCustomProvidersPath =", "function fwDemoActive(") +
    block("function notifyProvider(", "if (res.status !== 401"), ctx);
  ctx.notifyProvider({status:403});
  assert.ok(banner.hidden);
  ctx.input = "https://other/v1/providers/test";
  ctx.notifyProvider({status:401});
  assert.ok(banner.hidden);
  ctx.input = "/v1/providers-extra/script";
  ctx.notifyProvider({status:401});
  assert.ok(banner.hidden);
  ctx.input = "/v1/providers/script";
  ctx.notifyProvider({status:401});
  assert.equal(banner.hidden,false);
});
test("unlock closes Settings and focuses the existing host gate", () => {
  const calls = [];
  const handler = block('if (t.id === "fwxUnlockBtn")','if (t.id === "fwxQuickRefresh")');
  vm.runInNewContext("(()=>{"+handler+"})()",{t:{id:"fwxUnlockBtn"},window:{__fwCheckAuthGate:()=>calls.push("gate")},
    $:id=>({click:()=>calls.push(id),querySelector:()=>({focus:()=>calls.push(id)})})});
  assert.deepEqual(calls,["closeSettingsBtn","gate","fwAuthLoginOverlay"]);
});
test("host setup link follows the daemon that served the page", () => {
  const code = block("const hostLink =", "const advPane =");
  const guide = createRequire(import.meta.url)("../web/assets/connect_guide.js");
  const fallback = "http://127.0.0.1:39180/#login";
  for (const [origin, fwConnectGuide, expected] of [
    ["http://127.0.0.1:39280", guide, "http://127.0.0.1:39280/#login"],
    ["https://host.example:8447", guide, "http://127.0.0.1:39280/#login"],
    ["https://host.example:8444", guide, fallback],
    ["null", guide, fallback],
    ["http://127.0.0.1:39280", undefined, fallback],
  ]) {
    const link = {href: fallback, textContent: fallback};
    vm.runInNewContext(`{${code}}`, {shell: {querySelector: () => link}, window: {fwConnectGuide, location: {origin}}});
    assert.deepEqual(link, {href: expected, textContent: expected}, origin);
  }
});
test("fresh host setup directs owner to the local browser form", () => {
  const banner = block('id="fwxProviderUnlock"', 'class="segmented fwx-subtabs"').replace(/\s+/g, " ");
  assert.match(banner,/host computer.*http:\/\/127\.0\.0\.1:39180\/#login.*Enable Login.*recovery codes/);
  assert.doesNotMatch(banner, /run fleet-watch/);
  assert.doesNotMatch(banner,/password.*<input|auth\/(register|signup)/);
});
