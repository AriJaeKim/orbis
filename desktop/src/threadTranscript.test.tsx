// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render } from "@testing-library/react";
import { createStreamSelector } from "./prompterStream";
import type { DaemonThreadRecord } from "./daemonThreads";
import { OrchestratorPageView } from "./components/orchestrator-page/OrchestratorPage";
import { createInitialLiveChatState } from "./components/live-chat/liveChatState";
import { LiveChatComposerView } from "./components/live-chat/LiveChatComposerPanel";

afterEach(cleanup);
const stamp = "2026-12-15T10:15:00Z";
const reply = "## Review\n\n**OK** <img onerror=bad> [bad](javascript:alert)";
const chat: DaemonThreadRecord = {
  id: "t3:chat", title: "Review", provider: "codex", model: "sol", created_at: stamp, updated_at: stamp,
  messages: [
    { id: "u", role: "user", content: "Review", created_at: stamp },
    { id: "a", role: "assistant", content: reply, created_at: stamp },
  ],
};
const base = { state: { status: "idle" as const, model: "sol" }, draft: "", clarify: false,
  delegateMode: "smart" as const, delegateStreams: 4, readOnly: false, layout: "split" as const };

it("renders T3 and normal turns with identical roles, disclosure, safe Markdown, time and raw copy", () => {
  const select = createStreamSelector();
  const view = (id: string) => <OrchestratorPageView {...base} entries={select({ ...chat, id }, [])} />;
  const { container, rerender } = render(view("native"));
  const stream = () => container.querySelector(".orch-stream")!;
  const normal = [...stream().children].map(row => row.className);
  rerender(view(chat.id));
  expect([...stream().children].map(row => row.className)).toEqual(normal);
  expect(stream().querySelector(".orch-user")?.textContent).toBe("Review");
  const answer = stream().querySelector(".orch-orchestrator")!;
  expect(answer.querySelector(".fw-rt-strong")?.textContent).toBe("OK");
  expect(answer.querySelector("img,script,a")).toBeNull();
  expect(answer.querySelector("time")?.dateTime).toBe(stamp.replace("Z", ".000Z"));
  const writeText = vi.fn();
  Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
  fireEvent.click(answer.querySelector(".orch-copy-btn")!);
  expect(writeText).toHaveBeenCalledWith(reply);
});

it("keeps trace details collapsed and escaped while a T3 reply streams and completes", () => {
  const select = createStreamSelector();
  const traces = [
    { id: "step", type: "command_execution", summary: "<img src=x>", updated_at: stamp, status: "running" },
    { id: "thought", type: "reasoning", summary: "Inspecting", updated_at: stamp, status: "completed" },
  ];
  const view = (text?: string) => <OrchestratorPageView {...base}
    entries={select({ ...chat, traces }, [], text ? { a: text } : undefined)} />;
  const { container, rerender } = render(view(reply + " streaming"));
  const row = container.querySelector(".orch-orchestrator")!;
  expect(row.querySelector(".reply-toggle")?.hasAttribute("disabled")).toBe(true);
  const [tool, thinking] = row.querySelectorAll(".lc-tool-toggle");
  expect(tool.getAttribute("aria-expanded")).toBe("false");
  expect(thinking.textContent).toContain("Thinking");
  expect(row.querySelector(".lc-tool-summary")).toBeNull();
  fireEvent.click(tool);
  expect(row.querySelector(".lc-tool-summary")?.textContent).toBe("<img src=x>");
  expect(row.querySelector("img")).toBeNull();
  traces[0].status = "completed";
  rerender(view());
  expect(tool.textContent).toContain("Completed");
  expect(tool.getAttribute("aria-expanded")).toBe("true");
  expect(row.querySelector(".reply-toggle")?.hasAttribute("disabled")).toBe(false);
});

it("uses shared rows in live chat without dropping attachment or approval controls", () => {
  const state = createInitialLiveChatState(chat.id, { messages: [
    { id: "u", role: "user", text: "Review", createdAt: stamp,
      attachments: [{ id: "file", filename: "example.txt", sizeBytes: 100 }] },
    { id: "a", role: "assistant", text: reply, streaming: true, createdAt: stamp,
      toolCalls: [{ id: "tool", toolName: "Read", kind: "approval", status: "pending_approval", summary: "Read file" }] },
  ] });
  const approve = vi.fn();
  const { container } = render(<LiveChatComposerView state={state} dispatch={vi.fn()} onApproveTool={approve} />);
  expect(container.querySelector(".orch-user .lc-file-name")?.textContent).toBe("example.txt");
  expect(container.querySelector(".orch-orchestrator .fw-rt-strong")?.textContent).toBe("OK");
  expect(container.querySelector(".lc-msg img")).toBeNull();
  expect(container.querySelector(".orch-msg-foot .orch-copy-btn")).toBeTruthy();
  fireEvent.click(container.querySelector(".lc-btn-approve")!);
  expect(approve).toHaveBeenCalledWith("a", "tool");
});

it("projects bridge message IDs and numeric timestamps, and keeps status rows out of reply text", () => {
  const select = createStreamSelector();
  const messages = JSON.parse(JSON.stringify([
    { message_id: "status", role: "turn_status", content: "In progress" },
    { message_id: "tool", role: "tool", content: "<script>x</script>" },
    { message_id: "answer", role: "assistant", created_at: Date.parse(stamp), content: "Working" },
  ]));
  const thread = { ...chat, id: "bridge", source: "t3", messages };
  const entries = select(thread, [], { answer: "Working on it" });
  expect(entries).toHaveLength(1);
  expect(entries[0]).toMatchObject({ kind: "orchestrator", text: "Working on it", streaming: true,
    createdAt: new Date(stamp).toISOString(), replyId: JSON.stringify(["bridge", "answer"]) });
  expect(entries[0].activity?.map(step => step.detail)).toEqual(["In progress", "<script>x</script>"]);
  expect(select(thread, [], { answer: "Working on it" })[0]).toBe(entries[0]);
});
