// @vitest-environment jsdom
import { beforeAll, expect, it, vi } from "vitest";

const key = "fw.notifyBubblePrefs.v1";
let html: string;
beforeAll(async () => {
  const moduleName = "node:fs";
  const fs = await import(/* @vite-ignore */ moduleName);
  html = fs.readFileSync("../web/index.html", "utf8");
});

function mount(saved = "{}", blocked = false) {
  const document = window.document.implementation.createHTMLDocument();
  const localStorage = {
    getItem(name: string) {
      if (blocked) throw new Error("Storage disabled");
      return name === key ? saved : null;
    },
    setItem(name: string, value: string) {
      if (blocked) throw new Error("Storage disabled");
      if (name === key) saved = value;
    },
  };
  const app = Object.assign(new EventTarget(), {
    showToast: vi.fn(),
    FW_PROJECTS_API: { list: () => [{ id: "p", name: "Custom", threads: [{ id: "linked" }] }] },
  });
  function run(id: string) {
    const source = html.split(`<script id="${id}">`)[1]?.split("</script>")[0];
    if (!source) throw new Error("Missing script " + id);
    new Function("window", "document", "localStorage", "setTimeout", source)(app, document, localStorage, vi.fn());
  }
  const settings = html.match(/<div class="setting-group" id="fwReplySettings">[\s\S]*?<!-- End reply settings -->/);
  document.body.innerHTML = (settings?.[0] || "") + '<div id="project"></div>';
  run("fwNotifyBubblePrefs");
  return { app, document, run, ui: Reflect.get(app, "fwReplySettings"), saved: () => saved, resolve: Reflect.get(app, "resolveNotifyBubblePolicy") };
}

it.each([
  ["default", "default", false, false],
  ["default", "default", true, true],
  ["off", "default", true, false],
  ["on", "default", false, true],
  ["off", "on", false, true],
  ["on", "off", true, false],
  ["default", "off", true, false],
  ["default", "on", false, true],
])("project %s, chat %s and global %s resolve independently", (project, chat, global, expected) => {
  const { resolve } = mount(JSON.stringify({
    projects: { p: { notifications: project, bubbles: project } },
    chats: { t: { notifications: chat, bubbles: "default" }, other: { bubbles: chat } },
  }));
  const base = { projectId: "p", globalNotifications: global, globalBubbles: global };
  expect(resolve({ ...base, threadId: "t" }).notifications).toBe(expected);
  expect(resolve({ ...base, threadId: "other" }).bubbles).toBe(expected);
});

function choose(parent: ParentNode, name: string, value: string) {
  const select = parent.querySelector<HTMLSelectElement>(`select[name="${name}"]`)!;
  select.value = value;
  select.dispatchEvent(new Event("change", { bubbles: true }));
}

it("saves the project controls, edits from Settings and resets both channels", () => {
  const { ui, document, saved } = mount();
  const project = document.getElementById("project")!;
  ui.mountProject(project, "p");
  choose(project, "notifications", "off");
  choose(project, "bubbles", "on");
  const reloaded = mount(saved());
  expect(reloaded.resolve({ projectId: "p", globalBubbles: false })).toEqual({ notifications: false, bubbles: true });
  const list = reloaded.document.getElementById("fwReplyOverrides")!;
  expect(list.textContent).toContain("Custom");
  choose(list, "bubbles", "off");
  expect(reloaded.resolve({ projectId: "p" }).bubbles).toBe(false);
  list.querySelector("button")!.click();
  expect(JSON.parse(reloaded.saved()).projects).toEqual({});
  expect(list.textContent).toContain("No overrides");
});

it("keeps edits for this session when storage throws and ignores invalid saved data", () => {
  const { ui, document, resolve } = mount("{}", true);
  const project = document.getElementById("project")!;
  expect(resolve({ projectId: "p", globalBubbles: false }).bubbles).toBe(false);
  ui.mountProject(project, "p");
  choose(project, "bubbles", "off");
  expect(resolve({ projectId: "p", globalBubbles: true }).bubbles).toBe(false);
  for (const bad of ["{", '{"chats":{"t":{"bubbles":"yes"}}}']) {
    expect(mount(bad).resolve({ threadId: "t", globalBubbles: false }).bubbles).toBe(false);
  }
});

function chat(saved: string) {
  const page = mount(saved);
  const { app, document, run } = page;
  const notifyMessageBubble = vi.fn((_payload: string) => true);
  Object.assign(app, {
    __fwActiveChatThreadId: "other",
    __fwAllThreads: [{ id: "t", title: "Thread", project_id: "p" }],
    FleetWatchAndroid: {
      getMessageBubblesEnabled: () => true,
      canUseMessageBubbles: () => true,
      notifyMessageBubble,
    },
  });
  for (const id of ["fwMessageBubblesRow", "fwMessageBubblesToggle", "fwMessageBubblesStatus",
    "fwTestMessageBubble", "orchMessageBubble", "orchPageTitle", "orchReplySettings"]) {
    const el = document.createElement("button");
    el.id = id;
    document.body.append(el);
  }
  document.getElementById("orchPageTitle")!.textContent = "Other";
  // jsdom has no native modal presentation.
  const create = document.createElement.bind(document);
  vi.spyOn(document, "createElement").mockImplementation((tag: string) => {
    const element = create(tag);
    if (element instanceof HTMLDialogElement) element.showModal = () => { element.open = true; };
    return element;
  });
  run("fwMessageBubbles");
  const finish = (threadId: string, messageId: string) => app.dispatchEvent(new CustomEvent("fw:orch-prompt-finished", {
    detail: { ok: true, threadId, messageId, reply: "Done" },
  }));
  return { ...page, notifyMessageBubble, finish, poll: Reflect.get(app, "__fwMessageBubblePoll") };
}

it("mutes the originating project, lets a chat opt in, and still pops out muted chats manually", () => {
  const { notifyMessageBubble, finish, document, ui, saved } = chat(JSON.stringify({
    projects: { p: { bubbles: "off", notifications: "on" } }, chats: { other: { bubbles: "off" } },
  }));
  finish("t", "first");
  finish("other", "second");
  expect(notifyMessageBubble).not.toHaveBeenCalled();
  document.getElementById("orchMessageBubble")!.click();
  expect(notifyMessageBubble).toHaveBeenCalledWith(expect.stringContaining('"manual":true'));
  ui.openChat("t", "Thread");
  const dialog = document.querySelector("dialog")!;
  expect(dialog.textContent).toContain("Inherited from Project · Off");
  choose(dialog, "bubbles", "on");
  choose(dialog, "notifications", "off");
  finish("t", "third");
  expect(notifyMessageBubble).toHaveBeenCalledTimes(2);
  expect(mount(saved()).resolve({ threadId: "t", projectId: "p" })).toEqual({ notifications: false, bubbles: true });
});

it("checks native and ad-hoc polls, advances muted cursors and never replays muted history", () => {
  const { poll, document, notifyMessageBubble, ui } = chat('{"projects":{"p":{"bubbles":"off"}}}');
  const message = { role: "assistant", id: "m", content: "Muted" };
  poll([{ id: "linked", messages: [] }]);
  poll([{ id: "linked", messages: [message] }]);
  poll([{ id: "adhoc", project: "Custom", status: "running" }], true);
  poll([{ id: "adhoc", project: "Custom", status: "completed", reply: "Muted" }], true);
  expect(notifyMessageBubble).not.toHaveBeenCalled();
  ui.openChat("linked", "Linked");
  choose(document.querySelector("dialog")!, "bubbles", "on");
  poll([{ id: "linked", messages: [message] }]);
  expect(notifyMessageBubble).not.toHaveBeenCalled();
  poll([{ id: "linked", messages: [message, { ...message, id: "new", content: "Fresh" }] }]);
  expect(notifyMessageBubble).toHaveBeenCalledTimes(1);
  expect(notifyMessageBubble).toHaveBeenCalledWith(expect.stringContaining("Fresh"));
});

it("keeps global defaults, reply alerts and manual pop-out independent", () => {
  const { document, notifyMessageBubble, finish, app, ui } = chat('{"chats":{"t":{"notifications":"on"}}}');
  document.getElementById("fwReplyNotifications")!.click();
  document.getElementById("fwReplyBubbles")!.click();
  ui.notify("other", undefined, "Muted");
  ui.notify("t", "p", "Allowed");
  expect(app.showToast.mock.calls).toEqual([["Allowed"]]);
  finish("t", "reply");
  expect(notifyMessageBubble).not.toHaveBeenCalled();
  document.getElementById("orchMessageBubble")!.click();
  expect(notifyMessageBubble).toHaveBeenCalledTimes(1);
});

it("edits a newly created project and associates a linked chat by its real ID", async () => {
  const { app, document, run, ui } = mount();
  Object.assign(app, { __fwAllThreads: [{ id: "chat-id", title: "A live chat" }] });
  document.body.insertAdjacentHTML("beforeend", `
    <div id="fwProjectsHub"><div id="fwProjectsGrid"></div><div id="fwProjectsPinnedWrap"><div id="fwProjectsPinnedGrid"></div></div></div>
    <div id="fwProjectDetailView"><div id="fwProjectReplySettings"></div></div>
    <input id="fwNewProjName" value="Custom"><button id="fwNewProjSaveBtn"></button>
    <input id="fwProjThreadTitle" value="chat-id"><button id="fwProjThreadAddBtn"></button>
    <button id="fwProjBackBtn"></button>`);
  run("fwProjectsOverhaulScript");
  document.getElementById("fwNewProjSaveBtn")!.click();
  await vi.waitFor(() => expect(document.querySelector("#fwProjectReplySettings select")).not.toBeNull());
  choose(document.getElementById("fwProjectReplySettings")!, "notifications", "off");
  document.getElementById("fwProjThreadAddBtn")!.click();
  document.getElementById("fwProjBackBtn")!.click();
  const card = document.querySelector("#fwProjectsGrid [data-open-proj]")!;
  expect(ui.projectFor("chat-id")).toBe(card.getAttribute("data-open-proj"));
  expect(card.querySelector<HTMLSelectElement>("select[name=notifications]")!.value).toBe("off");
  choose(card, "bubbles", "off");
  expect(document.querySelector<HTMLSelectElement>("#fwProjectsPinnedGrid select[name=bubbles]")!.value).toBe("off");
});

it("opens the active chat from the header and resets a single override from General", () => {
  const { document, finish, notifyMessageBubble } = chat("{}");
  document.getElementById("orchReplySettings")!.click();
  const dialog = document.querySelector("dialog")!;
  expect(dialog.textContent).toContain("Inherited from Global · On");
  choose(dialog, "bubbles", "off");
  finish("other", "a");
  expect(notifyMessageBubble).not.toHaveBeenCalled();
  document.querySelector<HTMLButtonElement>("#fwReplyOverrides button")!.click();
  finish("other", "b");
  expect(notifyMessageBubble).toHaveBeenCalledTimes(1);
});

it("does not deliver a muted completion again when the server snapshot catches up", () => {
  const { document, finish, poll, notifyMessageBubble } = chat('{"projects":{"p":{"bubbles":"off"}}}');
  poll([{ id: "t", messages: [] }]);
  finish("t", "same");
  document.querySelector<HTMLButtonElement>("#fwReplyOverrides button")!.click();
  poll([{ id: "t", messages: [{ id: "same", role: "assistant", content: "Muted" }] }]);
  expect(notifyMessageBubble).not.toHaveBeenCalled();
});

it("uses the original composer route for alerts even if another chat becomes active", async () => {
  const { app, document } = mount('{"projects":{"p":{"notifications":"off"}},"chats":{"other":{"notifications":"on"}}}');
  const win = Object.assign(app, {
    __fwActiveChatThreadId: "first",
    __fwPromptRouting: { projectMode: "existing", existingProject: "p" },
  });
  const source = html.slice(html.indexOf("async function submitComposer("), html.indexOf("const onboardingDraft ="));
  const send = new Function("window", "document", "$", "fetch", `
    const state = { attachments: [] };
    const apiProfiles = new Map();
    let activePromptAbort;
    const resolveComposerSelection = () => ({ provider: "Auto" });
    const showToast = window.showToast, openPromptConsoleForSubmission = () => {};
    const getAskClarify = () => false, getDelegationSummary = () => "";
    ${source}
    return submitComposer;
  `)(win, document, () => document.createElement("div"), async () => {
    win.__fwActiveChatThreadId = "other";
    return { ok: true, json: async () => ({ ok: true, reply: "Ready", model: "Example" }) };
  });
  expect(await send("First")).toMatchObject({ ok: true, replyProjectId: "p" });
  expect(app.showToast).not.toHaveBeenCalledWith(expect.stringContaining("Reply from"));
  await send("Second");
  expect(app.showToast).toHaveBeenCalledWith("Reply from Example (ok)");
});

it("consolidates automatic replies into the single main-console bubble while keeping manual pop-out per chat", () => {
  const { document, finish, notifyMessageBubble } = chat("{}");
  finish("t", "m1");
  finish("other", "m2");
  expect(notifyMessageBubble).toHaveBeenCalledTimes(2);
  for (const [raw] of notifyMessageBubble.mock.calls) {
    const payload = JSON.parse(raw);
    expect(payload.threadId).toBe("main-console");
    expect(payload.title).toBe("Main Console");
  }
  document.getElementById("orchMessageBubble")!.click();
  const manualPayload = JSON.parse(notifyMessageBubble.mock.calls[notifyMessageBubble.mock.calls.length - 1][0]);
  expect(manualPayload.manual).toBe(true);
  expect(manualPayload.threadId).toBe("other");
});
