import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  APPROVAL_CATEGORIES,
  CHECK_STATUS_LABEL,
  DECISION_ERROR_NOTICE,
  DECISION_RECONCILING_NOTICE,
  DECISION_STALE_NOTICE,
  DECISION_UNCONFIRMED_NOTICE,
  READ_ONLY_NOTICE,
  UNAVAILABLE_NOTICE,
  countByCategory,
  createAttemptIdFactory,
  createDecisionController,
  createDecisionGuard,
  createRevisionBoundApprovalHost,
  filterApprovalRequests,
  getDefaultApprovalDecisionStore,
  isValidRevision,
  normalizeApprovalRequest,
  normalizeApprovalRequests,
  normalizeReconcileResponse,
  normalizeSubmitResponse,
  resetApprovalDecisionStoreForTests,
  sanitizePreview,
  type ApprovalDecision,
  type ApprovalRequest,
  type ItemDecisionState,
} from "./approvalInboxModel";
import {
  ApprovalInboxPanel,
  ApprovalInboxPanelView,
  type ApprovalInboxPanelViewProps,
} from "./ApprovalInboxPanel";

// Built from parts so this file never spells a literal external URL.
const SCHEME = "ht" + "tps://";
const SECRET_VALUE = "hunter2-super-secret-value";

function raw(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    id: "a1",
    revision: "rev-1",
    category: "prod_deploy",
    risk: "high",
    title: "Deploy v2",
    summary: "Ship the staging build",
    requested_by: "CI",
    requested_at: "2026-12-07T01:00:00Z",
    ...overrides,
  };
}

const SAMPLE: ApprovalRequest[] = normalizeApprovalRequests([
  raw({ id: "low1", category: "coach_lesson", risk: "low", title: "Lesson A" }),
  raw({ id: "crit1", category: "secret_rotation", risk: "critical", title: "Rotate key" }),
  raw({ id: "med1", category: "policy_change", risk: "medium", title: "Relax policy" }),
  raw({ id: "hi1", category: "outbound_connector", risk: "high", title: "Open connector" }),
  raw({ id: "hi2", category: "prod_deploy", risk: "high", title: "Deploy v2", requested_at: "2026-12-07T02:00:00Z" }),
]) as ApprovalRequest[];

function view(overrides: Partial<ApprovalInboxPanelViewProps> = {}): string {
  return renderToStaticMarkup(
    <ApprovalInboxPanelView
      items={SAMPLE}
      filter="all"
      pendingIds={new Set()}
      failedIds={new Set()}
      decided={new Map()}
      canDecide
      onFilterChange={() => {}}
      onDecide={() => {}}
      {...overrides}
    />,
  );
}

describe("sanitizePreview", () => {
  it("redacts secret assignments, bearer tokens, provider keys, and opaque blobs", () => {
    expect(sanitizePreview(`password=${SECRET_VALUE}`)).toBe("password=[redacted]");
    expect(sanitizePreview(`api_key: "${SECRET_VALUE}"`)).not.toContain(SECRET_VALUE);
    expect(sanitizePreview("Authorization: Bearer abcdef123456")).not.toContain("abcdef123456");
    expect(sanitizePreview("use sk-abcdefghijklmnop now")).toBe("use [redacted] now");
    expect(sanitizePreview(`blob ${"A".repeat(40)} end`)).toBe("blob [redacted] end");
  });

  it("removes links and control characters, collapses whitespace", () => {
    const out = sanitizePreview(`go to ${SCHEME}evil.example/x?a=1\u0007\n\n now`);
    expect(out).toBe("go to [link removed] now");
    expect(out).not.toContain("evil");
  });

  it("caps length and tolerates non-strings", () => {
    expect(sanitizePreview("word ".repeat(100), 20)).toHaveLength(20);
    expect(sanitizePreview("short")).toBe("short");
    expect(sanitizePreview(undefined)).toBe("");
    expect(sanitizePreview({ a: 1 })).toBe("");
  });

  it("redacts JSON quoted secret keys and values", () => {
    expect(sanitizePreview('{"password":"synthetic-fixture"}')).not.toContain("synthetic-fixture");
    for (const key of ["password", "token", "secret", "api_key"]) {
      const out = sanitizePreview(`{"user":"bob","${key}": "synthetic-fixture","n":1}`);
      expect(out).not.toContain("synthetic-fixture");
      expect(out).toContain(`${key}=[redacted]`);
      expect(out).toContain("bob");
    }
    expect(sanitizePreview('{"token":"a\\"b-synthetic"}')).not.toContain("synthetic");
  });

  it("redacts mailto links", () => {
    const out = sanitizePreview("contact mailto:fixture@example.test now");
    expect(out).toBe("contact [link removed] now");
    expect(out).not.toContain("fixture@example.test");
  });

  it("keeps ordinary words like author", () => {
    expect(sanitizePreview("author: Bob")).toBe("author: Bob");
  });
});

describe("normalizeApprovalRequests", () => {
  it("fails closed to null for non-array payloads", () => {
    for (const bad of [null, undefined, {}, "x", 7]) expect(normalizeApprovalRequests(bad)).toBeNull();
  });

  it("drops unknown categories, unknown risks, missing ids, and duplicates", () => {
    const list = normalizeApprovalRequests([
      raw({ id: "ok" }),
      raw({ id: "ok" }),
      raw({ id: "bad-cat", category: "auto_merge" }),
      raw({ id: "bad-risk", risk: "none" }),
      raw({ id: "" }),
      raw({ id: 5 }),
      null,
      "x",
    ]);
    expect(list?.map((i) => i.id)).toEqual(["ok"]);
  });

  it("sanitizes preview and title, and sorts riskiest first then oldest", () => {
    const item = normalizeApprovalRequest(raw({ summary: `token=${SECRET_VALUE} via ${SCHEME}x.test/p` }));
    expect(item?.preview).not.toContain(SECRET_VALUE);
    expect(item?.preview).not.toContain("x.test");
    expect(SAMPLE.map((i) => i.id)).toEqual(["crit1", "hi1", "hi2", "med1", "low1"]);
  });

  it("falls back to the category label for an empty title", () => {
    expect(normalizeApprovalRequest(raw({ title: "  " }))?.title).toBe("Production deploy");
  });

  it("filters and counts per category", () => {
    expect(filterApprovalRequests(SAMPLE, "prod_deploy").map((i) => i.id)).toEqual(["hi2"]);
    expect(filterApprovalRequests(SAMPLE, "all")).toHaveLength(5);
    const counts = countByCategory(SAMPLE);
    expect(counts.all).toBe(5);
    expect(APPROVAL_CATEGORIES.map((c) => counts[c])).toEqual([1, 1, 1, 1, 1]);
  });
});

describe("createDecisionGuard", () => {
  it("lets only one in-flight decision per id reach the handler", async () => {
    const guard = createDecisionGuard();
    let release: () => void = () => {};
    const handler = vi.fn(() => new Promise<void>((resolve) => (release = resolve)));
    const first = guard.run("a1", handler);
    const second = guard.run("a1", handler);
    expect(guard.isPending("a1")).toBe(true);
    expect(await second).toBe("ignored");
    release();
    expect(await first).toBe("done");
    expect(handler).toHaveBeenCalledTimes(1);
    expect(guard.isPending("a1")).toBe(false);
  });

  it("allows different ids concurrently and a retry after failure", async () => {
    const guard = createDecisionGuard();
    expect(await guard.run("a", () => Promise.reject(new Error(SECRET_VALUE)))).toBe("failed");
    expect(await guard.run("a", () => undefined)).toBe("done");
    const [x, y] = await Promise.all([guard.run("x", () => undefined), guard.run("y", () => undefined)]);
    expect([x, y]).toEqual(["done", "done"]);
  });

  it("treats a synchronous throw as failed and discards the error", async () => {
    const guard = createDecisionGuard();
    expect(
      await guard.run("a", () => {
        throw new Error(SECRET_VALUE);
      }),
    ).toBe("failed");
  });
});

describe("ApprovalInboxPanelView", () => {
  it("renders every item with risk badge, category, preview, and explicit Approve/Reject", () => {
    const html = view();
    expect(html).toContain("5 pending");
    expect(html).toContain("Critical risk");
    expect(html).toContain("Secret rotation");
    expect(html).toContain("Ship the staging build");
    expect((html.match(/data-decision="approve"/g) ?? []).length).toBe(5);
    expect((html.match(/data-decision="reject"/g) ?? []).length).toBe(5);
    expect(html).toContain('aria-label="Approve: Rotate key"');
    expect(html).toContain('aria-label="Reject: Rotate key"');
  });

  it("shows a filter chip per category plus All, with counts and pressed state", () => {
    const html = view({ filter: "prod_deploy" });
    expect(html).toContain("All (5)");
    for (const label of ["Outbound connector", "Production deploy", "Coach lesson", "Secret rotation", "Policy change"]) {
      expect(html).toContain(`${label} (`);
    }
    expect(html).toContain('aria-pressed="true"');
    expect(html).not.toContain("Rotate key");
    expect(html).toContain("Deploy v2");
  });

  it("shows an empty state for a filter with no items", () => {
    const html = view({ items: [], filter: "coach_lesson" });
    expect(html).toContain("No pending approvals in Coach lesson.");
    expect(html).not.toContain("<ul");
  });

  it("fails closed with no list and no buttons when unavailable", () => {
    const html = view({ items: null });
    expect(html).toContain(UNAVAILABLE_NOTICE);
    expect(html).toContain('data-state="unavailable"');
    expect(html).not.toContain("<button");
  });

  it("disables actions when no handler is connected", () => {
    const html = view({ canDecide: false });
    expect(html).toContain(READ_ONLY_NOTICE);
    expect((html.match(/disabled=""/g) ?? []).length).toBe(10);
  });

  it("disables both buttons of an in-flight item only", () => {
    const html = view({ items: SAMPLE.slice(0, 2), pendingIds: new Set(["crit1"]) });
    expect((html.match(/disabled=""/g) ?? []).length).toBe(2);
    expect(html).toContain('aria-busy="true"');
    expect(html).toContain("Working…");
  });

  it("shows only the static error notice for a failed item", () => {
    const itemStates = new Map<string, ItemDecisionState>([
      ["crit1", { status: "rejected", revision: SAMPLE[0].revision }],
    ]);
    const html = view({ items: SAMPLE.slice(0, 1), itemStates });
    expect(html).toContain(DECISION_ERROR_NOTICE);
    expect(html).toContain('role="alert"');
    expect(html).not.toContain(SECRET_VALUE);
  });

  it("replaces actions with the decision once decided", () => {
    const itemStates = new Map<string, ItemDecisionState>([
      ["crit1", { status: "confirmed", decision: "reject", revision: SAMPLE[0].revision }],
    ]);
    const html = view({ items: SAMPLE.slice(0, 1), itemStates });
    expect(html).toContain("Rejected");
    expect(html).not.toContain("<button type=\"button\" class=\"ai-action\"");
  });

  it("never renders host markup as HTML", () => {
    const evil = normalizeApprovalRequests([raw({ title: "<img src=x onerror=alert(1)>", summary: "<script>x</script>" })]);
    const html = view({ items: evil });
    expect(html).not.toContain("<img");
    expect(html).not.toContain("<script>");
    expect(html).toContain("&lt;img");
  });
});

describe("ApprovalInboxPanel (stateful)", () => {
  it("renders unavailable for a non-array payload and ready for an array", () => {
    expect(renderToStaticMarkup(<ApprovalInboxPanel requests={null} onDecision={() => {}} />)).toContain(
      UNAVAILABLE_NOTICE,
    );
    const html = renderToStaticMarkup(<ApprovalInboxPanel requests={[raw()]} onDecision={() => {}} />);
    expect(html).toContain("1 pending");
    expect(html).not.toContain(READ_ONLY_NOTICE);
  });

  it("is read-only without a decision handler", () => {
    expect(renderToStaticMarkup(<ApprovalInboxPanel requests={[raw()]} />)).toContain(READ_ONLY_NOTICE);
  });
});

describe("ApprovalInboxPanelView (reconciliation states)", () => {
  it("renders unconfirmed state with Check status action and hides Approve/Reject", () => {
    const itemStates = new Map<string, ItemDecisionState>([
      ["crit1", { status: "unconfirmed", decision: "approve", attemptId: "crit1:1", reconciling: false }],
    ]);
    const html = view({ items: SAMPLE.slice(0, 1), itemStates, canReconcile: true });
    expect(html).toContain(DECISION_UNCONFIRMED_NOTICE);
    expect(html).toContain('data-outcome="unconfirmed"');
    expect(html).toContain('data-action="reconcile"');
    expect(html).toContain(CHECK_STATUS_LABEL);
    expect(html).not.toContain('data-decision="approve"');
    expect(html).not.toContain('data-decision="reject"');
  });

  it("renders reconciling state as busy and disables Check status", () => {
    const itemStates = new Map<string, ItemDecisionState>([
      ["crit1", { status: "unconfirmed", decision: "approve", attemptId: "crit1:1", reconciling: true }],
    ]);
    const html = view({ items: SAMPLE.slice(0, 1), itemStates, canReconcile: true });
    expect(html).toContain(DECISION_RECONCILING_NOTICE);
    expect(html).toContain("Checking…");
    expect(html).toContain('aria-busy="true"');
    expect(html).toContain('disabled=""');
  });

  it("disables Check status when no reconciliation callback is connected", () => {
    const itemStates = new Map<string, ItemDecisionState>([
      ["crit1", { status: "unconfirmed", decision: "approve", attemptId: "crit1:1", reconciling: false }],
    ]);
    const html = view({ items: SAMPLE.slice(0, 1), itemStates, canReconcile: false });
    expect(html).toContain('data-action="reconcile"');
    expect(html).toContain('disabled=""');
  });

  it("re-enables Approve/Reject with clean notice on explicit rejected state", () => {
    const itemStates = new Map<string, ItemDecisionState>([
      ["crit1", { status: "rejected", attemptId: "crit1:1", revision: "rev-1" }],
    ]);
    const html = view({ items: SAMPLE.slice(0, 1), itemStates });
    expect(html).toContain(DECISION_ERROR_NOTICE);
    expect(html).toContain('data-outcome="rejected"');
    expect(html).toContain('data-decision="approve"');
    expect(html).toContain('data-decision="reject"');
  });
});

describe("createDecisionController (reconciliation)", () => {
  afterEach(() => {
    resetApprovalDecisionStoreForTests();
  });

  it("reconciles cleanly when fake host commits an approval and drops its reply (1 committed, 0 duplicate/opposite)", async () => {
    const committed: Array<{ id: string; decision: ApprovalDecision; attemptId: string; revision?: string }> = [];
    const seenSubmissions: Array<{ id: string; decision: ApprovalDecision; attemptId: string; revision?: string }> = [];

    const controller = createDecisionController({
      onDecision: async (id, decision, meta) => {
        seenSubmissions.push({ id, decision, attemptId: meta.attemptId, revision: meta.revision });
        // Host commits the approval, then drops the reply with a transport error.
        committed.push({ id, decision, attemptId: meta.attemptId, revision: meta.revision });
        throw new Error(`ECONNRESET from ${SCHEME}host.internal/decide?token=${SECRET_VALUE}`);
      },
      reconcileDecision: async (id, ctx) => {
        const record = committed.find((entry) => entry.id === id && entry.revision === ctx.revision);
        if (record) {
          return { status: "confirmed", decision: record.decision, attemptId: record.attemptId, revision: record.revision };
        }
        return { status: "pending", attemptId: ctx.attemptId, revision: ctx.revision };
      },
    });

    const outcome = await controller.submit("crit1", "approve", "rev-1");
    expect(outcome).toBe("confirmed");
    expect(seenSubmissions).toHaveLength(1);
    expect(controller.getState("crit1")).toEqual({
      status: "confirmed",
      decision: "approve",
      attemptId: seenSubmissions[0].attemptId,
      revision: "rev-1",
    });

    // Duplicate and opposite submissions after confirmation are ignored.
    expect(await controller.submit("crit1", "approve", "rev-1")).toBe("ignored");
    expect(await controller.submit("crit1", "reject", "rev-1")).toBe("ignored");
    expect(committed).toHaveLength(1);
    expect(seenSubmissions).toHaveLength(1);

    const html = view({
      items: SAMPLE.slice(0, 1),
      pendingIds: controller.getSnapshot().pendingIds,
      itemStates: controller.getSnapshot().states,
      canReconcile: true,
    });
    expect(html).toContain("Approved");
    expect(html).toContain('data-outcome="confirmed"');
    expect(html).not.toContain(SECRET_VALUE);
    expect(html).not.toContain("ECONNRESET");
  });

  it("blocks duplicate/opposite submissions while unconfirmed and confirms on later Check status refresh", async () => {
    const committed: Array<{ id: string; decision: ApprovalDecision; attemptId: string; revision?: string }> = [];
    let hostReachable = false;
    const submitCalls = vi.fn(
      async (id: string, decision: ApprovalDecision, meta: { attemptId: string; revision?: string }) => {
        committed.push({ id, decision, attemptId: meta.attemptId, revision: meta.revision });
        throw new Error("socket hang up");
      },
    );

    const controller = createDecisionController({
      onDecision: submitCalls,
      reconcileDecision: async (id, ctx) => {
        if (!hostReachable) throw new Error("503 unavailable");
        const record = committed.find((entry) => entry.id === id && entry.revision === ctx.revision);
        return record
          ? { status: "confirmed", decision: record.decision, attemptId: record.attemptId, revision: record.revision }
          : { status: "pending", attemptId: ctx.attemptId, revision: ctx.revision };
      },
    });

    // Lost reply + host momentarily unreachable -> stays unconfirmed.
    expect(await controller.submit("crit1", "approve", "rev-1")).toBe("unconfirmed");
    expect(committed).toHaveLength(1);
    const attemptId = committed[0].attemptId;
    expect(controller.getState("crit1")).toEqual({
      status: "unconfirmed",
      decision: "approve",
      attemptId,
      revision: "rev-1",
      reconciling: false,
    });

    // Blind duplicate or opposite submission MUST be blocked while unconfirmed.
    expect(await controller.submit("crit1", "approve", "rev-1")).toBe("ignored");
    expect(await controller.submit("crit1", "reject", "rev-1")).toBe("ignored");
    expect(submitCalls).toHaveBeenCalledTimes(1);

    // Host recovers; user triggers safe "Check status" reconciliation.
    hostReachable = true;
    expect(await controller.reconcile("crit1")).toBe("confirmed");
    expect(controller.getState("crit1")).toEqual({
      status: "confirmed",
      decision: "approve",
      attemptId,
      revision: "rev-1",
    });
    expect(committed).toHaveLength(1);
    expect(submitCalls).toHaveBeenCalledTimes(1);
  });

  it("allows retry with a new attemptId after an explicit host rejection", async () => {
    const attempts: string[] = [];
    let callCount = 0;

    const controller = createDecisionController({
      onDecision: async (_id, decision, meta) => {
        attempts.push(meta.attemptId);
        callCount += 1;
        if (callCount === 1) {
          return { status: "rejected", attemptId: meta.attemptId, revision: meta.revision };
        }
        return { status: "confirmed", decision, attemptId: meta.attemptId, revision: meta.revision };
      },
    });

    expect(await controller.submit("crit1", "approve", "rev-1")).toBe("rejected");
    expect(attempts).toHaveLength(1);
    expect(controller.getState("crit1")).toEqual({ status: "rejected", attemptId: attempts[0], revision: "rev-1" });

    // Retry is allowed and gets a fresh, globally unique idempotency token.
    expect(await controller.submit("crit1", "approve", "rev-1")).toBe("confirmed");
    expect(attempts).toHaveLength(2);
    expect(attempts[1]).not.toBe(attempts[0]);
    expect(controller.getState("crit1")).toEqual({
      status: "confirmed",
      decision: "approve",
      attemptId: attempts[1],
      revision: "rev-1",
    });
  });

  it("allows retry when a dropped reply reconciles to explicit rejection or pending", async () => {
    let calls = 0;
    const controller = createDecisionController({
      onDecision: async (_id, decision, meta) => {
        calls += 1;
        if (calls === 1) throw new Error("connection reset");
        return { status: "confirmed", decision, attemptId: meta.attemptId, revision: meta.revision };
      },
      reconcileDecision: async (_id, ctx) => ({
        status: "rejected",
        attemptId: ctx.attemptId,
        revision: ctx.revision,
      }),
    });

    expect(await controller.submit("crit1", "reject", "rev-1")).toBe("rejected");
    expect(await controller.submit("crit1", "reject", "rev-1")).toBe("confirmed");
    expect(calls).toBe(2);
  });

  it("keeps item unconfirmed when host is unavailable and leaks zero raw error text", async () => {
    const rawSubmitError = `connect ECONNREFUSED ${SCHEME}internal.api/v1?api_key=${SECRET_VALUE}\n    at Socket.onError (/srv/net.ts:42:11)`;
    const rawReconcileError = `503 Service Unavailable Authorization: Bearer ${SECRET_VALUE} at ${SCHEME}internal.api/status`;

    const controller = createDecisionController({
      createAttemptId: () => "crit1:fixture:1",
      onDecision: async () => {
        throw new Error(rawSubmitError);
      },
      reconcileDecision: async () => {
        throw new Error(rawReconcileError);
      },
    });

    expect(await controller.submit("crit1", "approve", "rev-1")).toBe("unconfirmed");
    const state = controller.getState("crit1");
    expect(state?.status).toBe("unconfirmed");
    if (state?.status === "unconfirmed") {
      expect(state.decision).toBe("approve");
      expect(state.reconciling).toBe(false);
      expect(state.attemptId).toMatch(/^crit1:[a-z0-9]+:\d+$/);
    }

    // Re-checking while still unavailable keeps it unconfirmed.
    expect(await controller.reconcile("crit1")).toBe("unconfirmed");

    const serializedState = JSON.stringify(state);
    const html = view({
      items: SAMPLE.slice(0, 1),
      pendingIds: controller.getSnapshot().pendingIds,
      itemStates: controller.getSnapshot().states,
      canReconcile: true,
    });

    expect(html).toContain(DECISION_UNCONFIRMED_NOTICE);
    expect(html).toContain(CHECK_STATUS_LABEL);
    expect(html).not.toContain('data-decision="approve"');
    expect(html).not.toContain('data-decision="reject"');

    for (const leaked of [SECRET_VALUE, "ECONNREFUSED", "503", "internal.api", "Socket.onError", "Bearer"]) {
      expect(serializedState).not.toContain(leaked);
      expect(html).not.toContain(leaked);
    }
  });

  it("fails closed to unconfirmed on malformed submit or reconcile payloads", () => {
    expect(normalizeSubmitResponse({ status: "confirmed", decision: "maybe", revision: "rev-1" }, "approve", "a:1", "rev-1")).toEqual({
      status: "unconfirmed",
      attemptId: "a:1",
      revision: "rev-1",
    });
    expect(normalizeSubmitResponse({ status: "bogus", revision: "rev-1" }, "approve", "a:1", "rev-1")).toEqual({
      status: "unconfirmed",
      attemptId: "a:1",
      revision: "rev-1",
    });
    expect(normalizeReconcileResponse({ status: "confirmed", attemptId: "a:1", revision: "rev-1" }, "a:1", "rev-1")).toEqual({
      status: "unconfirmed",
      attemptId: "a:1",
      revision: "rev-1",
    });
    expect(normalizeReconcileResponse(null, "a:1", "rev-1")).toEqual({
      status: "unconfirmed",
      attemptId: "a:1",
      revision: "rev-1",
    });
    expect(normalizeReconcileResponse({ status: "pending", attemptId: "a:1", revision: "rev-1" }, "a:1", "rev-1")).toEqual({
      status: "rejected",
      attemptId: "a:1",
      revision: "rev-1",
    });
  });

  it("generates globally monotonic attemptIds across remounts and preserves unconfirmed guard", async () => {
    const f1 = createAttemptIdFactory();
    const f2 = createAttemptIdFactory();
    const idA = f1("crit1");
    const idB = f2("crit1");
    expect(idA).not.toBe(idB);
    const seqA = Number(idA.split(":").pop());
    const seqB = Number(idB.split(":").pop());
    expect(seqB).toBeGreaterThan(seqA);

    const store = getDefaultApprovalDecisionStore();
    const seenAttempts: string[] = [];
    const submitHandler = vi.fn(async (_id: string, _decision: ApprovalDecision, meta: { attemptId: string }) => {
      seenAttempts.push(meta.attemptId);
      throw new Error("reply dropped");
    });

    // Mount 1: submit drops reply and reconcile is unreachable -> unconfirmed.
    const mount1 = createDecisionController({
      store,
      onDecision: submitHandler,
      reconcileDecision: async () => {
        throw new Error("503");
      },
    });
    expect(await mount1.submit("crit1", "approve", "rev-1")).toBe("unconfirmed");
    mount1.dispose();

    // Remounted ApprovalInboxPanel renders unconfirmed state from shared store and hides Approve/Reject.
    const remountHtml = renderToStaticMarkup(
      <ApprovalInboxPanel requests={[raw({ id: "crit1" })]} onDecision={submitHandler} reconcileDecision={async () => ({ status: "unconfirmed" })} />,
    );
    expect(remountHtml).toContain(DECISION_UNCONFIRMED_NOTICE);
    expect(remountHtml).toContain('data-action="reconcile"');
    expect(remountHtml).not.toContain('data-decision="approve"');
    expect(remountHtml).not.toContain('data-decision="reject"');

    // Mount 2 on the same shared store blocks duplicate AND opposite submissions.
    const mount2 = createDecisionController({
      store,
      onDecision: submitHandler,
      reconcileDecision: async () => ({ status: "rejected", attemptId: seenAttempts[0], revision: "rev-1" }),
    });
    expect(await mount2.submit("crit1", "approve", "rev-1")).toBe("ignored");
    expect(await mount2.submit("crit1", "reject", "rev-1")).toBe("ignored");
    expect(submitHandler).toHaveBeenCalledTimes(1);

    // After authoritative rejection on Mount 2, a subsequent retry gets a strictly newer attemptId.
    expect(await mount2.reconcile("crit1")).toBe("rejected");
    expect(await mount2.submit("crit1", "reject", "rev-1")).toBe("unconfirmed");
    expect(seenAttempts).toHaveLength(2);
    expect(seenAttempts[1]).not.toBe(seenAttempts[0]);
    expect(Number(seenAttempts[1].split(":").pop())).toBeGreaterThan(Number(seenAttempts[0].split(":").pop()));

    // Caller-provided controller prop is also honored by ApprovalInboxPanel.
    const externalHtml = renderToStaticMarkup(
      <ApprovalInboxPanel requests={[raw({ id: "crit1" })]} onDecision={submitHandler} controller={mount2} />,
    );
    expect(externalHtml).toContain(DECISION_UNCONFIRMED_NOTICE);
    mount2.dispose();
  });

  it("ignores stale reconcile responses with a mismatched explicit attemptId instead of reopening actions", async () => {
    expect(
      normalizeReconcileResponse({ status: "rejected", attemptId: "crit1:old", revision: "rev-1" }, "crit1:new", "rev-1"),
    ).toEqual({
      status: "unconfirmed",
      attemptId: "crit1:new",
      revision: "rev-1",
    });
    expect(
      normalizeReconcileResponse({ status: "pending", attemptId: "crit1:old", revision: "rev-1" }, "crit1:new", "rev-1"),
    ).toEqual({
      status: "unconfirmed",
      attemptId: "crit1:new",
      revision: "rev-1",
    });
    expect(
      normalizeReconcileResponse(
        { status: "confirmed", decision: "reject", attemptId: "crit1:old", revision: "rev-1" },
        "crit1:new",
        "rev-1",
      ),
    ).toEqual({
      status: "unconfirmed",
      attemptId: "crit1:new",
      revision: "rev-1",
    });
    expect(
      normalizeSubmitResponse(
        { status: "rejected", attemptId: "crit1:old", revision: "rev-1" },
        "approve",
        "crit1:new",
        "rev-1",
      ),
    ).toEqual({
      status: "unconfirmed",
      attemptId: "crit1:new",
      revision: "rev-1",
    });

    const attempts: string[] = [];
    let submitCount = 0;
    let reconcilePayload: Record<string, unknown> = {};

    const controller = createDecisionController({
      onDecision: async (_id, _decision, meta) => {
        attempts.push(meta.attemptId);
        submitCount += 1;
        if (submitCount === 1) {
          return { status: "rejected", attemptId: meta.attemptId, revision: meta.revision };
        }
        throw new Error("connection reset on second attempt");
      },
      reconcileDecision: async () => reconcilePayload,
    });

    // Attempt 1 explicitly rejected.
    expect(await controller.submit("crit1", "approve", "rev-1")).toBe("rejected");
    const firstAttemptId = attempts[0];

    // Attempt 2 drops reply; reconcile returns stale rejection referencing Attempt 1.
    reconcilePayload = { status: "rejected", attemptId: firstAttemptId, revision: "rev-1" };
    expect(await controller.submit("crit1", "approve", "rev-1")).toBe("unconfirmed");
    const secondAttemptId = attempts[1];
    expect(secondAttemptId).not.toBe(firstAttemptId);
    expect(controller.getState("crit1")).toEqual({
      status: "unconfirmed",
      decision: "approve",
      attemptId: secondAttemptId,
      revision: "rev-1",
      reconciling: false,
    });

    // Approve/Reject remain blocked (not reopened by stale attemptId).
    expect(await controller.submit("crit1", "approve", "rev-1")).toBe("ignored");
    expect(await controller.submit("crit1", "reject", "rev-1")).toBe("ignored");

    // Stale confirmed response for Attempt 1 is also ignored.
    reconcilePayload = { status: "confirmed", decision: "reject", attemptId: firstAttemptId, revision: "rev-1" };
    expect(await controller.reconcile("crit1")).toBe("unconfirmed");
    expect(controller.getState("crit1")).toEqual({
      status: "unconfirmed",
      decision: "approve",
      attemptId: secondAttemptId,
      revision: "rev-1",
      reconciling: false,
    });

    // Matching attemptId confirms cleanly.
    reconcilePayload = { status: "confirmed", decision: "approve", attemptId: secondAttemptId, revision: "rev-1" };
    expect(await controller.reconcile("crit1")).toBe("confirmed");
    expect(controller.getState("crit1")).toEqual({
      status: "confirmed",
      decision: "approve",
      attemptId: secondAttemptId,
      revision: "rev-1",
    });
  });

  it("detaches listeners and suppresses new reconciliations on dispose, while preserving guard on remount", async () => {
    const store = getDefaultApprovalDecisionStore();
    let rejectSubmit: (err: Error) => void = () => {};
    const onStateChange = vi.fn();
    const subscribedListener = vi.fn();
    const reconcileSpy = vi.fn(async (_id: string, ctx: { attemptId: string; revision?: string }) => ({
      status: "rejected",
      attemptId: ctx.attemptId,
      revision: ctx.revision,
    }));

    const controller = createDecisionController({
      store,
      onDecision: () =>
        new Promise((_resolve, reject) => {
          rejectSubmit = reject;
        }),
      reconcileDecision: reconcileSpy,
      onStateChange,
    });
    controller.subscribe(subscribedListener);

    const pendingSubmit = controller.submit("crit1", "approve", "rev-1");
    expect(controller.isPending("crit1")).toBe(true);
    const callsBeforeDispose = onStateChange.mock.calls.length;
    const subCallsBeforeDispose = subscribedListener.mock.calls.length;

    // Unmount / dispose while submit is still in flight.
    controller.dispose();
    rejectSubmit(new Error("transport lost after unmount"));
    expect(await pendingSubmit).toBe("unconfirmed");

    // Unmounted listeners never receive post-dispose updates, and no new reconciliation starts.
    expect(onStateChange).toHaveBeenCalledTimes(callsBeforeDispose);
    expect(subscribedListener).toHaveBeenCalledTimes(subCallsBeforeDispose);
    expect(reconcileSpy).not.toHaveBeenCalled();

    // Disposed controller ignores further calls.
    expect(await controller.submit("hi1", "approve", "rev-1")).toBe("ignored");
    expect(await controller.reconcile("crit1")).toBe("ignored");

    // Remounted controller on the same store still guards "crit1" as unconfirmed.
    const remounted = createDecisionController({
      store,
      onDecision: vi.fn(),
      reconcileDecision: reconcileSpy,
    });
    expect(remounted.getState("crit1")?.status).toBe("unconfirmed");
    expect(await remounted.submit("crit1", "reject", "rev-1")).toBe("ignored");
    remounted.dispose();
  });

  it("ignores late responses for removed items while preserving existing unconfirmed guard by request ID", async () => {
    const store = getDefaultApprovalDecisionStore();
    let releaseSubmit: (val: unknown) => void = () => {};
    const reconcileSpy = vi.fn(async (_id: string, ctx: { attemptId: string; revision?: string }) => ({
      status: "rejected",
      attemptId: ctx.attemptId,
      revision: ctx.revision,
    }));

    let capturedSubmitAttemptId = "";
    const controller = createDecisionController({
      store,
      activeItemIds: new Set(["crit1", "hi1"]),
      onDecision: (_id, _decision, meta) => {
        capturedSubmitAttemptId = meta.attemptId;
        return new Promise((resolve) => {
          releaseSubmit = resolve;
        });
      },
      reconcileDecision: reconcileSpy,
    });

    const pending = controller.submit("crit1", "approve", "rev-1");
    // Item is removed from the inbox before the host responds.
    controller.setActiveItemIds(new Set(["hi1"]));
    releaseSubmit({ status: "rejected", attemptId: capturedSubmitAttemptId, revision: "rev-1" });
    expect(await pending).toBe("ignored");
    expect(controller.getState("crit1")).toBeUndefined();
    expect(reconcileSpy).not.toHaveBeenCalled();

    // Now test an item that is already unconfirmed, then removed mid-reconcile, then returns.
    let releaseReconcile: (val: unknown) => void = () => {};
    const controller2 = createDecisionController({
      store,
      activeItemIds: new Set(["hi1"]),
      onDecision: async () => {
        throw new Error("dropped");
      },
      reconcileDecision: () =>
        new Promise((resolve) => {
          releaseReconcile = resolve;
        }),
    });

    const unconfirmedFlow = controller2.submit("hi1", "approve", "rev-1");
    await Promise.resolve();
    await Promise.resolve();
    expect(controller2.getState("hi1")?.status).toBe("unconfirmed");

    // Item disappears from inbox while reconcile is in flight; late rejection is ignored.
    controller2.setActiveItemIds(new Set());
    releaseReconcile({ status: "rejected", revision: "rev-1" });
    expect(await unconfirmedFlow).toBe("ignored");

    // Guard by request ID is preserved if the item returns or the panel remounts.
    controller2.setActiveItemIds(new Set(["hi1"]));
    const preserved = controller2.getState("hi1");
    expect(preserved?.status).toBe("unconfirmed");
    if (preserved?.status === "unconfirmed") {
      expect(preserved.reconciling).toBe(false);
    }
    expect(await controller2.submit("hi1", "reject", "rev-1")).toBe("ignored");
    controller.dispose();
    controller2.dispose();
  });

  it("persists unconfirmed guard when submit reply is lost or unconfirmed while item is absent, suppressing auto-reconcile until it returns", async () => {
    const store = getDefaultApprovalDecisionStore();
    let rejectLost: (err: Error) => void = () => {};
    let resolveUnconfirmed: (val: unknown) => void = () => {};
    const attempts = new Map<string, string>();
    const reconcileSpy = vi.fn(
      async (id: string, ctx: { attemptId: string; decision: ApprovalDecision; revision?: string }) => ({
        status: "confirmed",
        decision: ctx.decision,
        attemptId: attempts.get(id),
        revision: ctx.revision,
      }),
    );

    const controller = createDecisionController({
      store,
      activeItemIds: new Set(["crit1", "hi1"]),
      onDecision: (id, _decision, meta) => {
        attempts.set(id, meta.attemptId);
        if (id === "crit1") {
          return new Promise((_resolve, reject) => {
            rejectLost = reject;
          });
        }
        return new Promise((resolve) => {
          resolveUnconfirmed = resolve;
        });
      },
      reconcileDecision: reconcileSpy,
    });

    const pendingLost = controller.submit("crit1", "approve", "rev-1");
    const pendingExplicit = controller.submit("hi1", "reject", "rev-1");

    // Both items disappear from activeItemIds before their submit replies arrive.
    controller.setActiveItemIds(new Set());
    rejectLost(new Error("socket closed while absent"));
    resolveUnconfirmed({ status: "unconfirmed", attemptId: attempts.get("hi1"), revision: "rev-1" });

    expect(await pendingLost).toBe("unconfirmed");
    expect(await pendingExplicit).toBe("unconfirmed");
    // Automatic reconciliation is suppressed while items are absent.
    expect(reconcileSpy).not.toHaveBeenCalled();

    // Unconfirmed state + attemptId are persisted in the shared store.
    expect(store.states.get("crit1")).toEqual({
      status: "unconfirmed",
      decision: "approve",
      attemptId: attempts.get("crit1"),
      revision: "rev-1",
      reconciling: false,
    });
    expect(store.states.get("hi1")).toEqual({
      status: "unconfirmed",
      decision: "reject",
      attemptId: attempts.get("hi1"),
      revision: "rev-1",
      reconciling: false,
    });

    // When "crit1" reappears later, Approve/Reject remain blocked behind "Check status".
    controller.setActiveItemIds(new Set(["crit1"]));
    expect(await controller.submit("crit1", "approve", "rev-1")).toBe("ignored");
    expect(await controller.submit("crit1", "reject", "rev-1")).toBe("ignored");

    const html = view({
      items: SAMPLE.slice(0, 1),
      pendingIds: controller.getSnapshot().pendingIds,
      itemStates: controller.getSnapshot().states,
      canReconcile: true,
    });
    expect(html).toContain(CHECK_STATUS_LABEL);
    expect(html).toContain('data-action="reconcile"');
    expect(html).not.toContain('data-decision="approve"');
    expect(html).not.toContain('data-decision="reject"');

    // Manual "Check status" reconciles using the persisted attemptId.
    expect(await controller.reconcile("crit1")).toBe("confirmed");
    expect(reconcileSpy).toHaveBeenCalledTimes(1);
    expect(reconcileSpy).toHaveBeenCalledWith("crit1", {
      attemptId: attempts.get("crit1"),
      decision: "approve",
      revision: "rev-1",
    });
    controller.dispose();
  });

  it("rejects whitespace-padded attemptId in reconcile and submit responses as a mismatch (fails closed)", async () => {
    expect(
      normalizeReconcileResponse(
        { status: "confirmed", decision: "approve", attemptId: " attempt-1 ", revision: "rev-1" },
        "attempt-1",
        "rev-1",
      ),
    ).toEqual({ status: "unconfirmed", attemptId: "attempt-1", revision: "rev-1" });
    expect(
      normalizeReconcileResponse(
        { status: "rejected", attemptId: " attempt-1 ", revision: "rev-1" },
        "attempt-1",
        "rev-1",
      ),
    ).toEqual({ status: "unconfirmed", attemptId: "attempt-1", revision: "rev-1" });
    expect(
      normalizeReconcileResponse(
        { status: "pending", attemptId: "\tattempt-1\n", revision: "rev-1" },
        "attempt-1",
        "rev-1",
      ),
    ).toEqual({ status: "unconfirmed", attemptId: "attempt-1", revision: "rev-1" });
    expect(
      normalizeSubmitResponse(
        { status: "confirmed", decision: "approve", attemptId: " attempt-1 ", revision: "rev-1" },
        "approve",
        "attempt-1",
        "rev-1",
      ),
    ).toEqual({ status: "unconfirmed", attemptId: "attempt-1", revision: "rev-1" });

    let capturedAttemptId = "";
    let reconcileMode: "padded-rejected" | "padded-confirmed" | "exact-confirmed" = "padded-rejected";
    const controller = createDecisionController({
      onDecision: async (_id, _decision, meta) => {
        capturedAttemptId = meta.attemptId;
        throw new Error("reply dropped");
      },
      reconcileDecision: async (_id, ctx) => {
        if (reconcileMode === "padded-rejected") {
          return { status: "rejected", attemptId: ` ${ctx.attemptId} `, revision: ctx.revision };
        }
        if (reconcileMode === "padded-confirmed") {
          return { status: "confirmed", decision: "approve", attemptId: ` ${ctx.attemptId} `, revision: ctx.revision };
        }
        return { status: "confirmed", decision: "approve", attemptId: ctx.attemptId, revision: ctx.revision };
      },
    });

    // Reconcile returns whitespace-padded attemptId with "rejected" -> must NOT reopen Approve/Reject.
    expect(await controller.submit("crit1", "approve", "rev-1")).toBe("unconfirmed");
    expect(controller.getState("crit1")).toEqual({
      status: "unconfirmed",
      decision: "approve",
      attemptId: capturedAttemptId,
      revision: "rev-1",
      reconciling: false,
    });
    expect(await controller.submit("crit1", "reject", "rev-1")).toBe("ignored");

    // Reconcile returns whitespace-padded attemptId with "confirmed" -> must also fail closed.
    reconcileMode = "padded-confirmed";
    expect(await controller.reconcile("crit1")).toBe("unconfirmed");
    expect(controller.getState("crit1")?.status).toBe("unconfirmed");

    // Exact attemptId matches and confirms cleanly.
    reconcileMode = "exact-confirmed";
    expect(await controller.reconcile("crit1")).toBe("confirmed");
    expect(controller.getState("crit1")).toEqual({
      status: "confirmed",
      decision: "approve",
      attemptId: capturedAttemptId,
      revision: "rev-1",
    });
    controller.dispose();
  });
});

describe("request revision binding", () => {
  afterEach(() => {
    resetApprovalDecisionStoreForTests();
  });

  it("validates revision tokens and fails closed on malformed revision fields", () => {
    expect(isValidRevision("rev-1")).toBe(true);
    expect(isValidRevision("")).toBe(false);
    expect(isValidRevision(" rev-1 ")).toBe(false);
    expect(isValidRevision("rev\n1")).toBe(false);
    expect(isValidRevision("r".repeat(65))).toBe(false);
    expect(isValidRevision(42)).toBe(false);
    expect(isValidRevision(null)).toBe(false);

    // Valid revision is preserved verbatim; omitted revision yields undefined revision on the normalized item.
    expect(normalizeApprovalRequest(raw({ revision: "rev-A" }))?.revision).toBe("rev-A");
    expect(normalizeApprovalRequest(raw({ revision: undefined }))?.revision).toBeUndefined();

    // Present-but-malformed revision drops the request (fail closed).
    for (const badRevision of ["", " rev-A", "rev-A ", "rev\u0007A", 123, null, {}]) {
      expect(normalizeApprovalRequest(raw({ revision: badRevision }))).toBeNull();
    }
  });

  it("rejects stale submission on revision A after host replaces A -> B (0 decisions against B), surfaces B, then records 1 decision against B", async () => {
    const reqA = raw({
      id: "a1",
      revision: "rev-A",
      title: "Deploy staging v1",
      summary: "Ship commit aaa111 to staging",
    });
    const reqB = raw({
      id: "a1",
      revision: "rev-B",
      title: "Deploy production v2",
      summary: "Ship commit bbb222 to production",
    });

    const host = createRevisionBoundApprovalHost([reqA]);
    const submittedMeta: Array<{ id: string; decision: ApprovalDecision; revision?: string; attemptId: string }> = [];

    const controller = createDecisionController({
      onDecision: async (id, decision, meta) => {
        submittedMeta.push({ id, decision, revision: meta.revision, attemptId: meta.attemptId });
        return host.submitDecision(id, decision, meta);
      },
      reconcileDecision: host.lookupDecision,
    });

    // 1. Display revision A to the operator.
    const initialItems = host.listPending();
    expect(initialItems).toHaveLength(1);
    expect(initialItems[0].revision).toBe("rev-A");
    const htmlA = view({
      items: initialItems,
      pendingIds: controller.getSnapshot().pendingIds,
      itemStates: controller.getSnapshot().states,
      canReconcile: true,
    });
    expect(htmlA).toContain('data-revision="rev-A"');
    expect(htmlA).toContain("Deploy staging v1");
    expect(htmlA).toContain('data-decision="approve"');

    // 2. Host replaces request under the same id from revision A -> revision B.
    expect(host.upsertPending(reqB)?.revision).toBe("rev-B");

    // 3. Operator submits decision for the revision A they saw -> stale outcome, 0 decisions recorded against B.
    const outcomeA = await controller.submit("a1", "approve", "rev-A");
    expect(outcomeA).toBe("stale");
    expect(host.getRecordedDecisions()).toHaveLength(0);
    expect(submittedMeta).toHaveLength(1);
    expect(submittedMeta[0].revision).toBe("rev-A");
    expect(controller.getState("a1")).toEqual({
      status: "stale",
      attemptId: submittedMeta[0].attemptId,
      revision: "rev-A",
      currentRevision: "rev-B",
    });

    // Re-submitting the known-stale revision A is blocked; unrefreshed view locks actions on A.
    expect(await controller.submit("a1", "approve", "rev-A")).toBe("ignored");
    const htmlStillA = view({
      items: initialItems,
      pendingIds: controller.getSnapshot().pendingIds,
      itemStates: controller.getSnapshot().states,
      canReconcile: true,
    });
    expect(htmlStillA).toContain(DECISION_STALE_NOTICE);
    expect(htmlStillA).toContain('data-outcome="stale"');
    expect((htmlStillA.match(/disabled=""/g) ?? []).length).toBe(2);

    // 4. Surface revised request B for a fresh operator decision (stale alert visible, buttons enabled for B).
    const revisedItems = host.listPending();
    expect(revisedItems).toHaveLength(1);
    expect(revisedItems[0].revision).toBe("rev-B");
    const htmlB = view({
      items: revisedItems,
      pendingIds: controller.getSnapshot().pendingIds,
      itemStates: controller.getSnapshot().states,
      canReconcile: true,
    });
    expect(htmlB).toContain('data-revision="rev-B"');
    expect(htmlB).toContain("Deploy production v2");
    expect(htmlB).toContain("Ship commit bbb222 to production");
    expect(htmlB).toContain(DECISION_STALE_NOTICE);
    expect(htmlB).toContain('data-outcome="stale"');
    expect(htmlB).toContain('data-decision="approve"');
    expect(htmlB).not.toContain('disabled=""');

    // 5. Operator reviews B and submits B -> exactly 1 recorded decision against B.
    const outcomeB = await controller.submit("a1", "approve", "rev-B");
    expect(outcomeB).toBe("confirmed");
    expect(submittedMeta).toHaveLength(2);
    expect(submittedMeta[1].revision).toBe("rev-B");
    expect(host.getRecordedDecisions()).toEqual([
      {
        id: "a1",
        revision: "rev-B",
        attemptId: submittedMeta[1].attemptId,
        decision: "approve",
      },
    ]);
    expect(controller.getState("a1")).toEqual({
      status: "confirmed",
      decision: "approve",
      attemptId: submittedMeta[1].attemptId,
      revision: "rev-B",
    });

    const htmlConfirmedB = view({
      items: revisedItems,
      pendingIds: controller.getSnapshot().pendingIds,
      itemStates: controller.getSnapshot().states,
      canReconcile: true,
    });
    expect(htmlConfirmedB).toContain("Approved");
    expect(htmlConfirmedB).toContain('data-outcome="confirmed"');
    controller.dispose();
  });

  it("reconciles lost-reply replay strictly on (id, revision, attempt) and never mis-attributes across revisions", async () => {
    const reqA = raw({ id: "a1", revision: "rev-A", title: "Rotate staging key" });
    const reqB = raw({ id: "a1", revision: "rev-B", title: "Rotate prod key" });
    const host = createRevisionBoundApprovalHost([reqA]);

    const lookupCalls: Array<{ id: string; attemptId: string; revision?: string }> = [];
    let dropAfterCommit = true;
    let dropBeforeCommit = false;

    const controller = createDecisionController({
      onDecision: async (id, decision, meta) => {
        if (dropBeforeCommit) {
          throw new Error("network unreachable before host received request");
        }
        const res = await host.submitDecision(id, decision, meta);
        if (dropAfterCommit) {
          throw new Error("connection reset after host commit");
        }
        return res;
      },
      reconcileDecision: async (id, ctx) => {
        lookupCalls.push({ id, attemptId: ctx.attemptId, revision: ctx.revision });
        return host.lookupDecision(id, ctx);
      },
    });

    // 1. Lost reply after host commits rev-A -> reconciles on exact (a1, rev-A, attempt1).
    expect(await controller.submit("a1", "approve", "rev-A")).toBe("confirmed");
    expect(lookupCalls).toHaveLength(1);
    expect(lookupCalls[0].id).toBe("a1");
    expect(lookupCalls[0].revision).toBe("rev-A");
    expect(host.getRecordedDecisions()).toHaveLength(1);
    expect(host.getRecordedDecisions()[0].revision).toBe("rev-A");
    const attemptA = lookupCalls[0].attemptId;

    // Direct lookup with wrong revision or wrong attemptId never falsely confirms.
    expect(
      host.lookupDecision("a1", { attemptId: attemptA, decision: "approve", revision: "rev-B" }),
    ).toEqual({ status: "rejected", attemptId: attemptA, revision: "rev-B" });
    expect(
      host.lookupDecision("a1", { attemptId: "wrong-attempt", decision: "approve", revision: "rev-A" }),
    ).toEqual({ status: "rejected", attemptId: "wrong-attempt", revision: "rev-A" });

    // 2. Host introduces rev-B under the same id.
    expect(host.upsertPending(reqB)?.revision).toBe("rev-B");

    // View rendering rev-B must NOT display rev-A's "Approved" state on rev-B.
    const htmlRevB = view({
      items: host.listPending(),
      pendingIds: controller.getSnapshot().pendingIds,
      itemStates: controller.getSnapshot().states,
      canReconcile: true,
    });
    expect(htmlRevB).toContain('data-revision="rev-B"');
    expect(htmlRevB).toContain('data-decision="approve"');
    expect(htmlRevB).not.toContain('data-outcome="confirmed"');

    // 3. Submit rev-B, reply lost BEFORE host commits -> must NOT falsely reconcile to rev-A's approval!
    dropAfterCommit = false;
    dropBeforeCommit = true;
    expect(await controller.submit("a1", "reject", "rev-B")).toBe("rejected");
    expect(lookupCalls).toHaveLength(2);
    expect(lookupCalls[1].revision).toBe("rev-B");
    // Only rev-A's decision exists; 0 decisions recorded for rev-B.
    expect(host.getRecordedDecisions().filter((d) => d.revision === "rev-B")).toHaveLength(0);

    // 4. Now test lost reply on rev-A when host replaces A -> B before commit -> reconciles to stale.
    const host2 = createRevisionBoundApprovalHost([reqA]);
    const controller2 = createDecisionController({
      onDecision: async () => {
        host2.upsertPending(reqB);
        throw new Error("dropped before commit");
      },
      reconcileDecision: host2.lookupDecision,
    });
    expect(await controller2.submit("a1", "approve", "rev-A")).toBe("stale");
    expect(host2.getRecordedDecisions()).toHaveLength(0);
    expect(controller2.getState("a1")?.status).toBe("stale");

    controller.dispose();
    controller2.dispose();
  });

  it("fails closed on missing or mismatched revision in revision-aware adapters and response normalizers", () => {
    const host = createRevisionBoundApprovalHost([raw({ id: "a1", revision: "rev-A" })]);

    // Revision-aware host rejects revisionless pending inserts, submissions, and lookups.
    expect(host.upsertPending(raw({ id: "no-rev", revision: undefined }))).toBeNull();
    expect(host.submitDecision("a1", "approve", { attemptId: "att-1" })).toEqual({
      status: "rejected",
      attemptId: "att-1",
    });
    expect(host.getRecordedDecisions()).toHaveLength(0);
    expect(host.lookupDecision("a1", { attemptId: "att-1", decision: "approve" })).toEqual({
      status: "unconfirmed",
      attemptId: "att-1",
    });

    // Normalizers fail closed to unconfirmed on mismatched or whitespace-padded revisions.
    expect(
      normalizeSubmitResponse(
        { status: "confirmed", decision: "approve", attemptId: "att-1", revision: "rev-B" },
        "approve",
        "att-1",
        "rev-A",
      ),
    ).toEqual({ status: "unconfirmed", attemptId: "att-1", revision: "rev-A" });
    expect(
      normalizeSubmitResponse(
        { status: "confirmed", decision: "approve", attemptId: "att-1", revision: " rev-A " },
        "approve",
        "att-1",
        "rev-A",
      ),
    ).toEqual({ status: "unconfirmed", attemptId: "att-1", revision: "rev-A" });
    expect(
      normalizeReconcileResponse(
        { status: "confirmed", decision: "approve", attemptId: "att-1", revision: "rev-B" },
        "att-1",
        "rev-A",
      ),
    ).toEqual({ status: "unconfirmed", attemptId: "att-1", revision: "rev-A" });
    expect(
      normalizeReconcileResponse(
        { status: "stale", attemptId: "att-1", revision: "rev-A", currentRevision: "rev-B" },
        "att-1",
        "rev-A",
      ),
    ).toEqual({ status: "stale", attemptId: "att-1", revision: "rev-A", currentRevision: "rev-B" });
  });

  it("fails closed on revisionless requests at the submission boundary (onDecision never called, actions disabled)", async () => {
    const onDecision = vi.fn(async (_id: string, decision: ApprovalDecision, meta: { attemptId: string; revision?: string }) => ({
      status: "confirmed",
      decision,
      attemptId: meta.attemptId,
      revision: meta.revision,
    }));
    const controller = createDecisionController({ onDecision });

    // Missing or malformed revision is ignored before onDecision is ever invoked.
    expect(await controller.submit("a1", "approve")).toBe("ignored");
    expect(await controller.submit("a1", "approve", undefined)).toBe("ignored");
    expect(await controller.submit("a1", "approve", "")).toBe("ignored");
    expect(await controller.submit("a1", "approve", " rev-A ")).toBe("ignored");
    expect(onDecision).not.toHaveBeenCalled();
    expect(controller.getState("a1")).toBeUndefined();

    // Panel view disables Approve/Reject for a revisionless request even when canDecide is true.
    const revisionless = normalizeApprovalRequests([raw({ id: "no-rev", revision: undefined })]);
    expect(revisionless).toHaveLength(1);
    expect(revisionless![0].revision).toBeUndefined();
    const html = view({ items: revisionless, canDecide: true });
    expect((html.match(/disabled=""/g) ?? []).length).toBe(2);

    controller.dispose();
  });

  it("does not settle submit or reconcile on incomplete/void host replies missing matching revision or attemptId", async () => {
    // Void submit reply must NOT settle a revision-bound submission.
    expect(normalizeSubmitResponse(undefined, "approve", "att-1", "rev-A")).toEqual({
      status: "unconfirmed",
      attemptId: "att-1",
      revision: "rev-A",
    });
    // Bare { status: "confirmed", decision: "approve" } without revision must NOT settle submit.
    expect(normalizeSubmitResponse({ status: "confirmed", decision: "approve" }, "approve", "att-1", "rev-A")).toEqual({
      status: "unconfirmed",
      attemptId: "att-1",
      revision: "rev-A",
    });
    // Bare { status: "confirmed", decision: "approve" } without matching revision AND attemptId must NOT settle reconcile.
    expect(normalizeReconcileResponse({ status: "confirmed", decision: "approve" }, "att-1", "rev-A")).toEqual({
      status: "unconfirmed",
      attemptId: "att-1",
      revision: "rev-A",
    });
    expect(
      normalizeReconcileResponse({ status: "confirmed", decision: "approve", revision: "rev-A" }, "att-1", "rev-A"),
    ).toEqual({
      status: "unconfirmed",
      attemptId: "att-1",
      revision: "rev-A",
    });
    expect(
      normalizeReconcileResponse({ status: "confirmed", decision: "approve", attemptId: "att-1" }, "att-1", "rev-A"),
    ).toEqual({
      status: "unconfirmed",
      attemptId: "att-1",
      revision: "rev-A",
    });

    // End-to-end controller test: bare confirmed reply on submit + bare confirmed reply on reconcile both stay unconfirmed.
    let reconcileReply: Record<string, unknown> = { status: "confirmed", decision: "approve" };
    const controller = createDecisionController({
      onDecision: async () => ({ status: "confirmed", decision: "approve" }),
      reconcileDecision: async () => reconcileReply,
    });

    expect(await controller.submit("a1", "approve", "rev-A")).toBe("unconfirmed");
    const state = controller.getState("a1");
    expect(state?.status).toBe("unconfirmed");
    const attemptId = state?.status === "unconfirmed" ? state.attemptId : "";

    // Missing attemptId still stays unconfirmed.
    reconcileReply = { status: "confirmed", decision: "approve", revision: "rev-A" };
    expect(await controller.reconcile("a1")).toBe("unconfirmed");

    // Missing revision still stays unconfirmed.
    reconcileReply = { status: "confirmed", decision: "approve", attemptId };
    expect(await controller.reconcile("a1")).toBe("unconfirmed");

    // Echoing BOTH matching attemptId and revision settles cleanly.
    reconcileReply = { status: "confirmed", decision: "approve", attemptId, revision: "rev-A" };
    expect(await controller.reconcile("a1")).toBe("confirmed");
    expect(controller.getState("a1")).toEqual({
      status: "confirmed",
      decision: "approve",
      attemptId,
      revision: "rev-A",
    });
    controller.dispose();
  });

  it("never carries over confirmed or rejected state when either outcome or item revision is missing", () => {
    const revBItem = normalizeApprovalRequests([raw({ id: "a1", revision: "rev-B" })]) as ApprovalRequest[];
    const revisionlessItem = normalizeApprovalRequests([raw({ id: "a1", revision: undefined })]) as ApprovalRequest[];

    // Prior confirmed outcome on a revisionless row must NOT carry over to rev-B.
    const confirmedRevisionless = new Map<string, ItemDecisionState>([
      ["a1", { status: "confirmed", decision: "approve", attemptId: "a1:1" }],
    ]);
    const htmlConfirmedToRevB = view({ items: revBItem, itemStates: confirmedRevisionless });
    expect(htmlConfirmedToRevB).not.toContain('data-outcome="confirmed"');
    expect(htmlConfirmedToRevB).toContain('data-decision="approve"');
    expect(htmlConfirmedToRevB).not.toContain('disabled=""');

    // Prior rejected outcome on a revisionless row must NOT carry over to rev-B.
    const rejectedRevisionless = new Map<string, ItemDecisionState>([
      ["a1", { status: "rejected", attemptId: "a1:1" }],
    ]);
    const htmlRejectedToRevB = view({ items: revBItem, itemStates: rejectedRevisionless });
    expect(htmlRejectedToRevB).not.toContain('data-outcome="rejected"');
    expect(htmlRejectedToRevB).not.toContain(DECISION_ERROR_NOTICE);

    // Revision-bound confirmed outcome must NOT carry over to a revisionless item either.
    const confirmedRevA = new Map<string, ItemDecisionState>([
      ["a1", { status: "confirmed", decision: "approve", attemptId: "a1:1", revision: "rev-A" }],
    ]);
    const htmlRevAToRevisionless = view({ items: revisionlessItem, itemStates: confirmedRevA });
    expect(htmlRevAToRevisionless).not.toContain('data-outcome="confirmed"');
    expect(htmlRevAToRevisionless).toContain('data-decision="approve"');
    expect((htmlRevAToRevisionless.match(/disabled=""/g) ?? []).length).toBe(2);
  });

  it("rejects submit replies missing attemptId and keeps item unconfirmed instead of confirming or reopening", async () => {
    expect(
      normalizeSubmitResponse({ status: "confirmed", decision: "approve", revision: "rev-A" }, "approve", "att-1", "rev-A"),
    ).toEqual({
      status: "unconfirmed",
      attemptId: "att-1",
      revision: "rev-A",
    });
    expect(
      normalizeSubmitResponse({ status: "rejected", revision: "rev-A" }, "approve", "att-1", "rev-A"),
    ).toEqual({
      status: "unconfirmed",
      attemptId: "att-1",
      revision: "rev-A",
    });
    expect(
      normalizeSubmitResponse(
        { status: "stale", revision: "rev-A", currentRevision: "rev-B" },
        "approve",
        "att-1",
        "rev-A",
      ),
    ).toEqual({
      status: "unconfirmed",
      attemptId: "att-1",
      revision: "rev-A",
    });

    // End-to-end: submit reply missing attemptId stays unconfirmed and blocks reopening/duplicate submit.
    const controllerRejectNoAttempt = createDecisionController({
      onDecision: async () => ({ status: "rejected", revision: "rev-A" }),
    });
    expect(await controllerRejectNoAttempt.submit("a1", "approve", "rev-A")).toBe("unconfirmed");
    expect(controllerRejectNoAttempt.getState("a1")?.status).toBe("unconfirmed");
    expect(await controllerRejectNoAttempt.submit("a1", "reject", "rev-A")).toBe("ignored");
    controllerRejectNoAttempt.dispose();

    const controllerConfirmNoAttempt = createDecisionController({
      onDecision: async () => ({ status: "confirmed", decision: "approve", revision: "rev-A" }),
    });
    expect(await controllerConfirmNoAttempt.submit("a1", "approve", "rev-A")).toBe("unconfirmed");
    expect(controllerConfirmNoAttempt.getState("a1")?.status).toBe("unconfirmed");
    controllerConfirmNoAttempt.dispose();
  });

  it("rejects confirmed submit replies missing an explicit valid decision", async () => {
    expect(
      normalizeSubmitResponse({ status: "confirmed", attemptId: "att-1", revision: "rev-A" }, "approve", "att-1", "rev-A"),
    ).toEqual({
      status: "unconfirmed",
      attemptId: "att-1",
      revision: "rev-A",
    });

    const controller = createDecisionController({
      onDecision: async (_id, _decision, meta) => ({
        status: "confirmed",
        attemptId: meta.attemptId,
        revision: meta.revision,
      }),
    });
    expect(await controller.submit("a1", "approve", "rev-A")).toBe("unconfirmed");
    expect(controller.getState("a1")?.status).toBe("unconfirmed");
    expect(await controller.submit("a1", "approve", "rev-A")).toBe("ignored");
    controller.dispose();
  });

  it("does not let legacy decided or failedIds hide controls or show stale errors on a newer or missing revision", () => {
    const revBItem = normalizeApprovalRequests([raw({ id: "a1", revision: "rev-B" })]) as ApprovalRequest[];
    const revisionlessItem = normalizeApprovalRequests([raw({ id: "a1", revision: undefined })]) as ApprovalRequest[];
    const legacyDecided = new Map<string, ApprovalDecision>([["a1", "approve"]]);
    const legacyFailed = new Set<string>(["a1"]);

    // When itemStates tracks a prior revision (rev-A), legacy decided/failedIds must NOT apply to rev-B.
    const priorConfirmed = new Map<string, ItemDecisionState>([
      ["a1", { status: "confirmed", decision: "approve", attemptId: "a1:1", revision: "rev-A" }],
    ]);
    const htmlNewerRevDecided = view({
      items: revBItem,
      itemStates: priorConfirmed,
      decided: legacyDecided,
      failedIds: legacyFailed,
    });
    expect(htmlNewerRevDecided).not.toContain('data-outcome="confirmed"');
    expect(htmlNewerRevDecided).not.toContain('data-outcome="rejected"');
    expect(htmlNewerRevDecided).not.toContain(DECISION_ERROR_NOTICE);
    expect(htmlNewerRevDecided).toContain('data-decision="approve"');
    expect(htmlNewerRevDecided).toContain('data-decision="reject"');
    expect(htmlNewerRevDecided).not.toContain('disabled=""');

    // When itemStates is provided (even empty), unrevisioned legacy decided/failedIds must NOT override.
    const htmlWithEmptyStates = view({
      items: revBItem,
      itemStates: new Map(),
      decided: legacyDecided,
      failedIds: legacyFailed,
    });
    expect(htmlWithEmptyStates).not.toContain('data-outcome="confirmed"');
    expect(htmlWithEmptyStates).not.toContain('data-outcome="rejected"');
    expect(htmlWithEmptyStates).not.toContain(DECISION_ERROR_NOTICE);
    expect(htmlWithEmptyStates).toContain('data-decision="approve"');
    expect(htmlWithEmptyStates).not.toContain('disabled=""');

    // When itemStates is omitted on a valid newer revision (rev-B), unrevisioned legacy decided/failedIds must NOT apply.
    const htmlOmittedStatesDecided = view({
      items: revBItem,
      decided: legacyDecided,
    });
    expect(htmlOmittedStatesDecided).not.toContain('data-outcome="confirmed"');
    expect(htmlOmittedStatesDecided).toContain('data-decision="approve"');
    expect(htmlOmittedStatesDecided).toContain('data-decision="reject"');
    expect(htmlOmittedStatesDecided).not.toContain('disabled=""');

    const htmlOmittedStatesFailed = view({
      items: revBItem,
      failedIds: legacyFailed,
    });
    expect(htmlOmittedStatesFailed).not.toContain('data-outcome="rejected"');
    expect(htmlOmittedStatesFailed).not.toContain(DECISION_ERROR_NOTICE);
    expect(htmlOmittedStatesFailed).toContain('data-decision="approve"');
    expect(htmlOmittedStatesFailed).toContain('data-decision="reject"');
    expect(htmlOmittedStatesFailed).not.toContain('disabled=""');

    // On a missing-revision item, legacy decided/failedIds must NOT hide controls or show an error notice.
    const htmlMissingRevDecided = view({
      items: revisionlessItem,
      decided: legacyDecided,
    });
    expect(htmlMissingRevDecided).not.toContain('data-outcome="confirmed"');
    expect(htmlMissingRevDecided).toContain('data-decision="approve"');
    expect((htmlMissingRevDecided.match(/disabled=""/g) ?? []).length).toBe(2);

    const htmlMissingRevFailed = view({
      items: revisionlessItem,
      failedIds: legacyFailed,
    });
    expect(htmlMissingRevFailed).not.toContain('data-outcome="rejected"');
    expect(htmlMissingRevFailed).not.toContain(DECISION_ERROR_NOTICE);
    expect(htmlMissingRevFailed).toContain('data-decision="approve"');
    expect((htmlMissingRevFailed.match(/disabled=""/g) ?? []).length).toBe(2);
  });
});
