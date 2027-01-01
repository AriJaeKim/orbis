// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { CompanionWidget } from "./CompanionWidget";
import { DEFAULT_COMPANION_CONFIG, type CompanionConfig } from "./companionState";

function makeEnabledConfig(overrides: Partial<CompanionConfig> = {}): CompanionConfig {
  return {
    ...DEFAULT_COMPANION_CONFIG,
    enabled: true,
    name: "Sakura",
    provider: "claude",
    personaPrompt: "Concise telemetry co-pilot for CORE verification.",
    ...overrides,
  };
}

function createDeferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

afterEach(() => {
  cleanup();
});

describe("CompanionWidget — Preview vs Provider Reply Status", () => {
  it("shows explicit Offline preview indicator before send when no provider callback is connected (0 provider calls)", async () => {
    const config = makeEnabledConfig({ provider: "bonsai-local" });
    render(<CompanionWidget config={config} telemetry={{ gateStatus: "pass" }} />);

    // Before send: explicit Offline preview indicator + provider + persona visible
    expect(screen.getByTestId("companion-mode-pill").textContent).toBe("Offline preview");
    const deliveryStatus = screen.getByRole("status", { name: "Companion delivery status" });
    expect(deliveryStatus.getAttribute("aria-live")).toBe("polite");
    expect(deliveryStatus.textContent).toContain("Offline preview");
    expect(screen.getByTestId("companion-composer-provider").textContent).toContain("Bonsai (Local)");
    expect(screen.getByTestId("companion-composer-persona").textContent).toContain(config.personaPrompt);

    // Send in offline preview mode
    const input = screen.getByLabelText("Message Sakura") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "Check gate status" } });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));

    await waitFor(() => {
      expect(screen.getByTestId("companion-chat-log").textContent).toContain("offline preview");
    });

    expect(screen.getByTestId("companion-msg-source").textContent).toBe("Offline preview");
    expect(deliveryStatus.textContent).toContain("Offline preview");
    expect(input.value).toBe("");
  });

  it("retains exact draft, emits zero fake assistant replies, and exposes accessible status when provider callback rejects", async () => {
    const config = makeEnabledConfig();
    const deferred = createDeferred<string>();
    const onSendMessage = vi.fn(() => deferred.promise);
    const exactDraft = "  Check CORE gate status  ";

    render(<CompanionWidget config={config} telemetry={{ gateStatus: "running" }} onSendMessage={onSendMessage} />);

    expect(screen.getByTestId("companion-mode-pill").textContent).toBe("Provider reply");

    const input = screen.getByLabelText("Message Sakura") as HTMLInputElement;
    fireEvent.change(input, { target: { value: exactDraft } });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));

    // While pending: draft MUST NOT be cleared before callback resolves
    expect(onSendMessage).toHaveBeenCalledTimes(1);
    expect(onSendMessage).toHaveBeenCalledWith("Check CORE gate status", config.personaPrompt, "claude");
    expect(input.value).toBe(exactDraft);
    const deliveryStatus = screen.getByRole("status", { name: "Companion delivery status" });
    expect(deliveryStatus.getAttribute("aria-live")).toBe("polite");
    expect(deliveryStatus.textContent).toContain("Sending to Claude");

    // Reject provider callback
    deferred.reject(new Error("Gateway timeout"));

    await waitFor(() => {
      expect(deliveryStatus.textContent).toContain("Gateway timeout");
    });

    // Exact draft retained for retry, 0 assistant replies emitted, provider + persona remain visible
    expect(input.value).toBe(exactDraft);
    expect(screen.queryAllByTestId("companion-msg-source")).toHaveLength(0);
    expect(screen.getByTestId("companion-chat-log").textContent).not.toContain("offline preview");
    expect(screen.getByTestId("companion-composer-provider").textContent).toContain("Claude");
    expect(screen.getByTestId("companion-composer-persona").textContent).toContain(config.personaPrompt);
    expect((screen.getByRole("button", { name: "Send" }) as HTMLButtonElement).disabled).toBe(false);

    // Explicit retry succeeds
    onSendMessage.mockResolvedValueOnce("CORE gate is running normally.");
    fireEvent.click(screen.getByRole("button", { name: "Send" }));

    await waitFor(() => {
      expect(screen.getByTestId("companion-chat-log").textContent).toContain("CORE gate is running normally.");
    });
    expect(onSendMessage).toHaveBeenCalledTimes(2);
    expect(input.value).toBe("");
    expect(screen.getByTestId("companion-msg-source").textContent).toBe("Provider reply");
    expect(deliveryStatus.textContent).toContain("Provider reply delivered by Claude");
  });

  it("retains exact draft, emits zero assistant replies, and exposes accessible status on empty or whitespace-only provider result", async () => {
    const config = makeEnabledConfig({ provider: "gemini" });
    const onSendMessage = vi.fn(async () => "   \n\t  ");
    const exactDraft = "  Summarize pacing state  ";

    render(<CompanionWidget config={config} telemetry={{ gateStatus: "pass" }} onSendMessage={onSendMessage} />);

    const input = screen.getByLabelText("Message Sakura") as HTMLInputElement;
    fireEvent.change(input, { target: { value: exactDraft } });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));

    const deliveryStatus = screen.getByRole("status", { name: "Companion delivery status" });
    await waitFor(() => {
      expect(deliveryStatus.textContent).toContain("empty reply");
    });

    expect(onSendMessage).toHaveBeenCalledTimes(1);
    expect(deliveryStatus.getAttribute("aria-live")).toBe("polite");
    expect(input.value).toBe(exactDraft);
    expect(screen.queryAllByTestId("companion-msg-source")).toHaveLength(0);
    expect(screen.getByTestId("companion-chat-log").textContent).not.toContain("offline preview");
    expect(screen.getByTestId("companion-composer-provider").textContent).toContain("Gemini");
    expect(screen.getByTestId("companion-composer-persona").textContent).toContain(config.personaPrompt);
  });

  it("calls provider once, appends 1 provider reply, clears draft, and updates delivery status on success", async () => {
    const config = makeEnabledConfig({ provider: "codex" });
    const deferred = createDeferred<string>();
    const onSendMessage = vi.fn(() => deferred.promise);

    render(<CompanionWidget config={config} telemetry={{ gateStatus: "pass" }} onSendMessage={onSendMessage} />);

    const input = screen.getByLabelText("Message Sakura") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "Are all gates green?" } });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));

    // Draft remains visible while awaiting callback
    expect(input.value).toBe("Are all gates green?");
    expect(onSendMessage).toHaveBeenCalledTimes(1);
    expect(onSendMessage).toHaveBeenCalledWith("Are all gates green?", config.personaPrompt, "codex");

    deferred.resolve("All CORE gates passed with zero errors.");

    const deliveryStatus = screen.getByRole("status", { name: "Companion delivery status" });
    await waitFor(() => {
      expect(screen.getByTestId("companion-chat-log").textContent).toContain("All CORE gates passed with zero errors.");
    });

    expect(input.value).toBe("");
    const sourceBadges = screen.getAllByTestId("companion-msg-source");
    expect(sourceBadges).toHaveLength(1);
    expect(sourceBadges[0]?.textContent).toBe("Provider reply");
    expect(deliveryStatus.textContent).toContain("Provider reply delivered by Codex");
  });
});
