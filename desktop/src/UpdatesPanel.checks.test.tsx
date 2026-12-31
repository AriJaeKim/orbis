// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { UpdatesPanel } from "./UpdatesPanel";
import { demoUpdateCheck, refusedCheck, updatesApi, type UpdateCheck } from "./updatesApi";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

it.each(["file", "channel", "airgap"])("discards a verified result after editing the %s setting", async (field) => {
  let finish!: (result: UpdateCheck) => void;
  const check = vi.spyOn(updatesApi, "check").mockReturnValueOnce(new Promise(resolve => { finish = resolve; }));
  render(<UpdatesPanel embedded />);
  const file = screen.getByRole("textbox", { name: /Manifest file/ });
  fireEvent.change(file, { target: { value: "/first.json" } });
  const button = screen.getByRole<HTMLButtonElement>("button", { name: "Check Update" });
  fireEvent.click(button);
  expect(check).toHaveBeenCalledWith("/first.json", "stable", true);
  if (field === "file") fireEvent.change(file, { target: { value: "/second.json" } });
  if (field === "channel") fireEvent.change(screen.getByLabelText("Release channel"), { target: { value: "beta" } });
  if (field === "airgap") fireEvent.click(screen.getByLabelText("Airgap mode"));
  await act(async () => finish(demoUpdateCheck("stable", true)));
  expect(screen.queryByTestId("update-result")).toBeNull();
  expect(button.disabled).toBe(false);
});

it("keeps a newer check busy when an earlier reply arrives", async () => {
  let first!: (result: UpdateCheck) => void;
  let second!: (result: UpdateCheck) => void;
  vi.spyOn(updatesApi, "check")
    .mockReturnValueOnce(new Promise(resolve => { first = resolve; }))
    .mockReturnValueOnce(new Promise(resolve => { second = resolve; }));
  render(<UpdatesPanel embedded />);
  const file = screen.getByRole("textbox", { name: /Manifest file/ });
  const button = screen.getByRole<HTMLButtonElement>("button", { name: "Check Update" });
  fireEvent.change(file, { target: { value: "/first.json" } });
  fireEvent.click(button);
  fireEvent.change(file, { target: { value: "/second.json" } });
  fireEvent.click(button);
  await act(async () => first(demoUpdateCheck("stable", true)));
  expect(button.disabled).toBe(true);
  expect(screen.queryByText("Signature verified")).toBeNull();
  await act(async () => second(refusedCheck("signature_invalid", "stable", true)));
  expect(screen.getByText("Not verified")).toBeTruthy();
  expect(button.disabled).toBe(false);
});
