// @vitest-environment jsdom
import { beforeAll, expect, it, vi } from "vitest";

let html: string;
let source: string;
beforeAll(async () => {
  const moduleName = "fs";
  const fs = await import(/* @vite-ignore */ moduleName);
  html = fs.readFileSync("../web/index.html", "utf8");
  source = html.split('<script id="fwProjectsOverhaulScript">')[1].split("</script>")[0];
});
const key = "fw.projects.v1";

function mount(queue: object[]) {
  const doc = document.implementation.createHTMLDocument();
  doc.body.innerHTML = html.slice(html.indexOf('<span class="tag mono" id="fwProjQueueCount"'), html.indexOf("<!-- 4. PROJECT TIMELINE -->"));
  const app = Object.assign(new EventTarget(), {
    fwReplySettings: { mountProject: vi.fn() },
    FW_PROJECTS_API: { open: vi.fn() },
  });
  localStorage.setItem(key, JSON.stringify([{ id: "p", name: "Demo", matchTerms: ["orbis"], queue }]));
  new Function("document", "window", "requestAnimationFrame", source)(doc, app, vi.fn());
  app.FW_PROJECTS_API.open("p");
  const get = (selector: string) => doc.querySelector<HTMLElement>(selector)!;
  const click = (selector: string) => get(selector).click();
  const saved = () => JSON.parse(localStorage.getItem(key)!)[0].queue;
  return { get, click, saved, app, list: get("#fwProjQueueList"), coverage: get("#fwQueueCoverage") };
}

it("shows the entire queue and preserves legacy items as General", () => {
  const queue = Array.from({ length: 23 }, (_, i) => ({ title: "Task " + i, status: "queued" }));
  const { list, saved } = mount(queue);
  expect(list.querySelectorAll(".fw-proj-row")).toHaveLength(queue.length);
  expect(list.lastElementChild?.textContent).toContain("Task 22");
  expect(list.lastElementChild?.textContent).toContain("General");
  expect(saved()).toEqual(queue);
});

it("combines filters without hiding gaps or changing full coverage", () => {
  const { get, click, list, coverage } = mount([
    { title: "Flow", category: "ux", status: "done" },
    { title: "Plan", category: "architecture", status: "done" },
    { title: "Sketch", category: "ux" },
  ]);
  click('[data-status="done"]');
  expect(list.children).toHaveLength(2);
  const select = get('[name="pillar"]') as HTMLSelectElement;
  select.value = "ux";
  select.dispatchEvent(new Event("change"));
  expect(list.children).toHaveLength(1);
  expect(list.textContent).toContain("Flow");
  expect(coverage.children).toHaveLength(5);
  expect(coverage.querySelectorAll(".warn")).toHaveLength(3);
  expect(coverage.textContent).toMatch(/UX . 2/);
  expect(coverage.textContent).toMatch(/Reliability . 0 . Gap/);
});

it("persists custom items, reprioritizes, completes, reopens and deletes them", () => {
  const { get, click, saved, list } = mount([{ title: "Existing" }]);
  function submit(selector: string, fields: Record<string, string>) {
    const form = get(selector) as HTMLFormElement;
    for (const [name, value] of Object.entries(fields))
      (form.elements.namedItem(name) as HTMLInputElement).value = value;
    form.requestSubmit();
  }
  submit("#fwQueueCreate", { title: "Check", priority: "low", category: "ux" });
  expect(list.lastElementChild?.textContent).toContain("Check");
  click(".fw-proj-row:last-child [data-edit]");
  const edited = { title: "Retry", priority: "high", category: "reliability", status: "needs_review" };
  submit("#fwProjQueueList form", edited);
  expect(saved()[0]).toMatchObject(edited);
  expect(list.firstElementChild?.textContent).toContain("Retry");
  click("[data-cycle]");
  expect(saved()[0].status).toBe("done");
  click("[data-cycle]");
  expect(saved()[0].status).toBe("queued");
  click("[data-delete]");
  expect(saved()).toEqual([{ title: "Existing" }]);
});

it("links only active matches and distinguishes offline feeds from empty ones", () => {
  const { get, app } = mount([]);
  const activity = get("#fwQueueActivity");
  expect(activity.textContent).toContain("unavailable");
  app.dispatchEvent(new CustomEvent("fw:live-connected", { detail: {
    threads: [{ title: "Worker", project_id: "p", status: "running" }, { title: "Orbis idle", status: "idle" }],
    fw_schedules: { items: [{ name: "Orbis daily", enabled: true }, { name: "Orbis off", enabled: false }] },
    open_prs: { items: [{ title: "Orbis fix" }, { title: "Orbis other", project_id: "x" }] },
  } }));
  expect(activity.textContent).toMatch(/Worker.*Orbis daily.*Orbis fix/);
  expect(activity.textContent).not.toMatch(/idle|off|other/);
  app.dispatchEvent(new Event("fw:live-disconnected"));
  expect(activity.textContent).toContain("unavailable");
});
