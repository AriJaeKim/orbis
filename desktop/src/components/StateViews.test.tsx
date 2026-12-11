// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  ActionableErrorBanner,
  HonestEmptyState,
  SkeletonRowList,
} from "./StateViews";

afterEach(() => {
  cleanup();
});

describe("StateViews", () => {
  it("renders exact skeleton row count matching .fw-hairline-row geometry", () => {
    render(<SkeletonRowList rows={7} ariaLabel="Loading worktrees" />);

    const status = screen.getByRole("status", { name: "Loading worktrees" });
    expect(status.getAttribute("aria-busy")).toBe("true");

    const rows = screen.getAllByTestId("fw-skeleton-row");
    expect(rows).toHaveLength(7);
    for (const row of rows) {
      expect(row.classList.contains("fw-hairline-row")).toBe(true);
    }
  });

  it("triggers onRetry, onCheckDaemon, and onViewLogs callbacks on ActionableErrorBanner", () => {
    const onRetry = vi.fn();
    const onCheckDaemon = vi.fn();
    const onViewLogs = vi.fn();

    render(
      <ActionableErrorBanner
        title="Daemon unreachable"
        message="Failed to reach fw-daemon on 127.0.0.1:7878."
        onRetry={onRetry}
        onCheckDaemon={onCheckDaemon}
        onViewLogs={onViewLogs}
      />,
    );

    const alert = screen.getByRole("alert");
    expect(alert.textContent).toContain("Daemon unreachable");
    expect(alert.textContent).toContain("Failed to reach fw-daemon on 127.0.0.1:7878.");

    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    fireEvent.click(screen.getByRole("button", { name: "Check Daemon" }));
    fireEvent.click(screen.getByRole("button", { name: "View Logs" }));

    expect(onRetry).toHaveBeenCalledTimes(1);
    expect(onCheckDaemon).toHaveBeenCalledTimes(1);
    expect(onViewLogs).toHaveBeenCalledTimes(1);
  });

  it("never renders raw JSON blobs in ActionableErrorBanner", () => {
    const { rerender } = render(
      <ActionableErrorBanner message='{"code":503,"error":"SQLite index locked"}' />,
    );
    expect(screen.getByRole("alert").textContent).toContain("SQLite index locked");
    expect(screen.getByRole("alert").textContent).not.toContain('{"code"');

    rerender(<ActionableErrorBanner message='[{"trace":"stack","id":42}]' />);
    expect(screen.getByRole("alert").textContent).toContain(
      "Request failed with an unexpected response. Inspect daemon logs for details.",
    );
    expect(screen.getByRole("alert").textContent).not.toContain('"trace"');
  });

  it("renders concise operational copy in HonestEmptyState with zero emojis", () => {
    const onAction = vi.fn();
    render(
      <HonestEmptyState
        title="No active worktrees"
        detail="0 worktrees in /workspace/worktrees"
        actionLabel="Refresh"
        onAction={onAction}
      />,
    );

    const empty = screen.getByRole("status");
    expect(empty.textContent).toContain("No active worktrees");
    expect(empty.textContent).toContain("0 worktrees in /workspace/worktrees");
    expect(/[\u{1F300}-\u{1FAFF}]/u.test(empty.textContent ?? "")).toBe(false);

    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    expect(onAction).toHaveBeenCalledTimes(1);
  });
});
