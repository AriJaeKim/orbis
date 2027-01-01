// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { readCss } from "../__tests__/readCss";
import { CollapsibleCard } from "../CollapsibleCard";
import { DaemonRecoveryCard } from "./DaemonRecoveryCard";
import {
  ActionableErrorBanner,
  HonestEmptyState,
  SkeletonRowList,
} from "./StateViews";
import { HomeCockpit } from "./home/HomeCockpit";
import { EMPTY_HOME_SIGNALS } from "./home/homeCockpitModel";

afterEach(() => {
  cleanup();
});

describe("StateViews", () => {
  it("gives card icons and recovery actions 42px touch targets without enlarging mouse icons", async () => {
    const style = document.createElement("style");
    style.textContent = await readCss("styles.css");
    document.head.append(style);
    try {
      render(<>
        <CollapsibleCard id="fleet-threads" title="Network activity" minimized={false} onToggleMinimize={vi.fn()}>
          Loading live threads...
        </CollapsibleCard>
        <DaemonRecoveryCard onStarted={vi.fn()} />
        <ActionableErrorBanner message="Unavailable" onRetry={vi.fn()} />
      </>);
      const icon = screen.getByRole("button", { name: "Minimize Network activity" });
      expect(getComputedStyle(icon).width).toBe("26px");
      // jsdom doesn't evaluate pointer media queries. Apply matching rules to the real controls.
      style.textContent = Array.from(style.sheet!.cssRules, rule =>
        rule instanceof CSSMediaRule && rule.conditionText === "(pointer: coarse)"
          ? Array.from(rule.cssRules, match => match.cssText).join("\n")
          : rule.cssText,
      ).join("\n");
      for (const button of screen.getAllByRole("button")) {
        const computed = getComputedStyle(button);
        expect(parseFloat(computed.minWidth)).toBeGreaterThanOrEqual(42);
        expect(parseFloat(computed.minHeight)).toBeGreaterThanOrEqual(42);
      }
    } finally {
      style.remove();
    }
  });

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

describe("SkeletonRowList in the home cockpit", () => {
  const home = (live: boolean, signals: typeof EMPTY_HOME_SIGNALS | null) => (
    <HomeCockpit snapshot={null} providers={null} nowMs={0} live={live} signals={signals} />
  );

  it("shows skeleton rows only while the first live signals are loading", () => {
    const view = render(home(true, null));
    expect(screen.getAllByTestId("fw-skeleton-row").length).toBe(3);
    view.rerender(home(true, EMPTY_HOME_SIGNALS));
    expect(screen.queryByTestId("fw-skeleton-row")).toBeNull();
    view.rerender(home(false, null));
    expect(screen.queryByTestId("fw-skeleton-row")).toBeNull();
  });
});
