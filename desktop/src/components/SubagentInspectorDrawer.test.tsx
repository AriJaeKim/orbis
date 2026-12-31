// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  redactLogStream,
  SubagentInspectorDrawer,
  type SubagentNode,
} from "./SubagentInspectorDrawer";
import { OrchestratorPage } from "./orchestrator-page/OrchestratorPage";

const SAMPLE_TREE: SubagentNode = {
  id: "root-orchestrator",
  name: "Neon Orchestrator",
  role: "Coordinator",
  status: "working",
  model: "claude-opus-4-6",
  elapsedMs: 92_000,
  brief: "Coordinate Phase 2c/4a desktop GUI implementation.",
  diffStat: { files: 4, insertions: 210, deletions: 18 },
  logs: [
    "10:01:02Z dispatch child worker-1",
    "10:01:05Z auth Bearer secret-token-12345",
  ],
  summary: "Dispatched two child workers; awaiting verification.",
  children: [
    {
      id: "child-ui",
      name: "UI Builder",
      role: "Implementer",
      status: "completed",
      model: "gemini-4-hydrogen",
      elapsedMs: 45_000,
      brief: "Build SubagentInspectorDrawer and StateViews.",
      diffStat: "2 files, +140 / -0",
      logs: "10:01:10Z wrote SubagentInspectorDrawer.tsx\n10:01:45Z tsc passed",
      summary: "Implemented both components with zero chartjunk.",
      children: [
        {
          id: "grandchild-test",
          name: "Test Runner",
          status: "failed",
          model: "claude-sonnet-4-6",
          elapsedMs: 12_000,
          brief: "Run component unit tests.",
          logs: "10:01:50Z vitest assertion failed on missing mock",
          summary: "1 test failed before fix.",
        },
      ],
    },
    {
      id: "child-wait",
      name: "CORE Gate",
      status: "waiting",
      model: "local-rust",
      brief: "Waiting on PR review before CORE queue.",
    },
  ],
};

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.useRealTimers();
});

describe("Agents sheet", () => {
  it("pins active runs and shows status, live elapsed time, provider metadata, and a completed preview", async () => {
    const fsModule = "node:fs";
    const fs = await import(fsModule);
    const drawerStyles = fs.readFileSync("src/components/subagentInspectorDrawer.css", "utf8");
    vi.useFakeTimers();
    vi.setSystemTime(new Date("2026-12-10T10:05:01Z"));
    const active: SubagentNode = {
      id: "active", name: "Active run", status: "working", model: "gpt-6.2-astra",
      provider: "codex", effort: "high", startedAtMs: Date.parse("2026-12-10T10:00:00Z"), canStop: true,
      summary: "Still working",
    };
    const done: SubagentNode = {
      id: "done", name: "Finished run", status: "completed", model: "claude-sonnet-5-5",
      provider: "claude", effort: "medium", elapsedMs: 836_000,
      summary: "First line\nSecond line\nThird line\nRemaining result",
    };
    const root = { ...done, children: [active] };
    render(<SubagentInspectorDrawer open root={root} onClose={vi.fn()} onStop={vi.fn()} />);
    const [activeRow, completedRow] = within(screen.getByRole("list", { name: "Agent runs" })).getAllByRole("listitem");
    expect(activeRow.querySelector(".fw-subagent-status-dot--working")).not.toBeNull();
    expect(activeRow.textContent).toContain("Working");
    expect(activeRow.textContent).toContain("5m 1s");
    expect(activeRow.textContent).toContain("Codex · 6.2 Astra · High");
    expect(activeRow.textContent).not.toContain("Still working");
    expect(completedRow.querySelector(".fw-subagent-status-dot--completed")).not.toBeNull();
    expect(completedRow.textContent).toContain("13m 56s");
    expect(completedRow.textContent).toContain("Claude · Sonnet 5.5 · Medium");
    expect(completedRow.querySelector(".fw-agent-summary")?.textContent).toBe(done.summary);
    expect(drawerStyles).toMatch(/--agent-summary-lines:\s*3\b/);
    expect(drawerStyles).toMatch(/\.fw-agent-summary\s*\{[^}]*-webkit-line-clamp:\s*var\(--agent-summary-lines\)/);
    expect(drawerStyles).toMatch(/\.fw-agent-stop\s*\{[^}]*border-radius:\s*50%/);
    expect(within(completedRow).queryByRole("button", { name: /Stop/ })).toBeNull();
    act(() => { vi.advanceTimersByTime(1000); });
    expect(activeRow.textContent).toContain("5m 2s");
    expect(completedRow.textContent).toContain("13m 56s");
  });

  it("preserves row order within working and completed runs when pinning", () => {
    const completed = { ...SAMPLE_TREE, id: "done-1", name: "First completed", status: "completed" } as const;
    const working = { ...SAMPLE_TREE, id: "work-1", name: "First working", children: undefined };
    const root = {
      ...completed,
      children: [
        working,
        { ...completed, id: "done-2", name: "Second completed", children: undefined },
        { ...working, id: "work-2", name: "Second working" },
      ],
    };
    render(<SubagentInspectorDrawer open root={root} onClose={vi.fn()} />);
    const actions = within(screen.getByRole("list", { name: "Agent runs" }))
      .getAllByRole("button", { name: /^Inspect / });
    expect(actions.map((button) => button.getAttribute("aria-label"))).toEqual([
      "Inspect First working", "Inspect Second working",
      "Inspect First completed", "Inspect Second completed",
    ]);
  });

  it("retains failures by agent across selection and independent retries", async () => {
    vi.spyOn(window, "confirm").mockReturnValue(true);
    const worker = (id: string) => ({ ...SAMPLE_TREE, id, name: id, canStop: true, children: undefined });
    const onStop = vi.fn().mockRejectedValueOnce(Error()).mockRejectedValueOnce(Error()).mockResolvedValue(undefined);
    render(<SubagentInspectorDrawer open root={{ ...worker("first"), children: [worker("second")] }}
      onStop={onStop} onClose={vi.fn()} />);
    for (const name of ["first", "second"]) {
      await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Stop " + name })); });
    }
    expect(screen.getAllByRole("alert")).toHaveLength(2);
    fireEvent.click(screen.getByRole("button", { name: "Inspect first" }));
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Stop first" })); });
    expect(screen.getByRole("alert").textContent).toContain("second (second)");
    fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("submits a stop once before rerender and allows retry after rejection", async () => {
    vi.spyOn(window, "confirm").mockReturnValue(true);
    let rejectStop!: (error: Error) => void;
    const pending = new Promise<void>((_, reject) => { rejectStop = reject; });
    const onStop = vi.fn().mockReturnValueOnce(pending).mockResolvedValueOnce(undefined);
    render(<SubagentInspectorDrawer open root={{ ...SAMPLE_TREE, canStop: true }}
      onClose={vi.fn()} onStop={onStop} />);
    const stop = screen.getByRole<HTMLButtonElement>("button", { name: "Stop Neon Orchestrator" });
    act(() => {
      fireEvent.click(stop);
      fireEvent.click(stop);
    });
    expect(onStop).toHaveBeenCalledTimes(1);
    expect(stop.disabled).toBe(true);

    await act(async () => { rejectStop(new Error("Stop failed")); });
    expect(screen.getByRole("alert").textContent).toContain("Could not stop Neon Orchestrator");
    expect(stop.disabled).toBe(false);

    await act(async () => { fireEvent.click(stop); });
    expect(onStop).toHaveBeenCalledTimes(2);
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("confirms a stop without selecting its row, and opens full details from the row action", async () => {
    const onStop = vi.fn().mockResolvedValue(undefined);
    const onSelectNode = vi.fn();
    const confirm = vi.spyOn(window, "confirm").mockReturnValueOnce(false).mockReturnValueOnce(true);
    render(<SubagentInspectorDrawer open root={{ ...SAMPLE_TREE, canStop: true }}
      onClose={vi.fn()} onStop={onStop} onSelectNode={onSelectNode} />);
    const stop = screen.getByRole("button", { name: "Stop Neon Orchestrator" });
    expect(stop.classList.contains("fw-agent-stop")).toBe(true);
    expect(stop.querySelector("svg rect")).not.toBeNull();
    fireEvent.click(stop);
    expect(onStop).not.toHaveBeenCalled();
    fireEvent.click(stop);
    expect(confirm).toHaveBeenCalledTimes(2);
    expect(onStop).toHaveBeenCalledWith(SAMPLE_TREE.id);
    expect(onSelectNode).not.toHaveBeenCalled();
    await waitFor(() => expect((stop as HTMLButtonElement).disabled).toBe(false));
    fireEvent.click(screen.getByRole("button", { name: "Inspect UI Builder" }));
    expect(onSelectNode).toHaveBeenCalledWith("child-ui", SAMPLE_TREE.children?.[0]);
    expect(screen.getByLabelText("Redacted log stream").textContent).toContain("tsc passed");
    fireEvent.click(screen.getByRole("button", { name: "All agents" }));
    expect(screen.getByRole("list", { name: "Agent runs" })).toBeTruthy();
  });
});

describe("SubagentInspectorDrawer", () => {
  it("renders nothing when closed", () => {
    const { container } = render(
      <SubagentInspectorDrawer open={false} root={SAMPLE_TREE} onClose={vi.fn()} />,
    );
    expect(container.firstChild).toBeNull();
  });

  it("renders nested parent->child tree with status dots, model metadata, and tabular elapsed time", () => {
    render(<SubagentInspectorDrawer open root={SAMPLE_TREE} onClose={vi.fn()} />);

    fireEvent.click(screen.getByRole("button", { name: "Inspect Neon Orchestrator" }));
    const items = screen.getAllByRole("treeitem");
    expect(items).toHaveLength(4);
    expect(items[0].getAttribute("aria-selected")).toBe("true");
    expect(items[0].textContent).toContain("Neon Orchestrator");
    expect(items[0].textContent).toContain("claude-opus-4-6");
    expect(items[0].textContent).toContain("1m 32s");

    expect(items[1].textContent).toContain("UI Builder");
    expect(items[2].textContent).toContain("Test Runner");
    expect(items[3].textContent).toContain("CORE Gate");
    expect(items[3].textContent).toContain("—");

    const logs = screen.getByLabelText("Redacted log stream");
    expect(logs.tagName).toBe("PRE");
    expect(logs.textContent).toContain("dispatch child worker-1");
    expect(logs.textContent).toContain("Bearer [REDACTED]");
    expect(logs.textContent).not.toContain("secret-token-12345");
  });

  it("selects a child node to inspect its brief, diff stat, summary, and logs", () => {
    const onSelectNode = vi.fn();
    render(
      <SubagentInspectorDrawer
        open
        root={SAMPLE_TREE}
        onSelectNode={onSelectNode}
        onClose={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "Inspect Neon Orchestrator" }));
    onSelectNode.mockClear();
    const items = screen.getAllByRole("treeitem");
    fireEvent.click(items[1]);

    expect(onSelectNode).toHaveBeenCalledWith("child-ui", SAMPLE_TREE.children?.[0]);
    expect(items[1].getAttribute("aria-selected")).toBe("true");
    expect(screen.getByText("Build SubagentInspectorDrawer and StateViews.")).toBeTruthy();
    expect(screen.getByText("2 files, +140 / -0")).toBeTruthy();
    expect(screen.getByText("Implemented both components with zero chartjunk.")).toBeTruthy();
    expect(screen.getByLabelText("Redacted log stream").textContent).toContain(
      "wrote SubagentInspectorDrawer.tsx",
    );
  });

  it("enforces bounded recursive depth", () => {
    render(
      <SubagentInspectorDrawer open root={SAMPLE_TREE} maxDepth={1} onClose={vi.fn()} />,
    );

    fireEvent.click(screen.getByRole("button", { name: "Inspect Neon Orchestrator" }));
    const items = screen.getAllByRole("treeitem");
    // Depth 0: root, Depth 1: child-ui, child-wait (grandchild-test at depth 2 is truncated)
    expect(items).toHaveLength(3);
    expect(screen.getByText("+1 nested (depth limit 1)")).toBeTruthy();
  });

  it("closes on Escape key and close button click", () => {
    const onClose = vi.fn();
    render(<SubagentInspectorDrawer open root={SAMPLE_TREE} onClose={onClose} />);

    fireEvent.keyDown(window, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "Close inspector" }));
    expect(onClose).toHaveBeenCalledTimes(2);
  });

  it("closes on Escape when a fullscreen OrchestratorPageView dialog is behind it", () => {
    const onClose = vi.fn();
    const onBack = vi.fn();
    render(
      <>
        <OrchestratorPage
          viewportWidthPx={640}
          disableEscape
          state={{ status: "running", model: "claude-sonnet-4-6" }}
          entries={[]}
          onBack={onBack}
        />
        <SubagentInspectorDrawer open root={SAMPLE_TREE} onClose={onClose} />
      </>,
    );

    const dialog = screen.getByRole("dialog", { name: "Orchestrator" });
    expect(dialog.getAttribute("aria-modal")).toBe("true");

    fireEvent.keyDown(window, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(onBack).not.toHaveBeenCalled();
  });

  it("does not close on Escape when disableEscape is true", () => {
    const onClose = vi.fn();
    render(
      <SubagentInspectorDrawer open root={SAMPLE_TREE} disableEscape onClose={onClose} />,
    );

    fireEvent.keyDown(window, { key: "Escape" });
    expect(onClose).not.toHaveBeenCalled();
  });

  it("redacts colon-delimited secrets, Basic auth, JWTs, PEM headers, and extended token prefixes", () => {
    const pemHeader = ["-----BEGIN", "RSA PRIVATE KEY-----"].join(" ");
    const ghoTok = ["gho_", "AbCdEf1234567890AbCdEf1234567890abcd"].join("");
    const ghuTok = ["ghu_", "ZyXwVu1234567890ZyXwVu1234567890wxyz"].join("");
    const asiaKey = ["ASIA", "IOSFODNN7EXAMPLE"].join("");
    const dopplerTok = ["dp.st.", "dev_secret_token_value_12345"].join("");
    const jwtTok = [
      "eyJhbGciOiJIUzI1NiJ9",
      "eyJzdWIiOiJ1c2VyMTIzIn0",
      "SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c",
    ].join(".");
    const basicCred = "dXNlcjpwYXNzMTIz";
    const jsonApiKey = ["json", "api", "key", "secret", "999"].join("_");

    const raw = [
      `{"api_key": "${jsonApiKey}", "access_token": "tok_json_77"}`,
      "x-api-key: hdr_secret_456",
      "client-secret: yaml_sec_88",
      "password: yaml_pass_42",
      `Authorization: Basic ${basicCred}`,
      `Standalone Basic ${basicCred} and Basic setup text`,
      `jwt=${jwtTok}`,
      `pem=${pemHeader}`,
      `tokens ${ghoTok} ${ghuTok} ${asiaKey} ${dopplerTok}`,
    ].join("\n");

    const out = redactLogStream(raw);

    expect(out).not.toContain(jsonApiKey);
    expect(out).not.toContain("tok_json_77");
    expect(out).not.toContain("hdr_secret_456");
    expect(out).not.toContain("yaml_sec_88");
    expect(out).not.toContain("yaml_pass_42");
    expect(out).not.toContain(basicCred);
    expect(out).not.toContain(jwtTok);
    expect(out).not.toContain(pemHeader);
    expect(out).not.toContain(ghoTok);
    expect(out).not.toContain(ghuTok);
    expect(out).not.toContain(asiaKey);
    expect(out).not.toContain(dopplerTok);

    expect(out).toContain('"api_key": [REDACTED]');
    expect(out).toContain("x-api-key: [REDACTED]");
    expect(out).toContain("client-secret: [REDACTED]");
    expect(out).toContain("Authorization: Basic [REDACTED]");
    expect(out).toContain("Basic setup text");
  });

  it("redacts secrets in brief, summary, and logs", () => {
    const akiaKey = ["AKIA", "IOSFODNN7EXAMPLE"].join("");
    const secretNode: SubagentNode = {
      id: "secret-node",
      name: "Secret Worker",
      status: "completed",
      model: "claude-sonnet-4-6",
      elapsedMs: 5_000,
      brief:
        "Fetch https://alice:superpass123@api.example.com/v1?api_key=my_secret_key_99&ok=1 using Bearer tok_brief_abc123",
      summary:
        `Done with token="tok_summary_456" password=hunter2 secret=shhh_val github_pat_11ABCDEFGH_12345678 AIzaSyD-TestKey1234567890 ${akiaKey}`,
      logs: "curl -H 'Authorization: Bearer tok_log_xyz' postgres://dbuser:dbpass@db.example.com/app",
    };

    render(<SubagentInspectorDrawer open root={secretNode} selectedId={secretNode.id} onClose={vi.fn()} />);

    const drawer = screen.getByRole("complementary", { name: "Agents" });
    const text = drawer.textContent ?? "";

    // Unredacted secrets must never appear
    expect(text).not.toContain("alice:superpass123");
    expect(text).not.toContain("my_secret_key_99");
    expect(text).not.toContain("tok_brief_abc123");
    expect(text).not.toContain("tok_summary_456");
    expect(text).not.toContain("hunter2");
    expect(text).not.toContain("shhh_val");
    expect(text).not.toContain("github_pat_11ABCDEFGH_12345678");
    expect(text).not.toContain("AIzaSyD-TestKey1234567890");
    expect(text).not.toContain(akiaKey);
    expect(text).not.toContain("tok_log_xyz");
    expect(text).not.toContain("dbuser:dbpass");

    // Redacted placeholders and non-secret context remain intact
    expect(text).toContain("https://[REDACTED]@api.example.com/v1?api_key=[REDACTED]&ok=1");
    expect(text).toContain("Bearer [REDACTED]");
    expect(text).toContain("token=[REDACTED]");
    expect(text).toContain("password=[REDACTED]");
    expect(text).toContain("secret=[REDACTED]");
    expect(text).toContain("postgres://[REDACTED]@db.example.com/app");
  });
});
