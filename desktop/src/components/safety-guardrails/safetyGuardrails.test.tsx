// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { toggles } from "../../panelWorkbench/panelFeeds";
import { SafetyGuardrailsCard } from "./SafetyGuardrailsCard";
import { GUARDRAILS, loadGuardrails, saveGuardrail } from "./safetyGuardrails";

vi.mock("../../panelWorkbench/panelFeeds", () => ({ toggles: vi.fn() }));

const allOn = Object.fromEntries(GUARDRAILS.map(({ key }) => [key, true]));
const reply = (patch: object = {}) => ({ safety_guardrails: { ...allOn, ...patch } });

afterEach(() => { cleanup(); vi.mocked(toggles).mockReset(); });

describe("safety guardrail feed", () => {
  it("leaves unreported switches unknown and rejects a daemon without the group", async () => {
    vi.mocked(toggles).mockResolvedValueOnce({ safety_guardrails: { claude_ml_context_isolation: false } });
    const values = await loadGuardrails();
    expect(values.claude_ml_context_isolation).toBe(false);
    expect(values.signed_junit_merge_receipts).toBeNull();
    vi.mocked(toggles).mockResolvedValueOnce({});
    await expect(loadGuardrails()).rejects.toThrow("does not report safety guardrails");
  });

  it("patches one switch and rejects an unconfirmed write", async () => {
    vi.mocked(toggles).mockResolvedValue(reply());
    await expect(saveGuardrail("claude_ml_context_isolation", false)).rejects.toThrow("did not confirm");
    expect(toggles).toHaveBeenCalledWith({ safety_guardrails: { claude_ml_context_isolation: false } });
  });
});

describe("SafetyGuardrailsCard", () => {
  it("shows the five switches and saves a change", async () => {
    vi.mocked(toggles).mockImplementation(async (patch) =>
      reply(patch ? { claude_ml_context_isolation: false } : {}));
    render(<SafetyGuardrailsCard />);
    const control = await screen.findByRole<HTMLInputElement>("switch", { name: "Claude ML-context isolation" });
    expect(screen.getAllByRole("switch")).toHaveLength(5);
    expect(control.checked).toBe(true);
    fireEvent.click(control);
    await waitFor(() => expect(control.checked).toBe(false));
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("keeps the saved value and reports a failed write", async () => {
    vi.mocked(toggles).mockImplementation(async (patch) => {
      if (patch) throw new Error("offline");
      return reply();
    });
    render(<SafetyGuardrailsCard />);
    const control = await screen.findByRole<HTMLInputElement>("switch", { name: "Claude ML-context isolation" });
    fireEvent.click(control);
    expect((await screen.findByRole("alert")).textContent).toContain("Could not confirm");
    expect(control.checked).toBe(true);
  });
});
