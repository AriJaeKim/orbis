// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeAll, expect, it, vi } from "vitest";
import { OrchestratorPage } from "./orchestrator-page/OrchestratorPage";
import { createInitialLiveChatState } from "./live-chat/liveChatState";
import { LiveChatComposerView } from "./live-chat/LiveChatComposerPanel";
import { html as dashboardHtml } from "../webDashboardFixture";

afterEach(cleanup);

const longLine = "a".repeat(120);
const text = "\n  " + longLine + "extra\nsecond";
const state = { status: "idle" as const, model: "test" };

it("preserves a reply across history pagination and toggles completed replies together", () => {
  const reply = { kind: "orchestrator" as const, seq: 1, replyId: "first", text };
  const page = render(<OrchestratorPage state={state} entries={[reply]} viewportWidthPx={390} />);
  const toggle = screen.getByRole("button", { name: "Collapse reply" });
  const body = document.getElementById(toggle.getAttribute("aria-controls")!)!;
  fireEvent.click(toggle);
  expect(body.hidden).toBe(true);
  expect(toggle.getAttribute("aria-expanded")).toBe("false");
  expect(screen.getByText(longLine + "\u2026")).toBeTruthy();
  expect(screen.getByText("3 lines \u00b7 " + text.length + " chars")).toBeTruthy();
  page.rerender(<OrchestratorPage state={state} entries={[
    { ...reply, replyId: "older", text: "Earlier" }, { ...reply, seq: 2 },
    { ...reply, replyId: "live", seq: 3, text: "Live", streaming: true },
  ]} />);
  expect(body.hidden).toBe(true);
  fireEvent.click(screen.getByText("Collapse all"));
  expect(screen.getAllByLabelText("Expand reply")).toHaveLength(2);
  expect(screen.getByText("Live").closest("[hidden]")).toBeNull();
  fireEvent.click(screen.getByText("Expand all"));
  expect(body.hidden).toBe(false);
  expect(screen.queryByLabelText("Expand reply")).toBeNull();
});

it("keeps live chat streaming text open and excludes user messages", () => {
  const chat = createInitialLiveChatState("thread");
  const base = { createdAt: "", role: "assistant" as const };
  chat.messages = [
    { ...base, id: "u", role: "user", text: "Question" },
    { ...base, id: "a", text: "Answer" },
    { ...base, id: "b", text: "Streaming text", streaming: true },
  ];
  render(<LiveChatComposerView state={chat} dispatch={() => undefined} />);
  fireEvent.click(screen.getByText("Collapse all"));
  expect(screen.getAllByLabelText("Expand reply")).toHaveLength(1);
  expect(screen.getByText("Question").closest("[hidden]")).toBeNull();
  expect((screen.getByLabelText("Collapse reply") as HTMLButtonElement).disabled).toBe(true);
  expect(screen.getByText("Streaming text").closest("[hidden]")).toBeNull();
});

let html: string;
beforeAll(async () => {
  html = dashboardHtml;
});

// Run the inline feed with synthetic schedules, without starting the console's pollers.
function mountFeed(stream: HTMLElement, storage: Pick<Storage, "getItem" | "setItem">) {
  const tsStart = html.indexOf("function parseScheduledTimestampMs(");
  const tsEnd = html.indexOf("function firstScheduledTimestampMs(", tsStart);
  const start = html.indexOf("function collectOrchestratorOutputItems()");
  const end = html.indexOf('window.addEventListener("fw:orch-prompt-finished"', start);
  const schedules = [{ id: "first", last_summary: "First output" }];
  const loadThread = vi.fn();
  const renderFeed = new Function("orchStream", "localStorage", "allSchedules", "loadThread", `
    const isDockedOrch = true, activeThreadId = null, allDelegates = [];
    const t3Outputs = () => [];
    const collectRunningItems = () => [{ title: "In progress" }];
    const isRunningStatus = status => status === "running";
    const scheduleActivity = () => null;
    ${html.slice(tsStart, tsEnd)}
    ${html.slice(start, end)}
    return renderMainConsoleLiveFeed;
  `)(stream, storage, schedules, loadThread);
  stream.replaceChildren();
  renderFeed();
  return { schedules, renderFeed, loadThread };
}

it("keeps the live count and Running Now visible while folded and restores the choice on reload", () => {
  const stream = document.createElement("div");
  const view = within(stream);
  localStorage.clear();
  try {
    const { schedules, renderFeed } = mountFeed(stream, localStorage);
    const toggle = view.getByRole("button", { name: "Collapse Orchestrator Outputs" });
    expect(toggle.getAttribute("type")).toBe("button");
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
    expect(view.getByText("First output").closest("[hidden]")).toBeNull();
    toggle.click();
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(view.getByText("First output").closest("[hidden]")!.id).toBe(toggle.getAttribute("aria-controls"));
    schedules.push({ id: "second", last_summary: "Next output" });
    renderFeed();
    expect(view.getByText("Orchestrator Outputs (2)").closest("[hidden]")).toBeNull();
    expect(view.getByRole("button", { name: /In progress/ })).toBeTruthy();
    expect(view.getByText("Next output").closest("[hidden]")).toBeTruthy();
    mountFeed(stream, localStorage);
    view.getByRole("button", { name: "Expand Orchestrator Outputs" }).click();
    expect(view.getByText("First output").closest("[hidden]")).toBeNull();
    mountFeed(stream, localStorage);
    expect(view.getByRole("button", { name: "Collapse Orchestrator Outputs" })).toBeTruthy();
  } finally {
    localStorage.clear();
  }
});

it("keeps the card usable through updates when storage is blocked", () => {
  const stream = document.createElement("div");
  const blocked = () => { throw new DOMException("Restricted", "SecurityError"); };
  const { schedules, renderFeed } = mountFeed(stream, { getItem: blocked, setItem: blocked });
  within(stream).getByLabelText("Collapse Orchestrator Outputs").click();
  schedules[0].last_summary = "Updated";
  renderFeed();
  expect(within(stream).getByText("Updated").closest("[hidden]")).toBeTruthy();
  within(stream).getByLabelText("Expand Orchestrator Outputs").click();
  expect(within(stream).getByText("Updated").closest("[hidden]")).toBeNull();
});

it("runs the web console disclosure script against replaced rows and streaming updates", async () => {
  const source = new DOMParser().parseFromString(html, "text/html");
  const header = source.getElementById("orchToggleAll")!;
  const stream = source.getElementById("orchStream")!;
  const host = document.createElement("div");
  host.append(header, stream);
  document.body.append(host);
  function row(id: string, streaming = false) {
    const entry = document.createElement("article");
    entry.className = "orch-entry";
    entry.dataset.kind = "assistant";
    entry.dataset.replyId = id;
    entry.dataset.streaming = String(streaming);
    const body = document.createElement("div");
    body.className = "fw-md";
    body.textContent = text;
    entry.append(document.createElement("strong"), body);
    return entry;
  }
  try {
    new Function(source.getElementById("orchReplyDisclosure")!.textContent!)();
    expect(header.hidden).toBe(true);
    stream.append(row("one"));
    await Promise.resolve();
    const first = within(stream).getByLabelText("Collapse reply");
    first.click();
    expect(document.getElementById(first.getAttribute("aria-controls")!)!.hidden).toBe(true);
    expect(within(stream).getByText(longLine + "\u2026")).toBeTruthy();
    const live = row("live", true);
    stream.replaceChildren(row("two"), row("one"), live);
    await Promise.resolve();
    const expandBtn = within(stream).getByLabelText("Expand reply");
    expect(expandBtn.parentElement?.className).toBe("orch-entry-head");
    expect(expandBtn.closest(".orch-entry")).toBe(stream.children[1]);
    header.click();
    expect(header.textContent).toBe("Expand all");
    expect(live.querySelector("button")!.disabled).toBe(true);
    expect(live.querySelector<HTMLElement>(".fw-md")!.hidden).toBe(false);
    header.click();
    expect(stream.querySelectorAll(".fw-md[hidden]")).toHaveLength(0);
    live.dataset.streaming = "false";
    await Promise.resolve();
    expect(live.querySelector("button")!.disabled).toBe(false);

    const { schedules, renderFeed, loadThread } = mountFeed(stream, localStorage);
    schedules[0].last_summary = "<img src=bad>";
    renderFeed();
    await Promise.resolve();
    const feed = stream.querySelector<HTMLElement>("#fwMainConsoleLiveFeed")!;
    within(feed).getByLabelText("Collapse reply").click();
    expect(feed.querySelector<HTMLElement>(".orch-feed-body")!.hidden).toBe(true);
    const fold = within(feed).getByLabelText("Collapse Orchestrator Outputs");
    fold.focus();
    fold.click();
    schedules.push({ id: "second", last_summary: "New reply" });
    renderFeed();
    await Promise.resolve();
    const expand = within(feed).getByLabelText("Expand Orchestrator Outputs");
    expect(document.activeElement).toBe(expand);
    expand.click();
    expect(loadThread).not.toHaveBeenCalled();
    expect(feed.querySelector("img")).toBeNull();
    const restored = feed.querySelector<HTMLElement>(".orch-feed-body")!;
    expect(restored.hidden).toBe(true);
    expect(within(feed).getByText("New reply").closest("[hidden]")).toBeNull();
    within(feed).getByLabelText("Expand reply").click();
    expect(restored.hidden).toBe(false);
    restored.click();
    expect(loadThread).toHaveBeenCalledWith("schedule:first");

    stream.replaceChildren(feed);
    await Promise.resolve();
    expect(header.textContent).toBe("Collapse all");
    within(feed).getByLabelText("Collapse Orchestrator Outputs").click();
    await Promise.resolve();
    expect(header.textContent).toBe("Expand all");
    header.click();
    expect(within(feed).getByLabelText("Collapse Orchestrator Outputs").getAttribute("aria-expanded")).toBe("true");
    expect(restored.closest("[hidden]")).toBeNull();
    expect(header.textContent).toBe("Collapse all");
    header.click();
    expect(restored.hidden).toBe(true);
    within(feed).getByLabelText("Collapse Orchestrator Outputs").click();
    header.click();
    expect(restored.closest("[hidden]")).toBeNull();
    expect(loadThread).toHaveBeenCalledTimes(1);
  } finally {
    host.remove();
  }
});
