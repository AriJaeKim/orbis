import { act, Children, isValidElement, type ReactElement, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ProviderConnectPanel, type ProviderConnectPanelProps } from "./index";

const checkedAt = "2026-12-07T00:00:00Z";
const nowMs = Date.parse(checkedAt);

let root: Root | undefined;

afterEach(async () => {
  await act(() => root?.unmount());
  root = undefined;
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

function collectElements(
  node: ReactNode,
  predicate: (el: ReactElement<Record<string, unknown>>) => boolean,
): Array<ReactElement<Record<string, unknown>>> {
  return Children.toArray(node).flatMap((child) => {
    if (!isValidElement(child)) return [];
    const el = child as ReactElement<Record<string, unknown>>;
    const matches = predicate(el) ? [el] : [];
    const children = el.props.children as ReactNode;
    return [...matches, ...collectElements(children, predicate)];
  });
}

function mountPanel() {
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
  function Probe(props: ProviderConnectPanelProps) {
    view = ProviderConnectPanel(props);
    return null;
  }
  return {
    render: (props: ProviderConnectPanelProps) => act(() => root!.render(<Probe {...props} />)),
    markup: () => renderToStaticMarkup(<>{view}</>),
    findAll: (predicate: (el: ReactElement<Record<string, unknown>>) => boolean) =>
      collectElements(view, predicate),
    unmount: () =>
      act(() => {
        root!.unmount();
        root = undefined;
      }),
  };
}

describe("ProviderConnectPanel", () => {
  it("defaults to Quick Connect with all 6 providers and fail-closed Unknown status pills", () => {
    const html = renderToStaticMarkup(<ProviderConnectPanel nowMs={nowMs} />);

    expect(html).toContain('role="tab"');
    expect(html).toContain('aria-selected="true"');
    expect(html).toContain("Quick Connect");
    expect(html).toContain("Advanced Granularity");
    expect(html).toContain('data-testid="provider-connect-quick-panel"');
    expect(html).not.toContain('data-testid="provider-connect-advanced-panel"');

    for (const label of ["Claude Code", "Codex", "Gemini", "Local Bonsai", "Ollama", "Custom BYOK"]) {
      expect(html).toContain(label);
    }
    expect(html).toContain(":8089");
    expect(html).toContain(":11434");
    expect(html).toContain("Opt-in");

    // Never fake green when unverified: every provider starts as Unknown
    expect(html.match(/data-status="unknown"/g)).toHaveLength(6);
    expect(html).not.toContain('data-status="connected"');
  });

  it("renders live status pills when verified and fails closed for stale or missing observations", () => {
    const html = renderToStaticMarkup(
      <ProviderConnectPanel
        nowMs={nowMs}
        observations={{
          claude: { status: "connected", checkedAt },
          codex: { status: "needs_sign_in", checkedAt },
          bonsai: { status: "offline", checkedAt },
          ollama: { status: "connected", checkedAt: "2026-12-06T23:50:00Z" },
        }}
      />,
    );

    expect(html).toContain(">Connected<");
    expect(html).toContain(">Sign-in required<");
    expect(html).toContain(">Offline<");
    // ollama is 10m stale (> 5m) + gemini + custom_byok unverified = 3 Unknown
    expect(html.match(/data-status="unknown"/g)).toHaveLength(3);
  });

  it("switches between Quick Connect and Advanced Granularity via click and keyboard arrows", async () => {
    const panel = mountPanel();
    const onTabChange = vi.fn();
    await panel.render({ nowMs, onTabChange });

    expect(panel.markup()).toContain('data-testid="provider-connect-quick-panel"');

    const advTab = panel.findAll((el) => el.type === "button" && el.props.role === "tab")[1];
    await act(async () => {
      (advTab.props.onClick as () => void)();
    });

    expect(onTabChange).toHaveBeenCalledWith("advanced");
    const advHtml = panel.markup();
    expect(advHtml).toContain('data-testid="provider-connect-advanced-panel"');
    expect(advHtml).not.toContain('data-testid="provider-connect-quick-panel"');
    expect(advHtml).toContain("CLI OAuth");
    expect(advHtml).toContain("API Key Env Var");
    expect(advHtml).toContain("Loopback / Gateway URL");
    expect(advHtml).toContain("Default Model");
    expect(advHtml).toContain("Reasoning Effort");
    expect(advHtml).toContain("Max Parallel Streams Cap");
    expect(advHtml).toContain("Pacing / Burn Override");
    expect(advHtml).toContain(">Low<");
    expect(advHtml).toContain(">Medium<");
    expect(advHtml).toContain(">High<");
    expect(advHtml).toContain(">XHigh<");
    expect(advHtml).toContain(">Auto<");
    expect(advHtml).toContain(">Burn<");
    expect(advHtml).toContain(">Hold<");

    // Keyboard ArrowLeft from Advanced returns to Quick Connect
    const tablist = panel.findAll((el) => el.props.role === "tablist")[0];
    await act(async () => {
      (tablist.props.onKeyDown as (e: { key: string; preventDefault: () => void }) => void)({
        key: "ArrowLeft",
        preventDefault: () => undefined,
      });
    });

    expect(onTabChange).toHaveBeenLastCalledWith("quick");
    expect(panel.markup()).toContain('data-testid="provider-connect-quick-panel"');
  });

  it("toggles provider ON/OFF enable switches and copies sign-in commands", async () => {
    const panel = mountPanel();
    const onCopyCommand = vi.fn();
    await panel.render({ nowMs, platform: "windows", onCopyCommand });

    // Gemini starts OFF (opt-in)
    const geminiSwitch = panel.findAll(
      (el) => el.type === "button" && el.props.role === "switch" && el.props["aria-label"] === "Enable Gemini",
    )[0];
    expect(geminiSwitch.props["aria-checked"]).toBe(false);

    await act(async () => {
      (geminiSwitch.props.onClick as () => void)();
    });

    const updatedGeminiSwitch = panel.findAll(
      (el) => el.type === "button" && el.props.role === "switch" && el.props["aria-label"] === "Enable Gemini",
    )[0];
    expect(updatedGeminiSwitch.props["aria-checked"]).toBe(true);

    // Copy Sign-In Command on Claude Code
    const copyBtns = panel.findAll(
      (el) => el.type === "button" && el.props.children === "Copy Sign-In Command",
    );
    await act(async () => {
      (copyBtns[0].props.onClick as () => void)();
    });
    expect(onCopyCommand).toHaveBeenCalledExactlyOnceWith("claude", "claude");
    expect(panel.markup()).toContain("Copied command for Claude Code.");
  });

  it("rejects raw sk- and Bearer tokens pasted into API Key Env Var field without storing them", async () => {
    const panel = mountPanel();
    await panel.render({ nowMs, initialTab: "advanced" });

    const envInputs = panel.findAll(
      (el) => el.type === "input" && el.props.placeholder === "CUSTOM_PROVIDER_API_KEY",
    );
    expect(envInputs).toHaveLength(1);

    const rawSk = "sk-proj-" + "secret1234567890";
    await act(async () => {
      (envInputs[0].props.onChange as (e: { target: { value: string } }) => void)({
        target: { value: rawSk },
      });
    });

    let html = panel.markup();
    expect(html).toContain("Raw secret rejected");
    expect(html).not.toContain(rawSk);

    const rawBearer = "Bearer " + "secret-jwt-token";
    const envInputsAfterSk = panel.findAll(
      (el) => el.type === "input" && el.props.placeholder === "CUSTOM_PROVIDER_API_KEY",
    );
    await act(async () => {
      (envInputsAfterSk[0].props.onChange as (e: { target: { value: string } }) => void)({
        target: { value: rawBearer },
      });
    });

    html = panel.markup();
    expect(html).toContain("Raw secret rejected");
    expect(html).not.toContain(rawBearer);

    // Entering a valid uppercase env var name clears the rejection alert and stores the name
    const envInputsAfterBearer = panel.findAll(
      (el) => el.type === "input" && el.props.placeholder === "CUSTOM_PROVIDER_API_KEY",
    );
    await act(async () => {
      (envInputsAfterBearer[0].props.onChange as (e: { target: { value: string } }) => void)({
        target: { value: "OPENROUTER_API_KEY" },
      });
    });

    html = panel.markup();
    expect(html).not.toContain("Raw secret rejected");
    expect(html).toContain("OPENROUTER_API_KEY");
  });

  it("scopes a rejection to the field that raised it (baseUrl rejection leaves env var field valid)", async () => {
    const panel = mountPanel();
    await panel.render({ nowMs, initialTab: "advanced" });
    const byIdSuffix = (suffix: string) =>
      panel.findAll(
        (el) => el.type === "input" && typeof el.props.id === "string" && el.props.id.endsWith(suffix) &&
          el.props.placeholder !== undefined && String(el.props.id).includes("custom_byok"),
      );

    const urlInputs = byIdSuffix("-url");
    expect(urlInputs).toHaveLength(1);
    await act(async () => {
      (urlInputs[0].props.onChange as (e: { target: { value: string } }) => void)({
        target: { value: "https://user:" + "hunter2@gateway.example.com/v1" },
      });
    });

    expect(byIdSuffix("-url")[0].props["aria-invalid"]).toBe(true);
    expect(byIdSuffix("-env")[0].props["aria-invalid"]).toBe(false);
    expect(panel.markup()).not.toContain("hunter2");

    const envInputs = byIdSuffix("-env");
    await act(async () => {
      (envInputs[0].props.onChange as (e: { target: { value: string } }) => void)({
        target: { value: "ABCDEF0123456789ABCDEF0123456789" },
      });
    });
    expect(byIdSuffix("-env")[0].props["aria-invalid"]).toBe(true);
    expect(byIdSuffix("-url")[0].props["aria-invalid"]).toBe(false);
  });

  it("fails closed to Unknown when Test Connection has no host verifier or host returns invalid/rejected result", async () => {
    const panel = mountPanel();
    await panel.render({ nowMs });

    const testBtnsNoHost = panel.findAll(
      (el) => el.type === "button" && el.props.children === "Test Connection",
    );
    await act(async () => {
      (testBtnsNoHost[0].props.onClick as () => void)();
    });

    expect(panel.markup()).toContain("host verifier unavailable; status remains Unknown.");
    expect(panel.markup()).not.toContain('data-status="connected"');

    // Now provide a host test callback that returns connected for Bonsai and rejects for Ollama
    const onTestConnection = vi.fn(async (id: string) => {
      if (id === "bonsai") return { status: "connected", checkedAt };
      throw new Error("socket closed");
    });

    await panel.render({ nowMs, onTestConnection });
    const testBtnsWithHost = panel.findAll(
      (el) => el.type === "button" && el.props.children === "Test Connection",
    );

    // Index 3 is Local Bonsai, index 4 is Ollama
    await act(async () => {
      (testBtnsWithHost[3].props.onClick as () => void)();
    });
    expect(panel.markup()).toContain("Local Bonsai: Connected.");
    expect(panel.markup()).toContain('data-status="connected"');

    await act(async () => {
      (panel.findAll((el) => el.type === "button" && el.props.children === "Test Connection")[4].props.onClick as () => void)();
    });
    expect(panel.markup()).toContain("Ollama: connection test failed; status remains Unknown.");
  });

  it("lets a newer fresh observation override an older failed test result", async () => {
    const panel = mountPanel();
    const onTestConnection = vi.fn(async () => {
      throw new Error("socket closed");
    });
    await panel.render({ nowMs, onTestConnection });
    await act(async () => {
      (panel.findAll((el) => el.type === "button" && el.props.children === "Test Connection")[4].props.onClick as () => void)();
    });
    expect(panel.markup()).toContain("Ollama: connection test failed; status remains Unknown.");
    expect(panel.markup()).not.toContain('data-status="connected"');

    const freshAt = new Date(nowMs + 1_000).toISOString();
    await panel.render({
      nowMs: nowMs + 1_000,
      onTestConnection,
      observations: { ollama: { status: "connected", checkedAt: freshAt } },
    });
    expect(panel.markup()).toContain('data-status="connected"');
  });

  it("expires live observations automatically and clears its timer on unmount", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(nowMs);
    const panel = mountPanel();
    await panel.render({
      staleAfterMs: 0,
      observations: { claude: { status: "connected", checkedAt } },
    });

    expect(panel.markup()).toContain('data-status="connected"');
    expect(vi.getTimerCount()).toBe(1);

    await act(() => vi.advanceTimersByTime(1_000));
    expect(panel.markup()).not.toContain('data-status="connected"');
    expect(panel.markup().match(/data-status="unknown"/g)).toHaveLength(6);

    await panel.unmount();
    expect(vi.getTimerCount()).toBe(0);
  });
});
