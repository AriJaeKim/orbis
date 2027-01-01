
import { act, Children, isValidElement, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ProviderConnectCard, type ProviderConnectCardProps } from "./ProviderConnectCard";

const checkedAt = "2024-02-29T00:00:00Z";
const nowMs = Date.parse(checkedAt);
const connected = { status: "connected", checkedAt };
const signedOut = { status: "needs_sign_in", checkedAt };
const cliSignIn = { claude: signedOut, codex: signedOut, gemini: signedOut };
let root: Root | undefined;

afterEach(async () => {
  await act(() => root?.unmount());
  root = undefined;
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

function buttons(node: ReactNode): Array<{ children: ReactNode; onClick: () => void; disabled: boolean }> {
  return Children.toArray(node).flatMap((child) => {
    if (!isValidElement(child)) return [];
    return child.type === "button" ? [child.props] : buttons(child.props.children);
  });
}

function mount() {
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
  let view: ReactNode;
  function Probe(props: ProviderConnectCardProps) {
    // Run the component's actual hooks under React without a browser DOM.
    view = ProviderConnectCard(props);
    return null;
  }
  return {
    render: (props: ProviderConnectCardProps) => act(() => root!.render(<Probe {...props} />)),
    markup: () => renderToStaticMarkup(<>{view}</>),
    buttons: () => buttons(view),
    unmount: () => act(() => { root!.unmount(); root = undefined; }),
  };
}

describe("ProviderConnectCard", () => {
  it("offers setup for missing CLI and refresh for stale and unknown observations", async () => {
    const card = mount();
    const setup = vi.fn();
    const launch = vi.fn();
    const copy = vi.fn();
    const refresh = vi.fn();
    await card.render({
      nowMs,
      observations: {
        claude: { ...connected, status: "cli_missing" },
        codex: { ...signedOut, checkedAt: "2024-02-28T00:00:00Z" },
        local: connected,
      },
      onOpenSetup: setup,
      onLaunchSignIn: launch,
      onCopyCommand: copy,
      onRefreshStatus: refresh,
    });

    const html = card.markup();
    expect(html).toContain(">Connected<");
    expect(html).toContain(">CLI missing<");
    expect(html).toContain(">Set up Claude CLI<");
    expect(html).not.toMatch(/href="https?:\/\//i);
    expect(html).toContain('role="status" aria-live="polite" aria-atomic="true"');
    const renderedButtons = card.buttons();
    expect(renderedButtons).toHaveLength(3);
    expect(renderedButtons.map(({ children }) => Array.isArray(children) ? children.join("") : children))
      .toEqual(["Set up Claude CLI", "Check connection", "Check connection"]);
    await act(async () => renderedButtons[0].onClick());
    expect(setup).toHaveBeenCalledExactlyOnceWith("claude");
    expect(card.markup()).toContain("Setup guide opened.");
    for (const button of card.buttons().slice(1)) {
      await act(async () => button.onClick());
    }
    expect(refresh.mock.calls).toEqual([["codex"], ["gemini"]]);
    expect(launch).not.toHaveBeenCalled();
    expect(copy).not.toHaveBeenCalled();
  });

  it.each([["bonsai", "Bonsai"], ["ollama", "Ollama"]] as const)(
    "renders and checks the configured %s backend", async (backend, name) => {
      const card = mount();
      const check = vi.fn();
      const launch = vi.fn();
      await card.render({
        nowMs,
        localBackend: backend,
        observations: { claude: connected, codex: connected, gemini: connected, local: { status: "offline", checkedAt } },
        onCheckLocalHealth: check,
        onLaunchSignIn: launch,
      });

      expect(card.markup()).toContain(`>Check ${name} health<`);
      expect(card.markup()).not.toMatch(/ollama serve|Sign in/i);
      if (backend === "bonsai") expect(card.markup()).not.toMatch(/ollama/i);
      expect(card.buttons()).toHaveLength(1);
      await act(async () => card.buttons()[0].onClick());
      expect(check).toHaveBeenCalledExactlyOnceWith(backend);
      expect(launch).not.toHaveBeenCalled();
    },
  );

  it("offers local configuration when the offline backend is unspecified", async () => {
    const card = mount();
    const configure = vi.fn();
    await card.render({
      nowMs,
      observations: { claude: connected, codex: connected, gemini: connected, local: { status: "offline", checkedAt } },
      onConfigureLocal: configure,
    });
    expect(card.markup()).toContain(">Configure local inference<");
    expect(card.buttons()).toHaveLength(1);
    await act(async () => card.buttons()[0].onClick());
    expect(configure).toHaveBeenCalledExactlyOnceWith();
  });

  it("blocks same-turn and pending actions across providers and releases on success", async () => {
    const card = mount();
    let finish!: () => void;
    const launch = vi.fn(() => new Promise<void>((resolve) => { finish = resolve; }));
    const copy = vi.fn();
    const vault = vi.fn();
    await card.render({ nowMs, observations: cliSignIn, onLaunchSignIn: launch, onCopyCommand: copy, onOpenKeyVault: vault });
    const initial = card.buttons();
    await act(async () => {
      initial[0].onClick();
      initial[4].onClick();
      initial[8].onClick();
    });
    expect(launch).toHaveBeenCalledExactlyOnceWith("claude");
    expect(copy).not.toHaveBeenCalled();
    expect(vault).not.toHaveBeenCalled();
    expect(card.buttons().every(({ disabled }) => disabled)).toBe(true);
    await act(async () => finish());
    expect(card.markup()).toContain("Sign-in flow opened.");
    await act(async () => card.buttons()[4].onClick());
    expect(copy).toHaveBeenCalledExactlyOnceWith("codex login");
    await act(async () => card.buttons()[8].onClick());
    expect(vault).toHaveBeenCalledExactlyOnceWith("gemini");
  });

  it("copies via the clipboard when no host override is supplied", async () => {
    const card = mount();
    const writeText = vi.fn();
    vi.stubGlobal("navigator", { platform: "Win32", clipboard: { writeText } });
    await card.render({ nowMs, observations: cliSignIn });
    expect(card.markup()).toContain("in PowerShell.");
    await act(async () => card.buttons()[7].onClick());
    expect(writeText).toHaveBeenCalledExactlyOnceWith('agy -p "/usage"');
    expect(card.markup()).toContain("Command copied.");
  });

  it.each(["throw", "reject"])("reports a fixed failure and unlocks after %s", async (mode) => {
    const card = mount();
    const privateText = [
      ["field", "value", "invalid"].join("."),
      ["field", ["value", "invalid"].join(".")].join("@"),
      ["volume:", "folder", "file"].join(String.fromCharCode(92)),
      [10, 20, 30, 40].join("."),
      String.fromCodePoint(0x202e),
    ].join(" ");
    const launch = () => {
      const error = new Error(privateText);
      if (mode === "throw") throw error;
      return Promise.reject(error);
    };
    const copy = vi.fn();
    await card.render({
      nowMs,
      observations: { claude: { status: privateText, checkedAt }, codex: signedOut },
      onRefreshStatus: launch,
      onCopyCommand: copy,
    });
    await act(async () => card.buttons()[0].onClick());
    const html = card.markup();
    expect(html).toContain(">Unknown<");
    expect(html).toContain("Could not complete the action. Try again.");
    expect(html).not.toMatch(/[\w.+-]+@[\w.-]+\.[a-z]{2,}|[\w.-]+\.(?:invalid)\b|\b(?:\d{1,3}\.){3}\d{1,3}\b|[a-z]+:\\(?:[^\\<]+\\)+|\p{Cf}/iu);
    await act(async () => card.buttons()[2].onClick());
    expect(copy).toHaveBeenCalledExactlyOnceWith("codex login");
  });

  it("ticks only in live mode and clears its timer when pinned or unmounted", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(nowMs);
    const card = mount();
    const props = { staleAfterMs: 0, observations: { claude: connected } };
    await card.render({ ...props, nowMs });
    expect(vi.getTimerCount()).toBe(0);
    await card.render(props);
    expect(card.markup()).toContain(">Connected<");
    expect(vi.getTimerCount()).toBe(1);
    await act(() => vi.advanceTimersByTime(1_000));
    expect(card.markup()).not.toContain(">Connected<");
    await card.render({ ...props, nowMs });
    expect(card.markup()).toContain(">Connected<");
    expect(vi.getTimerCount()).toBe(0);
    await card.render(props);
    await card.unmount();
    expect(vi.getTimerCount()).toBe(0);
  });
});
