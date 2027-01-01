import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ChatSubmissionRejectedError, type ChatSendRequest } from "./types";
import {
  LiveChatComposerPanel,
  LiveChatComposerView,
  type LiveChatComposerPanelProps,
  type LiveChatComposerViewProps,
} from "./LiveChatComposerPanel";
import { useLiveChatComposer } from "./useLiveChatComposer";

let root: Root | undefined;

afterEach(async () => {
  await act(() => root?.unmount());
  root = undefined;
  vi.unstubAllGlobals();
});

function mountComposer() {
  const document = new EventTarget();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("document", document);
  vi.stubGlobal("window", { document, HTMLIFrameElement: class {} });
  const container = Object.assign(new EventTarget(), {
    nodeType: 1,
    tagName: "DIV",
    namespaceURI: "http://www.w3.org/1999/xhtml",
    ownerDocument: document,
  });
  root = createRoot(container as unknown as Element);
  let view: LiveChatComposerViewProps;
  function Probe(props: LiveChatComposerPanelProps) {
    view = useLiveChatComposer(props);
    return null;
  }
  return {
    render: (props: LiveChatComposerPanelProps) => act(() => {
      root!.render(<Probe key={LiveChatComposerPanel(props).key} {...props} />);
    }),
    get view() { return view; },
    html: () => renderToStaticMarkup(<LiveChatComposerView {...view} />),
  };
}

const two = [
  { id: "a1", filename: "spec.pdf", sizeBytes: 100 },
  { id: "a2", filename: "shot.png", sizeBytes: 200 },
];

/** Stub host: records every request; behavior is supplied per test. */
function stubHost(behavior: (req: ChatSendRequest) => Promise<void> | void) {
  const requests: ChatSendRequest[] = [];
  const onSend = vi.fn(async (req: ChatSendRequest) => {
    requests.push(req);
    await behavior(req);
  });
  return { requests, onSend };
}

async function send(composer: ReturnType<typeof mountComposer>) {
  await act(async () => { composer.view.onSend!(); });
}

describe("Live chat submission recovery", () => {
  it("restores the exact prompt and 2 attachments after an explicit rejection, with no retransmission", async () => {
    const composer = mountComposer();
    const host = stubHost(() => { throw new ChatSubmissionRejectedError("Queue full"); });
    await composer.render({
      threadId: "t", onSend: host.onSend,
      initialState: { draft: "  Summarise these  ", attachments: two },
    });
    await send(composer);

    const user = composer.view.state.messages.find((m) => m.role === "user")!;
    expect(user).toMatchObject({ delivery: "rejected", deliveryReason: "Queue full" });
    expect(composer.view.state.messages.some((m) => m.role === "assistant")).toBe(false);
    expect(composer.view.state.streamingRunId).toBeNull();
    expect(composer.view.state).toMatchObject({ draft: "", attachments: [] });
    expect(composer.html()).toContain("Restore to composer");

    await act(async () => { composer.view.onRestoreSubmission!(user.id); });
    expect(composer.view.state.draft).toBe("Summarise these");
    expect(composer.view.state.attachments).toEqual(two);
    expect(composer.html()).not.toContain("Restore to composer");
    expect(host.onSend).toHaveBeenCalledTimes(1);
  });

  it("never overwrites a newer draft or its attachments when restoring", async () => {
    const composer = mountComposer();
    const host = stubHost((req) => { req.onStreamEvent({ ...req, type: "rejected", reason: "Policy" }); });
    await composer.render({
      threadId: "t", onSend: host.onSend,
      initialState: { draft: "Old prompt", attachments: two },
    });
    await send(composer);
    const user = composer.view.state.messages[0]!;
    expect(user.delivery).toBe("rejected");

    const newer = { id: "a3", filename: "new.txt", sizeBytes: 5 };
    await act(() => {
      composer.view.dispatch({ type: "SET_DRAFT", draft: "Newer thought" });
      composer.view.dispatch({ type: "ADD_ATTACHMENT", candidate: newer });
      composer.view.dispatch({ type: "ADD_ATTACHMENT", candidate: two[0]! });
    });
    await act(async () => { composer.view.onRestoreSubmission!(user.id); });
    expect(composer.view.state.draft).toBe("Old prompt\n\nNewer thought");
    expect(composer.view.state.attachments.map((a) => a.id)).toEqual(["a1", "a2", "a3"]);

    // Restoring twice is a no-op.
    await act(async () => { composer.view.onRestoreSubmission!(user.id); });
    expect(composer.view.state.draft).toBe("Old prompt\n\nNewer thought");
    expect(host.onSend).toHaveBeenCalledTimes(1);
  });

  it("shows delivery-unknown on acknowledgement loss and does not retransmit or offer restore", async () => {
    const composer = mountComposer();
    const host = stubHost(() => { throw new Error("socket closed"); });
    await composer.render({
      threadId: "t", onSend: host.onSend,
      initialState: { draft: "Maybe delivered", attachments: two },
    });
    await send(composer);
    expect(composer.view.state.messages[0]).toMatchObject({ delivery: "unknown", attachments: two });
    expect(composer.html()).toContain("Delivery unknown");
    expect(composer.html()).not.toContain("Restore to composer");

    // EOF with no ack is also unknown.
    const eof = stubHost(() => undefined);
    await composer.render({ threadId: "t2", onSend: eof.onSend, initialState: { draft: "Silent host" } });
    await send(composer);
    expect(composer.view.state.messages[0]).toMatchObject({ delivery: "unknown" });
    await act(async () => { composer.view.onRestoreSubmission!(composer.view.state.messages[0]!.id); });
    expect(composer.view.state.draft).toBe("");
    expect(host.onSend).toHaveBeenCalledTimes(1);
    expect(eof.onSend).toHaveBeenCalledTimes(1);
  });

  it("keeps accepted status and partial output when the run fails after acceptance", async () => {
    const composer = mountComposer();
    const host = stubHost((req) => {
      req.onStreamEvent({ ...req, type: "accepted" });
      req.onStreamEvent({ ...req, type: "chunk", chunk: "Partial " });
      req.onStreamEvent({ ...req, type: "chunk", chunk: "answer" });
      req.onStreamEvent({ ...req, type: "error", error: "Provider dropped" });
    });
    await composer.render({
      threadId: "t", onSend: host.onSend,
      initialState: { draft: "Do work", attachments: two },
    });
    await send(composer);

    const [user, assistant] = composer.view.state.messages;
    expect(user).toMatchObject({ delivery: "accepted" });
    expect(assistant).toMatchObject({ text: "Partial answer", streaming: false, interrupted: true });
    expect(composer.view.state).toMatchObject({ streamingRunId: null, error: "Provider dropped" });
    expect(composer.html()).not.toContain("Restore to composer");
    expect(composer.html()).toContain("partial output kept");
    expect(host.onSend).toHaveBeenCalledTimes(1);
  });

  it("ignores a late rejection after acceptance", async () => {
    const composer = mountComposer();
    const host = stubHost((req) => {
      req.onStreamEvent({ ...req, type: "chunk", chunk: "Hi" });
      req.onStreamEvent({ ...req, type: "rejected", reason: "too late" });
      req.onStreamEvent({ ...req, type: "complete" });
    });
    await composer.render({ threadId: "t", onSend: host.onSend, initialState: { draft: "Go" } });
    await send(composer);
    expect(composer.view.state.messages[0]).toMatchObject({ delivery: "accepted" });
    expect(composer.view.state.messages[1]).toMatchObject({ text: "Hi", streaming: false });
    expect(composer.view.state.error).toBeNull();
  });
});
