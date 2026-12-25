// @vitest-environment jsdom
import { expect, it, vi } from "vitest";
import { html as dashboardHtml } from "./webDashboardFixture";

it("imports, saves, reloads and dispatches a Core through the live composer", async () => {
  const fsMod = "node:fs";
  const fs = await import(/* @vite-ignore */ fsMod);
  const html = dashboardHtml;
  const schema = JSON.parse(fs.readFileSync("../docs/custom-core.schema.json","utf8"));
  const items: unknown[] = [];
  const requests: unknown[] = [];
  const api = async (path: string, init: RequestInit) => {
    const data = init.body && JSON.parse(String(init.body));
    if (path === "/v1/prompt") requests.push(data);
    else if (path === "/v1/cores" && init.method === "POST") items.push(data);
    else expect(["/v1/cores/template","/v1/cores"]).toContain(path);
    return {ok:true, json:async () => path.endsWith("/template") ? {schema} :
      path === "/v1/prompt" ? {ok:true,reply:"Ready",model:"Example"} : {presets:[],items}};
  };
  const mount = async () => {
    const doc = document.implementation.createHTMLDocument();
    const parsed = new DOMParser().parseFromString(html, "text/html");
    doc.body.append(parsed.getElementById("userCores")!);
    const select = doc.createElement("select");
    select.dataset.userCore = "chat";
    doc.body.append(select);
    const win = Object.assign(new EventTarget(), {showToast:vi.fn()});
    new Function("window","document","fetch",html.split('<script id="userCoreEditor">')[1].split("</script>")[0])(win,doc,api);
    const editor = doc.getElementById("userCores") as HTMLDetailsElement;
    editor.open = true;
    editor.dispatchEvent(new Event("toggle"));
    await vi.waitFor(() => expect(doc.getElementById("coreSave")!.onclick).toBeTruthy());
    return {doc,win,select};
  };
  const {doc} = await mount();
  const core = {...schema.examples[0],name:"<img src=x>"};
  (doc.getElementById("corePaste") as HTMLTextAreaElement).value = JSON.stringify(core);
  doc.getElementById("coreImport")!.click();
  doc.getElementById("coreSave")!.click();
  await vi.waitFor(() => expect(items).toEqual([core]));
  const {win,doc:next,select} = await mount();
  expect(select.options[1].textContent).toContain(core.name);
  expect(next.querySelector("img")).toBeNull();
  select.value = core.id;
  const source = html.slice(html.indexOf("async function submitComposer("),html.indexOf("const onboardingDraft ="));
  const send = new Function("window","document","$","fetch",`
    const state = { attachments: [] }, apiProfiles = new Map();
    let activePromptAbort;
    const resolveComposerSelection = () => ({ provider: "Auto" });
    const showToast = window.showToast, openPromptConsoleForSubmission = () => {};
    const getAskClarify = () => false, getDelegationSummary = () => "";
    ${source}
    return submitComposer;
  `)(win,next,() => next.createElement("div"),api);
  await send("Check the change");
  expect(requests).toMatchObject([{core_id:core.id,prompt:"Check the change"}]);
});
