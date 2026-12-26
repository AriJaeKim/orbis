// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { ApprovalInboxPanel } from "./ApprovalInboxPanel";
import { createDecisionController, createDecisionStore, resetApprovalDecisionStoreForTests } from "./approvalInboxModel";

const requests = ["First", "Second"].map(title => ({
  id: title, revision: "rev-1", category: "policy_change", risk: "medium", title,
}));
const button = (name: string) => screen.getByRole<HTMLButtonElement>("button", { name });

afterEach(() => {
  cleanup();
  resetApprovalDecisionStoreForTests();
});

it("locks both decisions immediately for just the cancelling request and keeps them locked on success", async () => {
  let finish!: () => void;
  const pending = new Promise<void>(resolve => { finish = resolve; });
  const onDecision = vi.fn();
  const onCancel = vi.fn(() => {
    // Re-enter before React has committed the disabled buttons.
    button("Approve: First").click();
    return pending;
  });
  render(<ApprovalInboxPanel requests={requests} onDecision={onDecision} onCancel={onCancel} />);
  fireEvent.click(button("Cancel request: First"));
  expect(onDecision).not.toHaveBeenCalled();
  expect(button("Approve: First").disabled).toBe(true);
  expect(button("Reject: First").disabled).toBe(true);
  expect(button("Approve: Second").disabled).toBe(false);
  await act(async () => finish());
  expect(button("Cancel request: First").textContent).toBe("Cancelled");
  for (const action of ["Approve", "Reject"]) {
    const control = button(`${action}: First`);
    expect(control.disabled).toBe(true);
    fireEvent.click(control);
  }
  expect(onDecision).not.toHaveBeenCalled();
});

it.each(["confirmed", "failed"])("shares a pending cancellation across remounts and publishes the %s outcome", async (outcome) => {
  let finish!: () => void;
  const pending = new Promise<void>(resolve => { finish = resolve; });
  const onCancel = vi.fn(async () => {
    await pending;
    if (outcome === "failed") throw new Error("offline");
  });
  const onDecision = vi.fn();
  const mount = () => render(<ApprovalInboxPanel requests={requests} onDecision={onDecision} onCancel={onCancel} />);
  const first = mount();
  fireEvent.click(button("Cancel request: First"));
  first.unmount();
  const second = mount();
  for (const action of ["Cancel request", "Approve", "Reject"]) {
    const control = button(`${action}: First`);
    expect(control.disabled).toBe(true);
    fireEvent.click(control);
  }
  expect(onCancel).toHaveBeenCalledOnce();
  expect(onDecision).not.toHaveBeenCalled();
  expect(button("Approve: Second").disabled).toBe(false);
  await act(async () => finish());
  expect(button("Cancel request: First").textContent).toBe(outcome === "confirmed" ? "Cancelled" : "Cancel failed. Retry");
  second.unmount();
  mount();
  for (const action of ["Cancel request", "Approve", "Reject"]) {
    expect(button(`${action}: First`).disabled).toBe(outcome === "confirmed");
  }
  if (outcome === "failed") {
    await act(async () => button("Approve: First").click());
    expect(onDecision).toHaveBeenCalledOnce();
  }
});

it("releases the decision lock on cancellation failure", async () => {
  const onDecision = vi.fn();
  render(<ApprovalInboxPanel requests={requests} onDecision={onDecision} onCancel={vi.fn().mockRejectedValue(new Error())} />);
  fireEvent.click(button("Cancel request: First"));
  await screen.findByText("Cancel failed. Retry");
  expect(button("Approve: First").disabled).toBe(false);
  expect(button("Reject: First").disabled).toBe(false);
  await act(async () => button("Reject: First").click());
  expect(onDecision).toHaveBeenCalledWith("First", "reject", expect.objectContaining({ revision: "rev-1" }));
});

it("blocks stale submissions in a replacement controller even when the view is bypassed", async () => {
  const store = createDecisionStore();
  const onDecision = vi.fn();
  const first = createDecisionController({ store, onDecision });
  let finish!: () => void;
  const pending = first.cancel("First", () => new Promise<void>(resolve => { finish = resolve; }));
  first.dispose();
  const next = createDecisionController({ store, onDecision });
  expect(await next.submit("First", "approve", "rev-1")).toBe("ignored");
  finish();
  await pending;
  expect(await next.submit("First", "reject", "rev-1")).toBe("ignored");
  expect(onDecision).not.toHaveBeenCalled();
  next.dispose();
});

it("blocks a re-entrant cancel while the decision is being submitted", async () => {
  const onCancel = vi.fn().mockResolvedValue(undefined);
  const onDecision = vi.fn(() => button("Cancel request: First").click());
  render(<ApprovalInboxPanel requests={requests} onDecision={onDecision} onCancel={onCancel} />);
  await act(async () => button("Approve: First").click());
  expect(onDecision).toHaveBeenCalledOnce();
  expect(onCancel).not.toHaveBeenCalled();
});
