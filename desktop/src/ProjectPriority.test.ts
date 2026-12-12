// @vitest-environment jsdom
import { beforeAll, beforeEach, expect, it, vi } from "vitest";

const key = "fw.projects.v1";
let source: string;
const open = vi.fn();
beforeAll(async () => {
  const fsMod = "node:fs";
  const fs = await import(/* @vite-ignore */ fsMod);
  source = fs.readFileSync("../web/index.html", "utf8")
    .split('<script id="fwProjectsOverhaulScript">')[1].split("</script>")[0];
});

beforeEach(() => {
  open.mockClear();
  document.body.innerHTML = `
    <div id="fwProjectsHub">
      <div id="fwProjectsGrid"></div>
      <div id="fwProjectsPinnedWrap"><div id="fwProjectsPinnedGrid"></div></div>
      <div id="overviewPinnedProjectsGrid"></div>
    </div>
    <div id="fwProjectDetailView"><span id="fwProjDetPrioBadge"></span></div>`;
  localStorage.setItem(key, JSON.stringify(["Alpha", "Beta"].map((name, index) => ({
    id: name, name, priority: index ? 9 : 1, pinnedProject: true, pinnedOverview: true,
  }))));
  const app = Object.assign(new EventTarget(), {
    switchTab: open, fwReplySettings: { mountProject: vi.fn() },
  });
  new Function("window", "document", "localStorage", "setTimeout", source)(app, document, localStorage, vi.fn());
});

const grids = ["fwProjectsGrid", "fwProjectsPinnedGrid", "overviewPinnedProjectsGrid"];
function control(grid: string) {
  return document.querySelector<HTMLSelectElement>(`#${grid} select[data-project-priority="Beta"]`)!;
}
function change(select: HTMLSelectElement, value: string) {
  select.value = value;
  select.dispatchEvent(new Event("change", { bubbles: true }));
}

it.each(grids)("changes priority from %s without opening details", grid => {
  const select = control(grid);
  expect(select.value).toBe("9");
  select.click();
  change(select, "0");
  expect(open).not.toHaveBeenCalled();
  expect(JSON.parse(localStorage.getItem(key)!)[1].priority).toBe(0);
  for (const id of grids) {
    expect(document.querySelector(`#${id} [data-open-proj]`)?.getAttribute("data-open-proj")).toBe("Beta");
    expect(control(id).value).toBe("0");
    expect(control(id).classList.contains("is-urgent")).toBe(true);
  }
});

it("keeps native keyboard actions and focus on the moved project", () => {
  const select = control(grids[0]);
  expect(select.getAttribute("aria-label")).toBe("Priority for Beta");
  select.focus();
  const cardKey = vi.fn();
  select.closest("[data-open-proj]")!.addEventListener("keydown", cardKey);
  for (const key of ["ArrowUp", "Enter", " "]) {
    expect(select.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }))).toBe(true);
  }
  expect(cardKey).not.toHaveBeenCalled();
  change(select, "0");
  expect(document.activeElement).toBe(control(grids[0]));
  expect(open).not.toHaveBeenCalled();
});

it("edits the detail badge and refreshes Quick-Jump", () => {
  control(grids[0]).closest<HTMLElement>("[data-open-proj]")!.click();
  expect(open).toHaveBeenCalledWith("project");
  change(control("fwProjDetPrioBadge"), "2");
  expect(control("fwProjDetPrioBadge").value).toBe("2");
  expect(control(grids[2]).value).toBe("2");
});
