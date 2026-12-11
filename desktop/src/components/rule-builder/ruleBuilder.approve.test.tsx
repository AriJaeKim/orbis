import { describe, expect, it, vi } from "vitest";

// Minimal hook harness so the stateful panel's approve and async preview flows can run without a DOM.
const harness = vi.hoisted(() => ({ slots: [] as unknown[], cursor: 0 }));

vi.mock("react", async (importOriginal) => {
  const actual = await importOriginal<typeof import("react")>();
  const nextSlot = <T,>(init: () => T): { index: number; value: T } => {
    const index = harness.cursor++;
    if (!(index in harness.slots)) harness.slots[index] = init();
    return { index, value: harness.slots[index] as T };
  };
  return {
    ...actual,
    useState: <T,>(initial: T | (() => T)) => {
      const slot = nextSlot<T>(() => (typeof initial === "function" ? (initial as () => T)() : initial));
      return [
        slot.value,
        (next: T | ((prev: T) => T)) => {
          const prev = harness.slots[slot.index] as T;
          harness.slots[slot.index] = typeof next === "function" ? (next as (p: T) => T)(prev) : next;
        },
      ] as const;
    },
    useRef: <T,>(initial: T) => nextSlot(() => ({ current: initial })).value,
    useMemo: <T,>(factory: () => T) => factory(),
    useCallback: <T,>(fn: T) => fn,
    useEffect: (fn: () => void | (() => void), deps?: readonly unknown[]) => {
      const slot = nextSlot<{ deps?: readonly unknown[]; cleanup?: void | (() => void) }>(() => ({}));
      const changed =
        !slot.value.deps ||
        !deps ||
        deps.length !== slot.value.deps.length ||
        deps.some((d, i) => !Object.is(d, slot.value.deps![i]));
      if (changed) {
        if (typeof slot.value.cleanup === "function") slot.value.cleanup();
        slot.value.deps = deps;
        slot.value.cleanup = fn();
      }
    },
  };
});

import { RuleBuilderPanel } from "./RuleBuilderPanel";
import type { GuardPreviewEvaluator, GuardPreviewResponse, GuardPreviewState } from "./guardPreview";
import {
  createStubGuardPreviewEvaluator,
  HOST_EVALUATOR_UNCONNECTED_REASON,
  PREVIEW_UNAVAILABLE_REASON,
} from "./guardPreview";
import { RULE_TEMPLATES, templatesForKind, templateToRawJson } from "./ruleBuilderModel";
import type { NormalizedRuleDraft } from "./ruleBuilderModel";

type ViewProps = {
  notice: string | null;
  addedIds: string[];
  guardPreview?: GuardPreviewState;
  onRawChange: (value: string) => void;
  onApprove: () => void;
};

function render(onApprove: (draft: NormalizedRuleDraft) => void | Promise<void>): ViewProps {
  harness.cursor = 0;
  const element = RuleBuilderPanel({
    initialKind: "fleet_policy",
    initialRaw: templateToRawJson(templatesForKind("fleet_policy")[0]),
    onApprove,
  }) as unknown as { props: ViewProps };
  return element.props;
}

describe("approve failure notice", () => {
  it("never echoes a rejected onApprove error (or its credential) into the notice", async () => {
    harness.slots = [];
    const secret = "sk-secret1234567890";
    const onApprove = vi.fn().mockRejectedValue(new Error(`provider rejected key ${secret}`));
    render(onApprove).onApprove();
    await new Promise((resolve) => setTimeout(resolve, 0));
    const after = render(onApprove);
    expect(onApprove).toHaveBeenCalledTimes(1);
    expect(after.notice).toMatch(/^Could not add .+\.$/);
    expect(after.notice).not.toContain(secret);
    expect(after.notice).not.toContain("provider rejected");
    expect(after.addedIds).toEqual([]);
  });

  it("still reports success when onApprove resolves", async () => {
    harness.slots = [];
    const onApprove = vi.fn().mockResolvedValue(undefined);
    render(onApprove).onApprove();
    await new Promise((resolve) => setTimeout(resolve, 0));
    const after = render(onApprove);
    expect(after.notice).toMatch(/^Added .+\.$/);
    expect(after.addedIds).toHaveLength(1);
  });
});

describe("stateful panel async guard preview evaluator", () => {
  const forcePushTemplate = RULE_TEMPLATES.find((t) => t.id === "block-force-push-main")!;
  const forcePushRaw = templateToRawJson(forcePushTemplate);
  const rmRfRaw = JSON.stringify(
    {
      ...forcePushTemplate.draft,
      id: "block-rm-rf-tmp",
      title: "Block rm -rf /tmp",
      pattern: "rm\\s+-rf\\s+/tmp",
    },
    null,
    2,
  );
  const stubEvaluator = createStubGuardPreviewEvaluator();

  function renderWithEvaluator(
    evaluator: GuardPreviewEvaluator | undefined,
    onApprove: (draft: NormalizedRuleDraft) => void | Promise<void>,
    timeoutMs?: number,
  ): ViewProps {
    harness.cursor = 0;
    const element = RuleBuilderPanel({
      initialKind: "safety_rule",
      initialRaw: forcePushRaw,
      guardPreviewEvaluator: evaluator,
      guardPreviewTimeoutMs: timeoutMs,
      onApprove,
    }) as unknown as { props: ViewProps };
    return element.props;
  }

  it("renders 'Preview unavailable' with unconnected host reason when no evaluator is passed", () => {
    harness.slots = [];
    const onApprove = vi.fn();
    const view = renderWithEvaluator(undefined, onApprove);
    expect(view.guardPreview).toEqual({
      status: "unavailable",
      reason: HOST_EVALUATOR_UNCONNECTED_REASON,
    });
    expect(onApprove).not.toHaveBeenCalled();
  });

  it("resolves async host evaluator results without calling onApprove", async () => {
    harness.slots = [];
    const onApprove = vi.fn();
    const initial = renderWithEvaluator(stubEvaluator, onApprove);
    expect(initial.guardPreview).toEqual({ status: "loading" });

    await new Promise((resolve) => setTimeout(resolve, 0));
    const after = renderWithEvaluator(stubEvaluator, onApprove);
    expect(after.guardPreview?.status).toBe("ready");
    if (after.guardPreview?.status === "ready") {
      expect(after.guardPreview.changedCount).toBe(1);
    }
    expect(onApprove).not.toHaveBeenCalled();
  });

  it("transitions to 'Preview unavailable' when async host evaluator rejects", async () => {
    harness.slots = [];
    const onApprove = vi.fn();
    const secret = "sk-host-preview-secret-12345";
    const failingEvaluator: GuardPreviewEvaluator = {
      evaluate: async () => {
        throw new Error(`host down ${secret}`);
      },
    };
    renderWithEvaluator(failingEvaluator, onApprove);
    await new Promise((resolve) => setTimeout(resolve, 0));
    const after = renderWithEvaluator(failingEvaluator, onApprove);
    expect(after.guardPreview).toEqual({
      status: "unavailable",
      reason: PREVIEW_UNAVAILABLE_REASON,
    });
    expect(JSON.stringify(after.guardPreview)).not.toContain(secret);
    expect(onApprove).not.toHaveBeenCalled();
  });

  it("never flashes stale preview results when draft inputs change and ignores late-resolving old requests", async () => {
    harness.slots = [];
    const onApprove = vi.fn();
    const resolvers: Array<{
      ruleId: string;
      resolve: (resp: GuardPreviewResponse) => void;
      signal?: AbortSignal;
    }> = [];

    const controlledEvaluator: GuardPreviewEvaluator = {
      evaluate: (req, opts) =>
        new Promise<GuardPreviewResponse>((resolve) => {
          resolvers.push({ ruleId: req.draftRule.id, resolve, signal: opts?.signal });
        }),
    };

    // 1. Initial render with Draft A (block-force-push-main) -> loading
    const r1 = renderWithEvaluator(controlledEvaluator, onApprove);
    expect(r1.guardPreview).toEqual({ status: "loading" });
    await Promise.resolve();
    expect(resolvers).toHaveLength(1);
    expect(resolvers[0].ruleId).toBe("block-force-push-main");

    // 2. Draft A resolves -> ready
    const respA = await stubEvaluator.evaluate({
      matcherType: "command_regex",
      currentPolicy: [],
      draftRule: {
        id: "block-force-push-main",
        title: "Block Force-Push to Main",
        tool: "bash",
        matchType: "command_regex",
        pattern: "git\\s+push\\b.*(--force|-f\\b).*\\b(main|master)\\b",
        action: "block",
        failClosed: true,
      },
      examples: [
        { id: "force-push-main", label: "Force-push to main", tool: "bash", command: "git push --force origin main" },
        { id: "normal-push-main", label: "Normal push to main", tool: "bash", command: "git push origin main" },
        { id: "rm-rf-tmp", label: "Recursive delete in /tmp", tool: "bash", command: "rm -rf /tmp/build-cache" },
        { id: "git-status", label: "Read-only git status", tool: "bash", command: "git status" },
      ],
    });
    resolvers[0].resolve(respA);
    await new Promise((resolve) => setTimeout(resolve, 0));

    const r2 = renderWithEvaluator(controlledEvaluator, onApprove);
    expect(r2.guardPreview?.status).toBe("ready");

    // 3. Edit raw draft to Draft B (block-rm-rf-tmp)
    r2.onRawChange(rmRfRaw);
    const r3 = renderWithEvaluator(controlledEvaluator, onApprove);
    // Immediately shows "loading" on this render — NEVER flashes Draft A's ready state!
    expect(r3.guardPreview).toEqual({ status: "loading" });
    await Promise.resolve();
    expect(resolvers).toHaveLength(2);
    expect(resolvers[1].ruleId).toBe("block-rm-rf-tmp");

    // 4. Edit to Draft C while Draft B is still in flight; Draft B's signal aborts and
    //    resolving Draft B late must NOT overwrite Draft C's loading state.
    const warnPushRaw = JSON.stringify(
      {
        ...forcePushTemplate.draft,
        id: "warn-force-push-main",
        title: "Warn Force-Push to Main",
        action: "warn",
      },
      null,
      2,
    );
    r3.onRawChange(warnPushRaw);
    const r4 = renderWithEvaluator(controlledEvaluator, onApprove);
    expect(r4.guardPreview).toEqual({ status: "loading" });
    await Promise.resolve();
    expect(resolvers).toHaveLength(3);
    expect(resolvers[1].signal?.aborted).toBe(true);
    expect(resolvers[2].ruleId).toBe("warn-force-push-main");

    const respB = await stubEvaluator.evaluate({
      matcherType: "command_regex",
      currentPolicy: [],
      draftRule: {
        id: "block-rm-rf-tmp",
        title: "Block rm -rf /tmp",
        tool: "bash",
        matchType: "command_regex",
        pattern: "rm\\s+-rf\\s+/tmp",
        action: "block",
        failClosed: true,
      },
      examples: [
        { id: "force-push-main", label: "Force-push to main", tool: "bash", command: "git push --force origin main" },
        { id: "normal-push-main", label: "Normal push to main", tool: "bash", command: "git push origin main" },
        { id: "rm-rf-tmp", label: "Recursive delete in /tmp", tool: "bash", command: "rm -rf /tmp/build-cache" },
        { id: "git-status", label: "Read-only git status", tool: "bash", command: "git status" },
      ],
    });
    // Late resolution for stale Draft B
    resolvers[1].resolve(respB);
    await new Promise((resolve) => setTimeout(resolve, 0));
    const r5 = renderWithEvaluator(controlledEvaluator, onApprove);
    expect(r5.guardPreview).toEqual({ status: "loading" });

    // 5. Latest request (Draft C) resolves -> shows Draft C's result
    const respC = await stubEvaluator.evaluate({
      matcherType: "command_regex",
      currentPolicy: [],
      draftRule: {
        id: "warn-force-push-main",
        title: "Warn Force-Push to Main",
        tool: "bash",
        matchType: "command_regex",
        pattern: "git\\s+push\\b.*(--force|-f\\b).*\\b(main|master)\\b",
        action: "warn",
        failClosed: true,
      },
      examples: [
        { id: "force-push-main", label: "Force-push to main", tool: "bash", command: "git push --force origin main" },
        { id: "normal-push-main", label: "Normal push to main", tool: "bash", command: "git push origin main" },
        { id: "rm-rf-tmp", label: "Recursive delete in /tmp", tool: "bash", command: "rm -rf /tmp/build-cache" },
        { id: "git-status", label: "Read-only git status", tool: "bash", command: "git status" },
      ],
    });
    resolvers[2].resolve(respC);
    await new Promise((resolve) => setTimeout(resolve, 0));
    const r6 = renderWithEvaluator(controlledEvaluator, onApprove);
    expect(r6.guardPreview?.status).toBe("ready");
    if (r6.guardPreview?.status === "ready") {
      const fpRow = r6.guardPreview.results.find((r) => r.exampleId === "force-push-main");
      expect(fpRow?.draftRuleId).toBe("warn-force-push-main");
      expect(fpRow?.draftDecision).toBe("warn");
    }

    // 6. Returning to a previously evaluated draft (C -> clear -> C) must immediately show
    //    "loading" while the new request is pending, never flashing C's prior result as "ready".
    r6.onRawChange("");
    const r7 = renderWithEvaluator(controlledEvaluator, onApprove);
    expect(r7.guardPreview).toEqual({ status: "idle" });
    r7.onRawChange(warnPushRaw);
    const r8 = renderWithEvaluator(controlledEvaluator, onApprove);
    expect(r8.guardPreview).toEqual({ status: "loading" });
    await Promise.resolve();
    expect(resolvers).toHaveLength(4);
    expect(resolvers[3].ruleId).toBe("warn-force-push-main");

    // 7. A response whose rule action disagrees with the reported decision (e.g., claiming
    //    "block" for a "warn" rule) must fail closed to "Preview unavailable".
    resolvers[3].resolve({
      results: respC.results.map((row) =>
        row.exampleId === "force-push-main"
          ? { ...row, draftDecision: "block", changed: true, draftRuleId: "warn-force-push-main" }
          : row,
      ),
    });
    await new Promise((resolve) => setTimeout(resolve, 0));
    const r9 = renderWithEvaluator(controlledEvaluator, onApprove);
    expect(r9.guardPreview?.status).toBe("unavailable");
    expect(onApprove).not.toHaveBeenCalled();
  });

  it("times out a hung host evaluator cleanly to 'Preview unavailable' and aborts its signal", async () => {
    harness.slots = [];
    const onApprove = vi.fn();
    let capturedSignal: AbortSignal | undefined;
    const hungEvaluator: GuardPreviewEvaluator = {
      evaluate: (_req, opts) => {
        capturedSignal = opts?.signal;
        return new Promise(() => {
          // Never resolves
        });
      },
    };

    const initial = renderWithEvaluator(hungEvaluator, onApprove, 25);
    expect(initial.guardPreview).toEqual({ status: "loading" });

    await new Promise((resolve) => setTimeout(resolve, 60));
    const after = renderWithEvaluator(hungEvaluator, onApprove, 25);
    expect(after.guardPreview).toEqual({
      status: "unavailable",
      reason: PREVIEW_UNAVAILABLE_REASON,
    });
    expect(capturedSignal?.aborted).toBe(true);
    expect(onApprove).not.toHaveBeenCalled();
  });
});
