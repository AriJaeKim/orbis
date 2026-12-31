// @vitest-environment jsdom
import { expect, it } from "vitest";
import { html as dashboardHtml } from "./webDashboardFixture";

const html = dashboardHtml;
function between(start: string, end: string) {
  const from = html.indexOf(start);
  const to = html.indexOf(end, from);
  if (from < 0 || to < 0) throw new Error("Missing console source: " + start);
  return html.slice(from, to);
}

type Row = { id: string; state?: string; status?: string; updated_at?: string };
function mount(rows: Row[], docked: boolean, delegates: Row[] = []) {
  const stream = document.createElement("main");
  document.body.replaceChildren(stream);
  const host = { __fwOrchSubagents: { subs: rows }, __fwRefreshSubsConsole() {} };
  const script = between("function classifySubStatus(item)", "</script>")
    + between("function collectSubagentEntries()", "function findSubagentById")
    + between("function renderSubsConsoleStream(", "const localThreadsCache");
  new Function("window", "allDelegates", "isDockedOrch", "streamEl", "orchStream",
    'const activeThreadId = "subs-console", delegatesLoadedOnce = false;\n' + script
  )(host, delegates, docked, docked ? null : stream, docked ? stream : null);
  host.__fwRefreshSubsConsole();
  return { stream, refresh: host.__fwRefreshSubsConsole,
    toggle: () => stream.querySelector("button")! };
}

it.each([1440, 375])("renders live groups and remembers the toggle at %i px", width => {
  localStorage.clear();
  Object.defineProperty(window, "innerWidth", { configurable: true, value: width });
  const rows: Row[] = Array.from({ length: 61 }, (_, i) => ({ id: String(i), state: "completed" }));
  const active = ["running", "working", "starting", "active"];
  const queued = ["queued", "pending", "todo", "waiting"];
  rows.push(...active.map(state => ({ id: state, state })), ...queued.map(status => ({ id: status, status })),
    { id: "bad", state: "failed" }, { id: "missing" });
  const docked = width > 600;
  const view = mount(rows, docked);
  const badges = (group: string) => [...view.stream.querySelectorAll('[data-subs-group="' + group + '"] .fw-subs-card .tag')].map(el => el.textContent);
  expect(badges("in_progress")).toEqual(active);
  expect(badges("waiting")).toEqual(queued);
  expect(badges("done")).toHaveLength(62);
  expect(view.stream.querySelector(".tag.danger")?.textContent).toBe("failed");
  expect(badges("unknown")).toEqual(["unknown"]);
  expect(view.toggle().textContent).toContain("4 in progress · 4 to do");
  const first = view.stream.querySelector<HTMLElement>(".fw-subs-card")!;
  first.focus();
  rows[0].updated_at = "2026-01-03";
  view.refresh();
  expect(document.activeElement).toBe(first);
  expect(view.stream.querySelector(".fw-subs-card")).toBe(first);
  view.toggle().click();
  rows[61].state = "completed";
  view.refresh();
  expect(view.toggle().textContent).toContain("3 in progress · 4 to do");
  expect(view.toggle().getAttribute("aria-expanded")).toBe("false");
  expect(view.toggle().nextElementSibling?.hasAttribute("hidden")).toBe(true);
  const reload = mount(rows, docked);
  expect(reload.toggle().getAttribute("aria-expanded")).toBe("false");
  reload.toggle().click();
  expect(mount(rows, docked).toggle().getAttribute("aria-expanded")).toBe("true");
});

it("uses the newer state for a duplicate and distinguishes unavailable counts", () => {
  expect(mount([], false).stream.textContent).toContain("unavailable");
  const { toggle } = mount([{ id: "a", status: "completed", updated_at: "2026-01-01" }], true,
    [{ id: "a", state: "starting", updated_at: "2026-01-02" }]);
  expect(toggle().textContent).toContain("1 in progress · 0 to do · 0 done · 1 total");
});

it("shows model and status for children beyond the old 12-row cutoff", () => {
  localStorage.clear();
  const stream = document.createElement("div");
  const children = Array.from({ length: 14 }, (_, i) => ({
    thread_id: String(i), model: "example", state: i < 12 ? "completed" : i === 12 ? "starting" : "todo",
  }));
  // Exercise the inspector's live child list. Chats owns the conversation stream.
  const script = between("function classifySubStatus(item)", "</script>")
    + between("function fmtThreadTime(node)", "function isScheduledNode(node)")
    + between("function renderSubNode(sub,", "function agentStatus(node)")
    + between("if (th.children && th.children.length)", "    } catch (e)");
  const opened: string[] = [];
  new Function("body", "th", "loadDetail", script)(stream, { children }, (id: string) => opened.push(id));
  expect(stream.querySelector("button")?.textContent).toContain("1 in progress · 1 to do");
  const rows = stream.querySelectorAll<HTMLButtonElement>(".fw-ti-sub-row");
  expect(rows).toHaveLength(14);
  expect([...rows[13].querySelectorAll(".tag")].map(badge => badge.textContent)).toEqual(["example", "todo"]);
  rows[13].click();
  expect(opened).toEqual(["13"]);
});

it("keeps category counts, focus and independent disclosure choices across refreshes", () => {
  localStorage.clear();
  const rows = [{ id: "a", state: "running" }, { id: "b", state: "queued" },
    { id: "c", state: "completed", summary: JSON.stringify({ duration_api_ms: 1, result: "Ready" }) }];
  const view = mount(rows, false);
  const header = (key: string) => view.stream.querySelector<HTMLButtonElement>(
    '[data-subs-group="' + key + '"] button')!;
  expect(view.stream.querySelector('[data-subs-group="done"] .fw-subs-card-body')?.textContent).toBe("Ready");
  for (const key of ["in_progress", "waiting", "done"]) {
    const button = header(key);
    expect(button.getAttribute("aria-expanded")).toBe("true");
    button.click();
    expect(button.nextElementSibling?.hasAttribute("hidden")).toBe(true);
    expect(button.querySelector(".fw-subs-count")?.textContent).toBe("1");
  }
  header("waiting").click();
  header("done").focus();
  view.refresh();
  expect(document.activeElement).toBe(header("done"));
  expect(header("waiting").getAttribute("aria-expanded")).toBe("true");
  expect(header("done").getAttribute("aria-expanded")).toBe("false");
  expect(header("in_progress").getAttribute("aria-expanded")).toBe("false");
  expect(mount(rows, true).stream.querySelector('[data-subs-group="done"] button')
    ?.getAttribute("aria-expanded")).toBe("false");
});
