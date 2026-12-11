// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { OrchestratorPage } from "./OrchestratorPage";
import {
  extractShortIdHex,
  formatSideChatLabel,
  formatSideChatTooltip,
  SIDE_CHAT_MAX_LABEL_CHARS,
  SideChatsStrip,
  type SideChatItem,
} from "./SideChatsStrip";

afterEach(() => {
  cleanup();
});

const SAMPLE_ITEMS: SideChatItem[] = [
  {
    id: "thr-main-1",
    title: "Main Thread",
    kind: "thread",
    status: "idle",
    model: "claude-sonnet-4-6",
  },
  {
    id: "del-9f8e7d6c",
    title: "del-9f8e7d6c",
    kind: "subagent",
    status: "working",
    model: "gemini-4-neon",
    unreadCount: 2,
  },
  {
    id: "thr-long-001",
    title: "Implement Vite Tauri side chats strip and subagent inspector drawer",
    kind: "thread",
    status: "completed",
    model: "claude-opus-4-6",
  },
];

describe("SideChatsStrip helpers", () => {
  it("extracts 4-char lowercase hex suffixes and formats Sub · <4hex> fallback labels", () => {
    expect(extractShortIdHex("del-9f8e7d6c")).toBe("9f8e");
    expect(extractShortIdHex("sub-F00D")).toBe("f00d");
    expect(formatSideChatLabel({ id: "del-9f8e7d6c", title: "" })).toBe("Sub · 9f8e");
    expect(formatSideChatLabel({ id: "del-9f8e7d6c", title: "del-9f8e7d6c" })).toBe("Sub · 9f8e");
  });

  it("caps long titles to SIDE_CHAT_MAX_LABEL_CHARS (18) while preserving full title in tooltip", () => {
    const longItem = SAMPLE_ITEMS[2];
    const label = formatSideChatLabel(longItem);
    expect(label.length).toBeLessThanOrEqual(SIDE_CHAT_MAX_LABEL_CHARS);
    expect(label.endsWith("…")).toBe(true);

    const tooltip = formatSideChatTooltip(longItem);
    expect(tooltip).toContain(longItem.title!);
    expect(tooltip).toContain("completed");
    expect(tooltip).toContain("claude-opus-4-6");
  });

  it("redacts secrets in thread titles before truncating pill labels", () => {
    const ghoTok = ["gho_", "SecretToken1234567890SecretToken1234"].join("");
    const label = formatSideChatLabel({
      id: "thr-sec-1",
      title: `Fix ${ghoTok} leak`,
    });
    expect(label).not.toContain("gho_");
    expect(label).not.toContain("SecretToken");
    expect(label).toContain("[REDACTED]");
    expect(label.length).toBeLessThanOrEqual(SIDE_CHAT_MAX_LABEL_CHARS);

    const bearerLabel = formatSideChatLabel({
      id: "thr-sec-2",
      title: "Bearer my_raw_secret_token_value",
    });
    expect(bearerLabel).not.toContain("my_raw_secret");
    expect(bearerLabel).toContain("Bearer [RED");
  });
});

describe("SideChatsStrip component", () => {
  it("renders nothing when items is empty", () => {
    const { container } = render(<SideChatsStrip items={[]} onSelect={vi.fn()} />);
    expect(container.firstChild).toBeNull();
  });

  it("renders compact chips with tooltips, active state, unread badge, and handles switching", () => {
    const onSelect = vi.fn();
    const onInspect = vi.fn();

    render(
      <SideChatsStrip
        items={SAMPLE_ITEMS}
        activeId="thr-main-1"
        onSelect={onSelect}
        onInspectSubagents={onInspect}
      />,
    );

    const strip = screen.getByTestId("side-chats-strip");
    expect(strip.getAttribute("aria-label")).toBe("Side chats and subagents");

    const mainBtn = screen.getByRole("button", { name: "Main Thread" });
    expect(mainBtn.getAttribute("aria-current")).toBe("true");
    expect(mainBtn.getAttribute("title")).toContain("Main Thread");

    const subBtn = screen.getByRole("button", { name: /Sub · 9f8e/ });
    expect(subBtn.getAttribute("aria-current")).toBeNull();
    expect(subBtn.getAttribute("title")).toContain("del-9f8e7d6c");
    expect(subBtn.textContent).toContain("2");

    fireEvent.click(subBtn);
    expect(onSelect).toHaveBeenCalledTimes(1);
    expect(onSelect).toHaveBeenCalledWith("del-9f8e7d6c", SAMPLE_ITEMS[1]);

    const longBtn = screen.getByTitle(/Implement Vite Tauri side chats strip/);
    expect(longBtn.textContent!.length).toBeLessThanOrEqual(SIDE_CHAT_MAX_LABEL_CHARS);
    fireEvent.click(longBtn);
    expect(onSelect).toHaveBeenCalledWith("thr-long-001", SAMPLE_ITEMS[2]);

    fireEvent.click(screen.getByRole("button", { name: "Inspect subagents" }));
    expect(onInspect).toHaveBeenCalledTimes(1);
  });

  it("renders above the composer in OrchestratorPage and switches threads on click", () => {
    const onSelectSideChat = vi.fn();
    const { container } = render(
      <OrchestratorPage
        state={{ status: "running", model: "claude-sonnet-4-6" }}
        entries={[{ seq: 1, kind: "user", text: "Check subagents" }]}
        viewportWidthPx={1280}
        sideChats={SAMPLE_ITEMS}
        activeSideChatId="thr-main-1"
        onSelectSideChat={onSelectSideChat}
      />,
    );

    const strip = screen.getByTestId("side-chats-strip");
    const composer = container.querySelector("footer.orch-composer");
    expect(composer).not.toBeNull();
    // Strip must appear immediately before the composer in DOM order.
    expect(strip.compareDocumentPosition(composer!)).toBe(Node.DOCUMENT_POSITION_FOLLOWING);

    fireEvent.click(screen.getByRole("button", { name: /Sub · 9f8e/ }));
    expect(onSelectSideChat).toHaveBeenCalledWith("del-9f8e7d6c", SAMPLE_ITEMS[1]);
  });
});
