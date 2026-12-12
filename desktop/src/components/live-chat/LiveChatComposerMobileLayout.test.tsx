// @vitest-environment jsdom
import { cleanup, fireEvent, render, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { createDefaultProviderConfigs, saveProviderConnectConfigs, PROVIDER_CONNECT_STORAGE_KEY } from "../provider-connect";
import {
  createInitialLiveChatState,
  LiveChatComposerView,
  liveChatReducer,
  type LiveChatState,
} from "./index";

interface FsReadSync {
  readFileSync: (path: string, encoding: "utf8") => string;
}

async function readComposerCss(): Promise<string> {
  const mod = "node:fs";
  const fs = (await import(/* @vite-ignore */ mod)) as FsReadSync;
  // jsdom gives import.meta.url an http: scheme, so resolve from the Vitest root (desktop/).
  return fs.readFileSync("src/components/live-chat/live-chat.css", "utf8");
}

/** Body of the first top-level rule whose selector list is exactly `selector`. */
function ruleBody(css: string, selector: string): string {
  const start = css.indexOf(`${selector} {`);
  expect(start, `missing CSS rule for ${selector}`).toBeGreaterThanOrEqual(0);
  return css.slice(start, css.indexOf("}", start));
}

function streamingState(): LiveChatState {
  let state = createInitialLiveChatState("thread-mobile");
  state = liveChatReducer(state, { type: "SET_DRAFT", draft: "hello" });
  state = liveChatReducer(state, {
    type: "SEND_PROMPT",
    runId: "run-mobile",
    userMessageId: "u-mobile",
    assistantMessageId: "a-mobile",
    createdAt: "2026-12-10T12:00:00Z",
  });
  return state;
}

afterEach(() => cleanup());

describe("mobile composer bar layout", () => {
  it("renders the Provider/Model picker inside the right-aligned action group, after the left group", () => {
    const { container, getByTestId } = render(
      <LiveChatComposerView state={createInitialLiveChatState("thread-mobile")} dispatch={() => undefined} />,
    );

    const bar = getByTestId("lc-composer-bar");
    const left = container.querySelector(".lc-composer-left") as HTMLElement;
    const actions = getByTestId("lc-composer-actions");
    const picker = getByTestId("lc-model-picker");
    const voice = actions.querySelector(".lc-voice-badge") as HTMLElement;
    const send = within(actions).getByRole("button", { name: "Send" });

    expect(left).toBeTruthy();
    expect(bar.contains(left)).toBe(true);
    expect(bar.contains(actions)).toBe(true);
    // + and Tools sit strictly inside the left group
    expect(within(left).getByLabelText("Attach files")).toBeTruthy();
    expect(within(left).getByText("Auto-Delegate: Auto")).toBeTruthy();
    expect(actions.contains(within(left).getByLabelText("Attach files"))).toBe(false);
    // Provider/Model ⌄ | 🎙 | ↑ sit strictly inside the right action group in order
    expect(actions.contains(picker)).toBe(true);
    expect(actions.contains(voice)).toBe(true);
    expect(actions.contains(send)).toBe(true);
    expect(left.compareDocumentPosition(actions) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(picker.compareDocumentPosition(voice) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(voice.compareDocumentPosition(send) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("keeps the Provider and Model selects visible and enabled (not hidden on mobile)", () => {
    const { getByTestId } = render(
      <LiveChatComposerView state={createInitialLiveChatState("thread-mobile")} dispatch={() => undefined} />,
    );
    const picker = getByTestId("lc-model-picker");
    const provider = within(picker).getByTitle("Provider") as HTMLSelectElement;
    const model = within(picker).getByTitle("Model") as HTMLSelectElement;

    for (const select of [provider, model]) {
      expect(select.tagName).toBe("SELECT");
      expect(select.disabled).toBe(false);
      expect(select.hidden).toBe(false);
      expect(select.getAttribute("aria-hidden")).toBeNull();
    }
    expect(getByTestId("lc-composer-actions").contains(picker)).toBe(true);
  });

  it("shows the configured API profile independently of subscription Codex", () => {
    const dispatch = vi.fn();
    const state = createInitialLiveChatState("thread-api");
    const view = render(<LiveChatComposerView state={state} dispatch={dispatch} />);
    const picker = within(view.getByTestId("lc-model-picker"));
    expect(picker.queryByText("Codex API Key")).toBeNull();
    const configs = createDefaultProviderConfigs();
    configs.codex_api = { ...configs.codex_api, enabled: true, defaultModel: "my-api-model" };
    try {
      expect(saveProviderConnectConfigs(configs)).toBe(true);
      view.rerender(<LiveChatComposerView state={state} dispatch={dispatch} />);
      fireEvent.change(picker.getByTitle("Provider"), { target: { value: "codex_api" } });
      expect(dispatch).toHaveBeenCalledWith({ type: "SET_FAMILY", family: "codex_api" });
      const selected = liveChatReducer(state, { type: "SET_FAMILY", family: "codex_api" });
      view.rerender(<LiveChatComposerView state={selected} dispatch={dispatch} />);
      expect(picker.getByText("my-api-model")).toBeTruthy();
      expect(picker.getByText("Codex")).toBeTruthy();
    } finally {
      localStorage.removeItem(PROVIDER_CONNECT_STORAGE_KEY);
    }
  });

  it("dispatches provider and exact model changes from the mobile picker", () => {
    const dispatch = vi.fn();
    const state = liveChatReducer(createInitialLiveChatState("thread-mobile"), {
      type: "SET_FAMILY",
      family: "claude",
    });
    const { getByTestId } = render(<LiveChatComposerView state={state} dispatch={dispatch} />);
    const picker = getByTestId("lc-model-picker");

    fireEvent.change(within(picker).getByTitle("Provider"), { target: { value: "codex" } });
    expect(dispatch).toHaveBeenCalledWith(expect.objectContaining({ type: "SET_FAMILY", family: "codex" }));

    const model = within(picker).getByTitle("Model") as HTMLSelectElement;
    const firstRealModel = Array.from(model.options).find((o) => o.value !== "auto");
    expect(firstRealModel, "claude provider must expose at least one non-Auto model option").toBeDefined();
    fireEvent.change(model, { target: { value: firstRealModel!.value } });
    expect(dispatch).toHaveBeenCalledWith(
      expect.objectContaining({ type: "SET_MODEL", model: firstRealModel!.value }),
    );
  });

  it("swaps Send for Stop inside the same right-aligned action group while streaming", () => {
    const { getByTestId } = render(
      <LiveChatComposerView state={streamingState()} dispatch={() => undefined} />,
    );
    const actions = getByTestId("lc-composer-actions");
    expect(within(actions).getByText("Stop / Cancel Run")).toBeTruthy();
    expect(within(actions).queryByText("Send")).toBeNull();
    expect(actions.contains(getByTestId("lc-model-picker"))).toBe(true);
  });

  it("right-aligns the action group in CSS and never hides the picker with a media query", async () => {
    const css = await readComposerCss();

    expect(ruleBody(css, ".lc-composer-bar")).toContain("justify-content: space-between;");
    expect(ruleBody(css, ".lc-composer-left")).toContain("justify-content: flex-start;");
    const actions = ruleBody(css, ".lc-composer-actions");
    expect(actions).toContain("margin-left: auto;");
    expect(actions).toContain("justify-content: flex-end;");
    expect(ruleBody(css, ".lc-picker")).not.toContain("display: none");

    // No rule anywhere (including inside @media blocks) may hide the picker.
    const hidesPicker = /\.lc-(picker|picker-select|composer-actions)\b[^{]*\{[^}]*display:\s*none/;
    expect(hidesPicker.test(css)).toBe(false);
  });
});
