// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, expect, it } from "vitest";
import { OrchestratorPage } from "./orchestrator-page/OrchestratorPage";
import { createInitialLiveChatState, LiveChatComposerView } from "./live-chat";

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

it("runs the web console disclosure script against replaced rows and streaming updates", async () => {
  const moduleName = "node:fs";
  const fs = await import(/* @vite-ignore */ moduleName);
  const html = fs.readFileSync("../web/index.html", "utf8");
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
    expect(within(stream).getByLabelText("Expand reply").parentElement).toBe(stream.children[1]);
    header.click();
    expect(header.textContent).toBe("Expand all");
    expect(live.querySelector("button")!.disabled).toBe(true);
    expect(live.querySelector<HTMLElement>(".fw-md")!.hidden).toBe(false);
    header.click();
    expect(stream.querySelectorAll(".fw-md[hidden]")).toHaveLength(0);
    live.dataset.streaming = "false";
    await Promise.resolve();
    expect(live.querySelector("button")!.disabled).toBe(false);

    const feed = document.createElement("section");
    feed.id = "fwMainConsoleLiveFeed";
    stream.replaceChildren(feed);
    const item = document.createElement("article");
    item.className = "orch-feed-output";
    item.dataset.replyId = "linked";
    const link = document.createElement("button");
    let opened = false;
    link.onclick = () => { opened = true; };
    const body = document.createElement("div");
    body.className = "orch-feed-body";
    body.textContent = "<img src=bad>";
    link.append(body);
    item.append(link);
    const fresh = item.cloneNode(true);
    feed.append(item);
    await Promise.resolve();
    within(feed).getByLabelText("Collapse reply").click();
    expect(opened).toBe(false);
    expect(feed.querySelector("img")).toBeNull();
    expect(body.hidden).toBe(true);
    link.click();
    expect(opened).toBe(true);
    feed.replaceChildren(fresh);
    await Promise.resolve();
    expect(within(feed).getByLabelText("Expand reply")).toBeTruthy();
  } finally {
    host.remove();
  }
});
