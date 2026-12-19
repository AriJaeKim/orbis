// @vitest-environment jsdom
import { afterEach, beforeAll, expect, it, vi } from "vitest";

let html: string;
beforeAll(async () => {
  const fsMod = "node:fs";
  const fs = await import(/* @vite-ignore */ fsMod);
  html = fs.readFileSync("../web/index.html", "utf8");
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  localStorage.clear();
  sessionStorage.clear();
  document.body.replaceChildren();
});

const el = (selector: string) => document.querySelector<HTMLElement>(selector)!;
const post = vi.fn();
const dispatch = vi.fn();
function mount(width = 1200, key = "adhoc_one") {
  vi.useFakeTimers();
  vi.stubGlobal("innerWidth", width);
  vi.stubGlobal("__fwActiveChatThreadId", key);
  vi.stubGlobal("__fwOrchRunningThreadId", key);
  vi.stubGlobal("__fwActivePromptId", "p1");
  vi.stubGlobal("__fwOrchIsRunning", () => true);
  vi.stubGlobal("__fwOrchDispatchPrompt", dispatch.mockReset());
  vi.stubGlobal("fetch", post.mockReset());
  vi.stubGlobal("fwVisibleInterval", (fn: () => void, ms: number) => setInterval(fn, ms));
  vi.stubGlobal("fwStopInterval", (id: ReturnType<typeof setInterval>) => clearInterval(id));
  const page = new DOMParser().parseFromString(html.match(/<aside id="sideChat"[\s\S]*?<\/aside>/)![0]
    + html.match(/<button [^<]*id="sideToggle"[^<]*>ad-hoc<\/button>/)![0]
    + '<form id="orchForm"><div class="orch-compose-card"><textarea id="orchDraft">keep</textarea></div></form>', "text/html");
  document.body.replaceChildren(...page.body.children);
  for (const id of ["fwSteerQueueScript", "sideChatScript"]) {
    const script = html.split('<script id="' + id + '">')[1].split("</script>")[0];
    new Function(script)();
  }
}
function add(text = "follow up") {
  const input = el("#sideCompose textarea") as HTMLTextAreaElement;
  input.value = text;
  input.dispatchEvent(new Event("input"));
  el("#sideCompose button").click();
}
const chip = () => el("#sideNotes span").textContent;
const steer = () => el("#sideNotes button:last-child").click();
const accepted = { ok: true, json: async () => ({ ok: true, steer: { id: "s1" }, delivery: "active_turn" }) };

it.each([390, 1280])("toggles and reloads private drafts at %i px", width => {
  mount(width);
  expect(el("#sideChat").hidden).toBe(true);
  el("#sideToggle").click();
  add("<img src=x>");
  expect(chip()).toBe("Draft");
  expect(document.querySelector("#sideNotes img")).toBeNull();
  expect(post).not.toHaveBeenCalled();
  expect(dispatch).not.toHaveBeenCalled();
  expect(el("#fwQueuedPromptsList").children).toHaveLength(0);
  expect((el("#orchDraft") as HTMLTextAreaElement).value).toBe("keep");
  mount(width);
  expect(el("#sideToggle").getAttribute("aria-expanded")).toBe("true");
  expect(el("#sideNotes p").textContent).toBe("<img src=x>");
  el("#sideChat header button").click();
  expect(el("#sideToggle").getAttribute("aria-expanded")).toBe("false");
  mount(width, "other");
  expect(el("#sideChat").hidden).toBe(true);
  expect(el("#sideNotes").children).toHaveLength(0);
});

it.each([true, false])("queues once and drains on this thread, auto=%s", async auto => {
  mount();
  el("#sideToggle").click();
  if (auto) el("#sideCompose input").click();
  add();
  if (!auto) el("#sideNotes button").click();
  expect(chip()).toBe("Queued");
  expect(el("#fwQueuedPromptsList").children).toHaveLength(1);
  await vi.advanceTimersByTimeAsync(500);
  expect(dispatch).not.toHaveBeenCalled();
  vi.stubGlobal("__fwOrchIsRunning", () => false);
  post.mockResolvedValueOnce({ ok: true, json: async () => ({ ok: true, thread: { id: "adhoc_one", status: "running" } }) })
    .mockResolvedValueOnce({ ok: true, json: async () => ({ ok: true, thread: { id: "adhoc_one", status: "completed" } }) });
  await vi.advanceTimersByTimeAsync(400);
  expect(chip()).toBe("Queued");
  expect(dispatch).not.toHaveBeenCalled();
  let finish!: (result: unknown) => void;
  dispatch.mockReturnValue(new Promise(resolve => { finish = resolve; }));
  await vi.advanceTimersByTimeAsync(2000);
  expect(chip()).toBe("Running");
  expect(dispatch).toHaveBeenCalledWith("follow up", expect.objectContaining({ sideChat: true, skipEnsureThread: true }));
  finish({ ok: false });
  await vi.advanceTimersByTimeAsync(0);
  expect(chip()).toBe("Failed");
  el("#sideNotes button").click();
  expect(chip()).toBe("Queued");
});

it("waits for a steer receipt, retries rejection and targets the running prompt", async () => {
  mount();
  el("#sideToggle").click();
  add();
  post.mockResolvedValueOnce({ ok: true, json: async () => ({ ok: false }) }).mockResolvedValueOnce(accepted);
  steer();
  expect(chip()).toBe("Sending");
  await vi.advanceTimersByTimeAsync(0);
  expect(chip()).toBe("Failed");
  expect(el("#sideNotes button").textContent).toBe("Retry");
  el("#sideNotes button").click();
  await vi.advanceTimersByTimeAsync(0);
  expect(chip()).toBe("Steered");
  expect(JSON.parse(post.mock.calls[1][1].body)).toEqual({
    prompt_id: "p1",
    message: "follow up",
    requestId: expect.stringMatching(/^side_/)
  });
});

it("addresses a detached Ad-Hoc thread even while another prompt runs", async () => {
  mount();
  vi.stubGlobal("__fwOrchRunningThreadId", "other");
  el("#sideToggle").click();
  add();
  post.mockResolvedValueOnce(accepted);
  steer();
  await vi.advanceTimersByTimeAsync(0);
  expect(JSON.parse(post.mock.calls[0][1].body)).toEqual({
    thread_id: "adhoc_one",
    message: "follow up",
    requestId: expect.stringMatching(/^side_/)
  });
  expect(chip()).toBe("Steered");
});
