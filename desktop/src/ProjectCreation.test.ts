// @vitest-environment jsdom
import { beforeAll, beforeEach, expect, it, vi } from "vitest";

let html: string;
beforeAll(async () => {
  const fsMod = "node:fs";
  const fs = await import(/* @vite-ignore */ fsMod);
  html = fs.readFileSync("../web/index.html", "utf8");
});
const rows = new Map<string, Record<string, unknown>>();
const turns: Record<string, unknown>[] = [];
beforeEach(() => { rows.clear(); turns.length = 0; localStorage.clear(); });

function section(start: string, end: string) {
  const i = html.indexOf(start);
  const j = html.indexOf(end, i);
  if (i < 0 || j < 0) throw Error(start);
  return html.slice(i, j);
}

async function mount() {
  const doc = document.implementation.createHTMLDocument();
  doc.body.innerHTML = section('<button class="keycap-btn is-accent" id="fwNewProjectToggleBtn"', '<details class="fw-declutter-details" id="fwProjDirectoryDetails"')
    + '<div id="fwProjDetTitle"></div><button id="fwProjDetOrchSel"></button><button id="fwProjContinue"></button>'
    + '<div class="orch-t3-quick-bar"></div><div id="settingsPageGeneral"></div><div id="fwProjDocsList"></div>'
    + section('<dialog id="fwModelSheet"', '<script id="fwModelSheetScript">');
  const get = (id: string) => doc.getElementById(id) as HTMLInputElement;
  const app = Object.assign(new EventTarget(), {
    location: { protocol: "http:" }, showToast: vi.fn(),
    fwReplySettings: { mountProject: vi.fn(), notify: vi.fn(), projectFor: vi.fn() },
    matchMedia: () => ({ matches: true }), clearTimeout, setTimeout,
    FW_T3_MODEL_CATALOG: [{ provider: "Codex", id: "example-model", label: "Example", efforts: ["low", "high"] }],
    __fwActiveChatThreadId: "",
    __fwLoadChatThread: vi.fn(async (id: string) => { app.__fwActiveChatThreadId = id; }),
  });
  const live = Reflect.get(globalThis, "process").env;
  const transport = async (url: string, init: RequestInit): Promise<Pick<Response, "ok" | "json">> => {
    const data = JSON.parse(String(init.body || "{}"));
    if (live.ORBIS_TEST_PORT) {
      const response = await fetch("http://127.0.0.1:" + Number(live.ORBIS_TEST_PORT) + url, {
        ...init, signal: undefined, headers: { ...init.headers, Authorization: "Bearer " + live.ORBIS_TEST_BEARER },
      });
      const result = await response.clone().json();
      if (!response.ok) throw Error(url + " " + JSON.stringify(result));
      if (result.project) rows.set(result.project.id, result.project);
      if (url === "/api/prompt") {
        turns.push(data);
        const thread = await transport("/v1/threads/" + data.thread_id, { method: "GET" });
        const transcript = await thread.json();
        expect(transcript.thread.messages.at(-1).content).toBe("Recorded");
      }
      return response;
    }
    const ok = (value: unknown) => ({ ok: true, json: async () => JSON.parse(JSON.stringify(value)) });
    if (url === "/api/prompt") {
      turns.push(data);
      return ok({ ok: true, reply: "Ready", model: data.model, thread_id: data.thread_id });
    }
    expect(url).toMatch(/^\/v1\/projects/);
    if (init.method === "GET") return ok({ projects: [...rows.values()], roots: ["demo"] });
    const id = data.id || url.split("/").pop();
    const old = rows.get(id);
    if (init.method === "PATCH") expect(data.expectedRevision).toBe(old?.revision);
    const project = { ...old, ...data, id, revision: Number(old?.revision || 0) + 1, mainThreadId: "proj_" + id, ragProjectId: id };
    rows.set(id, project);
    return ok({ project });
  };
  for (const name of ["fwProjectsOverhaulScript", "fwModelSheetScript", "fwProjectCreateScript"]) {
    const code = html.split('<script id="' + name + '">')[1].split("</script>")[0];
    new Function("window", "document", "fetch", "requestAnimationFrame", "setTimeout", code)(app, doc, transport, vi.fn(), vi.fn());
  }
  const send = new Function("window", "document", "$", "fetch", [
    "const state={attachments:[]},apiProfiles=new Map(),instanceIds=new Map(),resolveComposerSelection=()=>({provider:'Auto'});",
    "let activePromptAbort; const showToast=window.showToast,openPromptConsoleForSubmission=()=>{};",
    "const getAskClarify=()=>false,getDelegationSummary=()=>'';",
    section("async function submitComposer(", "const onboardingDraft ="), "return submitComposer;",
  ].join("\n"))(app, doc, (id: string) => get(id) || doc.createElement("div"), transport);
  const api = Reflect.get(app, "FW_PROJECTS_API");
  await api.sync();
  function selectModel(button: string) {
    get(button).click();
    doc.querySelector<HTMLElement>('[data-ms-model-id="example-model"]')!.click();
    doc.querySelector<HTMLElement>('[data-ms-effort="high"]')!.click();
    Reflect.get(app, "fwCloseModelSheet")();
  }
  return { app, api, doc, get, send, selectModel };
}

it("migrates a legacy queue and docs, creates manually and resumes the selected model on a second device", async () => {
  localStorage.setItem("fw.projects.v1", JSON.stringify([{ id: "legacy", name: "Legacy", priority: 1,
    designDoc: [{ q: "Where?", a: "Desktop" }], milestones: [{ title: "Review" }],
    docs: [{ title: "Notes" }], queue: [{ title: "Check" }] }]));
  const first = await mount();
  expect(rows.get("legacy")).toMatchObject({ priority: 1, timeline: [{ title: "Review" }], queue: [{ title: "Check" }],
    docs: [{ ref: expect.stringContaining("Desktop") }, { title: "Notes" }] });
  first.get("fwNewProjectToggleBtn").click();
  first.get("fwNewProjName").value = "Test project";
  first.get("fwNewProjWorkspace").value = "demo";
  first.selectModel("fwNewProjOrch");
  first.get("fwNewProjSaveBtn").click();
  await vi.waitFor(() => expect(first.get("fwProjDetTitle").textContent).toBe("Test project"));
  const p = first.api.list()[0];
  expect(p.workspace).toBe("demo");
  localStorage.clear();
  const second = await mount();
  second.api.open(p.id);
  second.get("fwProjContinue").click();
  expect(second.app.__fwLoadChatThread).toHaveBeenCalledWith(p.mainThreadId);
  const result = await second.send("Continue");
  expect(result.ok, result.error).toBe(true);
  expect(turns[0]).toMatchObject({ project: p.id, provider: "codex", model: "example-model", effort: "High",
    thread_id: p.mainThreadId, record_in_thread: true });
  expect(turns[0]).not.toHaveProperty("rag_auto_inject");
});

it("creates once from Tools, saves Clarify answers and continues in the same thread", async () => {
  const ui = await mount();
  ui.selectModel("fwDefaultProjOrchSelect");
  ui.doc.querySelector<HTMLElement>('[data-val="create"]')!.click();
  ui.get("orchProjectWorkspace").value = "demo";
  const created = await ui.send("Build demo\n\nClarifications:\n1. Where?\nAnswer: Desktop");
  expect(created.ok, created.error).toBe(true);
  const p = ui.api.list().find((item: { name: string }) => item.name === "Build demo");
  expect(p).toMatchObject({ workspace: "demo", name: "Build demo", target: { model: "example-model" } });
  ui.api.open(p.id);
  expect(ui.get("fwProjDocsList").textContent).toContain("Where?\nAnswer: Desktop");
  ui.selectModel("fwProjDetOrchSel");
  await ui.api.sync();
  const result = await ui.send("Continue");
  expect(result.ok, result.error).toBe(true);
  expect([...rows.values()].filter(row => row.name === "Build demo")).toHaveLength(1);
  expect(turns).toHaveLength(2);
  for (const turn of turns) expect(turn).toMatchObject({ thread_id: p.mainThreadId, model: "example-model", project: p.id });
});
