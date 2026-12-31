// @vitest-environment jsdom
import { act, useRef } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { createDeltaBatcher, SkipWhileHidden, TailList, useStickToBottom, WindowedList } from "./chatViewport";
import { DelegateActivityRow } from "./components/orchestrator-page/DelegateActivityRow";
import type { DaemonThreadRecord, ParsedSseEvent } from "./daemonApi";
import { threadMessagesToStreamEntries } from "./prompterStream";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

let host: HTMLDivElement;
let root: Root;
const render = (node: React.ReactNode) => act(() => root.render(node));
const click = (el: Element) => act(() => { (el as HTMLElement).click(); });

// jsdom has no layout: every row is 20px tall in a 100px viewport.
function fakeLayout(el: HTMLElement) {
  Object.defineProperty(el, "scrollHeight", { configurable: true, get: () => el.children.length * 20 });
  Object.defineProperty(el, "clientHeight", { configurable: true, value: 100 });
}

beforeEach(() => {
  host = document.body.appendChild(document.createElement("div"));
  root = createRoot(host);
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
});

function Feed({ scope, items, sendKey }: { scope: string; items: string[]; sendKey?: string }) {
  const feed = useStickToBottom<HTMLElement>(scope, items, sendKey);
  const attached = useRef(false);
  return (
    <TailList as="div" data-feed="" items={items} scope={scope} identity={(item) => item}
      onScroll={feed.onScroll}
      listRef={(el: HTMLElement | null) => {
        if (el && !attached.current) { fakeLayout(el); attached.current = true; }
        (feed.ref as { current: HTMLElement | null }).current = el;
      }}
      renderItem={(item) => <p key={item}>{item}</p>} />
  );
}

const many = (count: number, prefix = "m") => Array.from({ length: count }, (_, i) => `${prefix}${i}`);
const feed = () => host.querySelector<HTMLElement>("[data-feed]")!;
const rows = () => [...host.querySelectorAll("p")].map((p) => p.textContent);
const scrollTo = (top: number) => act(() => {
  feed().scrollTop = top;
  feed().dispatchEvent(new Event("scroll", { bubbles: true }));
});

describe("chat opens at the bottom", () => {
  it("is at the bottom on open and follows new items", () => {
    render(<Feed scope="a" items={many(10)} />);
    expect(feed().scrollTop).toBe(200);
    render(<Feed scope="a" items={many(11)} />);
    expect(feed().scrollTop).toBe(220);
  });

  it("leaves a scrolled-up reader alone until they send or switch threads", () => {
    render(<Feed scope="a" items={many(20)} />);
    scrollTo(40);
    render(<Feed scope="a" items={many(21)} />);
    expect(feed().scrollTop).toBe(40);
    render(<Feed scope="a" items={many(22)} sendKey="mine" />);
    expect(feed().scrollTop).toBe(440);
    scrollTo(40);
    render(<Feed scope="b" items={many(12, "b")} />);
    expect(feed().scrollTop).toBe(240);
  });
});

describe("bounded tail", () => {
  it("mounts 40 items and reveals older pages without moving the reader", () => {
    render(<Feed scope="a" items={many(100)} />);
    expect(rows()).toHaveLength(40);
    expect(rows()[0]).toBe("m60");
    scrollTo(0);
    const before = feed().scrollHeight;
    click(host.querySelector("[data-action=load-older]")!);
    expect(rows()[0]).toBe("m30");
    expect(feed().scrollTop).toBe(feed().scrollHeight - before);
  });

  it("does not shift the window under a scrolled-up reader", () => {
    render(<Feed scope="a" items={many(50)} />);
    scrollTo(100);
    render(<Feed scope="a" items={many(55)} />);
    expect(rows()[0]).toBe("m10");
    expect(rows()).toHaveLength(45);
  });

  it("shows a history page the host prepends", () => {
    render(<Feed scope="a" items={many(10)} />);
    render(<Feed scope="a" items={[...many(20, "old"), ...many(10)]} />);
    expect(rows()[0]).toBe("old0");
  });

  it("keeps scroll position and the revealed rows when the host prepends a page", () => {
    render(<Feed scope="a" items={many(20)} />);
    scrollTo(40);
    scrollTo(300);
    const before = feed().scrollTop;
    render(<Feed scope="a" items={[...many(28, "old"), ...many(20)]} />);
    expect(rows()[0]).toBe("old0");
    expect(rows()).toHaveLength(48);
    expect(feed().scrollTop).toBeGreaterThan(before);
    scrollTo(feed().scrollHeight);
    expect(rows()[0]).toBe("old0");
  });

  it("does not let the previous thread's scroll position collapse a prepended page", () => {
    render(<Feed scope="a" items={many(20)} />);
    scrollTo(40);
    render(<Feed scope="b" items={many(20, "b")} />);
    render(<Feed scope="b" items={[...many(28, "old"), ...many(20, "b")]} />);
    scrollTo(feed().scrollHeight);
    expect(rows()[0]).toBe("old0");
    expect(rows()).toHaveLength(48);
  });

  it("gives same-timestamp system messages distinct row ids", () => {
    const at = "2026-12-23T00:00:00Z";
    const messages = ["one", "two"].map((id) => ({ id, role: "system" as const, content: id, created_at: at }));
    const entries = threadMessagesToStreamEntries(
      { id: "t", title: "T", model: "auto", provider: "auto", created_at: at, updated_at: at, messages } as DaemonThreadRecord);
    expect(new Set(entries.map((entry) => entry.replyId)).size).toBe(2);
  });

  it("reveals a whole prepended page that is larger than one window step", () => {
    render(<Feed scope="a" items={many(50)} />);
    render(<Feed scope="a" items={[...many(60, "old"), ...many(50)]} />);
    expect(rows()[0]).toBe("old10");
    expect(rows()).toHaveLength(100);
    render(<Feed scope="a" items={[...many(50, "older"), ...many(60, "old"), ...many(50)]} />);
    expect(rows()[0]).toBe("older10");
  });

  it("keeps a selected row with a colon or equals id mounted", () => {
    const ids = many(50, "t3:thread=");
    render(
      <WindowedList step={30} keep={new Set([ids[45]])}>
        {ids.map((id) => <li key={id} data-row="">{id}</li>)}
      </WindowedList>,
    );
    expect(host.querySelectorAll("[data-row]")).toHaveLength(31);
    expect(host.textContent).toContain(ids[45]);
  });

  it("windows long sidebars and keeps the selected row mounted", () => {
    render(
      <WindowedList step={30} keep={new Set(["t70"])}>
        {many(80, "t").map((id) => <li key={id} data-row="">{id}</li>)}
      </WindowedList>,
    );
    expect(host.querySelectorAll("[data-row]")).toHaveLength(31);
    click(host.querySelector("[data-action=show-more]")!);
    expect(host.querySelectorAll("[data-row]")).toHaveLength(61);
  });

  it("does not re-render a panel that stays hidden", () => {
    const panel = (active: boolean, text: string) => <SkipWhileHidden active={active}><b>{text}</b></SkipWhileHidden>;
    render(panel(true, "one"));
    render(panel(false, "two"));
    render(panel(false, "three"));
    expect(host.textContent).toBe("two");
    render(panel(true, "four"));
    expect(host.textContent).toBe("four");
  });
});

describe("delegate pill", () => {
  const entry = { seq: 1, kind: "delegate" as const, agent: "pill-1", model: "opus", status: "working", text: "one\ntwo" };

  it("starts collapsed and keeps the reader's choice across updates and remounts", () => {
    render(<ul><DelegateActivityRow entry={entry} /></ul>);
    const details = () => host.querySelector("details")!;
    expect(details().open).toBe(false);
    expect(host.querySelector(".orch-activity-dot.is-spinning")).not.toBeNull();
    expect(host.querySelector(".orch-activity-model")!.textContent).toBe("opus");
    act(() => {
      details().open = true;
      details().dispatchEvent(new Event("toggle"));
    });
    render(<ul><DelegateActivityRow entry={{ ...entry, status: "completed", text: "done" }} /></ul>);
    expect(details().open).toBe(true);
    render(<ul />);
    render(<ul><DelegateActivityRow entry={entry} /></ul>);
    expect(details().open).toBe(true);
  });
});

describe("delta batching", () => {
  const delta = (message_id: string, text: string, id: string): ParsedSseEvent => ({
    id, eventName: "thread_message_delta", event: { type: "thread_message_delta", thread_id: "t", message_id, delta: text, done: false },
  });

  afterEach(() => vi.unstubAllGlobals());

  it("applies one merged commit per frame and flushes on demand", () => {
    const frames: FrameRequestCallback[] = [];
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => frames.push(cb));
    vi.stubGlobal("cancelAnimationFrame", () => {});
    const apply = vi.fn();
    const batcher = createDeltaBatcher(apply);
    batcher.push(delta("a", "Hel", "1"));
    batcher.push(delta("a", "lo", "2"));
    batcher.push(delta("b", "!", "3"));
    expect(apply).not.toHaveBeenCalled();
    expect(frames).toHaveLength(1);
    frames[0](0);
    expect(apply).toHaveBeenCalledTimes(1);
    expect(apply.mock.calls[0][0]).toEqual([delta("a", "Hello", "2"), delta("b", "!", "3")]);
    batcher.push(delta("a", "x", "4"));
    batcher.flush();
    batcher.flush();
    expect(apply).toHaveBeenCalledTimes(2);
  });
});
