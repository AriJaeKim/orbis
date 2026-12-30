// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { LinkHost } from "./components/LinkHost";
import { LINK_EVENT, linkTarget, openExternal, proseTarget, type LinkRequest } from "./linkTargets";
import { ChatMessageContent } from "./components/ChatMessageContent";
import { RichText } from "./RichText";

const ipc = vi.hoisted(() => ({ isTauri: vi.fn(() => true), invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ipc);
vi.mock("./components/T3ThreadTranscript", () => ({
  T3ThreadTranscript: ({ threadId }: { threadId: string }) => <p>thread {threadId}</p>,
}));
vi.mock("./routeRegistry", () => ({ WorkPanel: ({ id, itemId }: { id: string; itemId?: string }) => <p>panel {id} {itemId}</p> }));

const UNSAFE = [
  "javascript:alert(1)", "JaVaScRiPt:alert(1)", "data:text/html,x", "vbscript:x", "blob:https://a.test/1", "ftp://a.test/x",
  "file://server/share/a.png", "../../secret/a.ts:3", "output/../../a.png", "output/%2e%2e/a.png",
];
const PR = "https://github.com/AriJaeKim/orbis/pull/802";

beforeEach(() => {
  ipc.isTauri.mockReturnValue(true);
  ipc.invoke.mockReset();
  ipc.invoke.mockResolvedValue(undefined);
});
afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe("linkTarget", () => {
  it("sorts web, workspace and in-app links", () => {
    expect(linkTarget("https://example.com/a")).toEqual({ kind: "external", url: "https://example.com/a" });
    expect(linkTarget(PR)).toEqual({ kind: "pull_request", url: PR });
    expect(linkTarget("BL-1234")).toEqual({ kind: "backlog", id: "BL-1234" });
    expect(linkTarget("t3-thread://v2/env-1/abc-123")).toEqual({ kind: "thread", id: "t3:abc-123" });
    expect(linkTarget("src/app.rs:42")).toEqual({ kind: "file", path: "src/app.rs", line: 42 });
    expect(linkTarget("src/app.rs#L10-L20")).toEqual({ kind: "file", path: "src/app.rs", line: 10, endLine: 20 });
    expect(linkTarget("file:///C:/work/my%20app/main.rs#L7")).toEqual({ kind: "file", path: "C:/work/my app/main.rs", line: 7 });
    expect(linkTarget("file:///home/example/out/chart.png")).toEqual({ kind: "file", path: "/home/example/out/chart.png" });
  });

  it.each(UNSAFE)("leaves %s inert", raw => {
    expect(linkTarget(raw)).toBeNull();
    expect(proseTarget(raw)).toBeNull();
    const { container } = render(<RichText text={`[go](${raw}) and ${raw}`} />);
    expect(container.querySelector("a, button")).toBeNull();
  });

  it("does not take ordinary prose for a file", () => {
    for (const word of ["and/or", "10:30", "clip.mp4", "BL-", "main.rs", "C:"]) expect(proseTarget(word)).toBeNull();
  });
});

describe("links in the user's own messages", () => {
  const disclosure = { disclosureKey: "m1", hidden: false, streaming: false, toggle: () => {} };
  const show = (text: string) =>
    render(<ChatMessageContent kind="user" disclosure={disclosure} text={text} />).container;

  it("makes every kind of link active and keeps the text exactly as typed", () => {
    const text = "# see  https://example.com/a,\n\n  **src/app.rs:42** and\tt3-thread://abc-123\n- (BL-42) `src/b.ts:7` "
      + "[docs](https://example.com/d) end";
    const view = show(text);
    expect(view.textContent!.startsWith(text)).toBe(true);
    expect([...view.querySelectorAll("a, button.fw-rt-link")].map(node => node.textContent)).toEqual([
      "https://example.com/a", "src/app.rs:42", "t3-thread://abc-123", "BL-42", "src/b.ts:7", "https://example.com/d",
    ]);
    expect(view.querySelector("h1, strong, li, code")).toBeNull();
    fireEvent.click(screen.getByRole("link", { name: "https://example.com/d" }));
    expect(ipc.invoke.mock.calls).toEqual([["open_external_url", { url: "https://example.com/d" }]]);
  });

  it("does not turn a glob into an absolute path", () => {
    show("run **/app.rs:42 now");
    expect(screen.queryByRole("button", { name: "/app.rs:42" })).toBeNull();
  });

  it("opens a file:line reference", () => {
    const seen: LinkRequest[] = [];
    const listen = (event: Event) => { seen.push((event as CustomEvent<LinkRequest>).detail); event.preventDefault(); };
    window.addEventListener(LINK_EVENT, listen);
    show("look at src/app.rs:42.");
    fireEvent.click(screen.getByRole("button", { name: "src/app.rs:42" }));
    window.removeEventListener(LINK_EVENT, listen);
    expect(seen).toEqual([{ kind: "file", path: "src/app.rs", line: 42 }]);
  });

  it.each(UNSAFE)("leaves %s inert", raw => {
    const text = `[go](${raw}) \`${raw}\` ${raw}`;
    const view = show(text);
    expect(view.querySelector("a, button.fw-rt-link")).toBeNull();
    expect(view.textContent).toContain(text);
  });
});

describe("followed links", () => {
  it("opens a web link in the system browser without navigating", async () => {
    render(<RichText text="[site](https://example.com/a) and https://b.test/c(d)." />);
    const [site, bare] = screen.getAllByRole("link");
    expect(fireEvent.click(site)).toBe(false);
    expect(bare.textContent).toBe("https://b.test/c(d)");
    expect(fireEvent(bare, new MouseEvent("auxclick", { bubbles: true, cancelable: true, button: 1 }))).toBe(false);
    expect(ipc.invoke.mock.calls).toEqual([
      ["open_external_url", { url: "https://example.com/a" }], ["open_external_url", { url: "https://b.test/c(d)" }],
    ]);
  });

  it("never opens an unsafe address", () => {
    const open = vi.spyOn(window, "open").mockReturnValue(null);
    for (const raw of UNSAFE) openExternal(raw);
    ipc.isTauri.mockReturnValue(false);
    for (const raw of UNSAFE) openExternal(raw);
    expect(open).not.toHaveBeenCalled();
    expect(ipc.invoke).not.toHaveBeenCalled();
  });

  it("offers a pull request to the app first, then to the browser", () => {
    const seen: LinkRequest[] = [];
    let handle = false;
    const listen = (event: Event) => {
      seen.push((event as CustomEvent<LinkRequest>).detail);
      if (handle) event.preventDefault();
    };
    window.addEventListener(LINK_EVENT, listen);
    render(<><LinkHost /><RichText text={PR} /></>);
    fireEvent.click(screen.getByRole("link"));
    handle = true;
    fireEvent.click(screen.getByRole("link"));
    window.removeEventListener(LINK_EVENT, listen);
    expect(seen).toEqual([{ kind: "pull_request", url: PR }, { kind: "pull_request", url: PR }]);
    expect(ipc.invoke.mock.calls).toEqual([["open_external_url", { url: PR }]]);
  });

  it("shows a linked file at its line, through the daemon", async () => {
    HTMLElement.prototype.scrollIntoView = vi.fn();
    ipc.invoke.mockResolvedValue({ ok: true, content: "a\nb\nc\nd", binary: false, truncated: false });
    render(<><LinkHost /><RichText text="See `src/app.ts#L2-L3`." /></>);
    fireEvent.click(screen.getByRole("button", { name: "src/app.ts#L2-L3" }));
    const dialog = await screen.findByRole("dialog", { name: "app.ts" });
    await vi.waitFor(() => expect(dialog.querySelectorAll(".fw-source-hit")).toHaveLength(2));
    expect(ipc.invoke.mock.calls).toEqual([["daemon_read_workspace_file", { value: "src/app.ts" }]]);
    fireEvent.click(screen.getByRole("button", { name: "Close" }));
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("opens threads and backlog items in the app", async () => {
    render(<><LinkHost /><RichText text="t3-thread://abc-123 blocks BL-42, today" /></>);
    fireEvent.click(screen.getByRole("button", { name: "t3-thread://abc-123" }));
    expect(await screen.findByText("thread t3:abc-123")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Close" }));
    fireEvent.click(screen.getByRole("button", { name: "BL-42" }));
    expect(await screen.findByText("panel queue-bookmarks BL-42")).toBeTruthy();
    expect(ipc.invoke).not.toHaveBeenCalled();
  });

  it("shows the address when the browser does not open", async () => {
    ipc.invoke.mockRejectedValue("no browser");
    render(<LinkHost />);
    await act(async () => openExternal("https://example.com/a"));
    expect((await screen.findByRole("alert")).textContent).toContain("did not open");
    expect(screen.getByText("https://example.com/a")).toBeTruthy();
  });
});
