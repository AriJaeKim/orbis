import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import {
  filterScheduledTasks,
  readScheduledTasks,
  readScheduledTasksSnapshot,
  type ScheduledTask,
} from "./scheduledTasksModel";
import { ScheduledTasksPanel } from "./ScheduledTasksPanel";

const daily: ScheduledTask = {
  id: "daily",
  title: "Daily report",
  enabled: true,
  scheduleSummary: "Every day at 09:00",
  nextRun: Date.UTC(2026, 11, 8, 9),
  lastRun: null,
  status: "never",
  runCount: 0,
};
const paused: ScheduledTask = {
  ...daily, id: "weekly", title: "Weekly report", enabled: false,
  status: "failed", runCount: 2, nextRun: null, lastRun: Date.UTC(2026, 11, 7, 9),
};

function render(tasks: readonly ScheduledTask[] | null) {
  return renderToStaticMarkup(<ScheduledTasksPanel tasks={tasks} onEnabledChange={() => {}} />);
}

describe("Scheduled Tasks", () => {
  it("renders task details, both toggle states, and the filter controls", () => {
    const html = render([daily, paused]);
    for (const label of [
      "Scheduled Tasks", "Daily report", "Weekly report", "Every day at 09:00",
      "Schedule", "Next run", "Last run", "Run count", "All", "Enabled", "Paused", "Failed",
    ]) expect(html).toContain(label);
    expect(html).toContain('aria-label="Enabled for Daily report" checked=""');
    expect(html).toContain('aria-label="Enabled for Weekly report"/>');
    expect(html).toContain('aria-pressed="true">All');
    expect(html).toContain('dateTime="2026-12-08T09:00:00.000Z"');
    expect(html).toContain('dateTime="2026-12-07T09:00:00.000Z"');
    expect(html).toContain("<dd>0</dd>");
    expect(html).toContain("<dd>2</dd>");
  });

  it.each(["succeeded", "failed", "running", "never"] as const)("renders the %s badge", (status) => {
    expect(render([{ ...daily, status }])).toContain(`data-status="${status}"`);
  });

  it("filters enabled, paused, and failed independently", () => {
    const enabledFailure = { ...daily, id: "enabled-failure", status: "failed" as const };
    const tasks = [daily, paused, enabledFailure];
    expect(filterScheduledTasks(tasks, "All")).toEqual(tasks);
    expect(filterScheduledTasks(tasks, "Enabled")).toEqual([daily, enabledFailure]);
    expect(filterScheduledTasks(tasks, "Paused")).toEqual([paused]);
    expect(filterScheduledTasks(tasks, "Failed")).toEqual([paused, enabledFailure]);
  });

  it("distinguishes unavailable data, empty data, and an unavailable count", () => {
    expect(render(null)).toContain("Scheduled tasks are unavailable.");
    expect(render(null)).not.toContain("Run count");
    expect(render([])).toContain("No scheduled tasks.");
    const html = render([{ ...daily, runCount: null }]);
    expect(html).toContain("<dd>Unavailable</dd>");
    expect(html).not.toContain("<dd>0</dd>");
  });

  it.each<unknown[]>([
    [{ ...daily, status: "constructor" }],
    [{ ...daily, enabled: "true" }],
    [{ ...daily, runCount: -1 }],
    [{ ...daily, nextRun: Number.NaN }],
    [daily, daily],
  ])("omits malformed or duplicate rows individually", (...rows) => {
    expect(readScheduledTasksSnapshot(rows)).toEqual({ tasks: [], omittedCount: rows.length });
    expect(readScheduledTasks(rows)).toEqual([]);
  });

  it.each<unknown>([null, undefined, {}, "not-an-array", 42])(
    "preserves unavailable state for non-array response %p",
    (input) => {
      expect(readScheduledTasksSnapshot(input)).toBeNull();
      expect(readScheduledTasks(input)).toBeNull();
      const html = render(input as readonly ScheduledTask[] | null);
      expect(html).toContain("Scheduled tasks are unavailable.");
      expect(html).not.toContain("scheduled-tasks__notice");
      expect(html).not.toContain("scheduled-tasks__filters");
    },
  );

  it("preserves empty state without omission notice for a valid empty array", () => {
    expect(readScheduledTasksSnapshot([])).toEqual({ tasks: [], omittedCount: 0 });
    const html = render([]);
    expect(html).toContain("No scheduled tasks.");
    expect(html).not.toContain("scheduled-tasks__notice");
  });

  it("keeps 96 valid tasks and renders 1 notice for 4 omissions in a 100-row fixture", () => {
    const validRows = Array.from({ length: 96 }, (_, index) => ({
      ...daily,
      id: `task-${index + 1}`,
      title: `Task ${index + 1}`,
    }));
    const fixture: unknown[] = [
      ...validRows,
      { ...daily, id: "malformed-1", status: "bogus" },
      { ...daily, id: "malformed-2", runCount: -5 },
      { ...daily, id: "dup-id", title: "Duplicate A" },
      { ...daily, id: "dup-id", title: "Duplicate B" },
    ];
    expect(fixture).toHaveLength(100);

    const parsed = readScheduledTasksSnapshot(fixture);
    expect(parsed).not.toBeNull();
    expect(parsed?.tasks).toHaveLength(96);
    expect(parsed?.omittedCount).toBe(4);

    const html = render(fixture as readonly ScheduledTask[]);
    expect(html.match(/class="scheduled-tasks__task"/g)).toHaveLength(96);
    expect(html.match(/class="scheduled-tasks__notice"/g)).toHaveLength(1);
    expect(html).toContain("4 records omitted");
    expect(html).toContain("Refresh");
    expect(html).not.toContain("Duplicate A");
    expect(html).not.toContain("Duplicate B");
  });

  it("omits both rows when a valid row and a malformed row share an ID", () => {
    const fixture: unknown[] = [
      daily,
      { ...paused, id: "colliding-id", title: "Valid Colliding Task" },
      { ...daily, id: "colliding-id", title: "Malformed Colliding Task", enabled: "yes" },
    ];
    const parsed = readScheduledTasksSnapshot(fixture);
    expect(parsed).toEqual({ tasks: [daily], omittedCount: 2 });

    const html = render(fixture as readonly ScheduledTask[]);
    expect(html).toContain("Daily report");
    expect(html).not.toContain("Valid Colliding Task");
    expect(html).not.toContain("Malformed Colliding Task");
    expect(html).toContain("2 records omitted");
    expect(html).toContain("Refresh");
  });

  it("projects only display fields and escapes title markup", () => {
    const source = {
      ...daily, title: "<img onerror=alert(1)>", prompt: "private-instructions",
      token: "private-token-value", secret: "private-credential",
    };
    expect(readScheduledTasks([source])).toEqual([{ ...daily, title: source.title }]);
    const html = render([source]);
    expect(html).toContain("&lt;img");
    expect(html).not.toContain("<img");
    expect(html).not.toContain("private-");
  });
});
