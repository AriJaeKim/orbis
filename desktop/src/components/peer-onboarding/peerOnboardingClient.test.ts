import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { V1_ROUTES } from "../../generated/v1-client";
import { applyFailure, codeText } from "./onboardingText";
import { OnboardingError, peerOnboardingClient, refusal, toOnboardingError, UNSUPPORTED } from "./peerOnboardingClient";
import { desiredFrom, draftFrom, draftProblems, requiredConsents, revokeDraft, toggleItem, toggleRunner } from "./setupDraft";
import { discovery, plan, readiness, receipt, REPO } from "./testFixtures";

const tauri = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => true, invoke: tauri.invoke }));

describe("errors", () => {
  it("keeps the stage and blockers of a refusal", () => {
    const error = refusal(422, { error: "onboarding_blocked", stage: "projects", blockers: ["a", { code: "b", subject: "c" }] });
    expect(error).toMatchObject({ code: "onboarding_blocked", status: 422, stage: "projects", blockers: ["a", "b: c"] });
    expect(refusal(500, null).code).toBe("http_500");
  });

  it("tells an older daemon apart from a missing model", () => {
    expect(refusal(404, { error: { code: "not_found" } }).code).toBe(UNSUPPORTED);
    expect(refusal(404, null).code).toBe(UNSUPPORTED);
    expect(refusal(404, { error: { code: "model_not_found" } }).code).toBe("model_not_found");
    expect(codeText(UNSUPPORTED)).toContain("Update Orbis");
  });

  it("reads a failure from the window's bridge", () => {
    expect(toOnboardingError({ code: "invalid_input" }).code).toBe("invalid_input");
    expect(toOnboardingError(new TypeError("x")).code).toBe("unreachable");
  });

  it("never claims that nothing changed when no answer arrived", () => {
    expect(applyFailure(new OnboardingError("unreachable"))).toMatchObject({ unfinished: true, replan: false });
    expect(applyFailure(new OnboardingError("unreachable")).message).not.toContain("Nothing was changed");
  });
});

describe("desktop window", () => {
  const fetchSpy = vi.fn();
  beforeEach(() => {
    tauri.invoke.mockReset();
    fetchSpy.mockReset();
    vi.stubGlobal("fetch", fetchSpy);
  });
  afterEach(() => vi.unstubAllGlobals());

  it("sends every setup request through the bridge", async () => {
    const desired = plan().desired;
    const apply = { client_request_id: "setup-1", desired, plan_hash: "hash-1" };
    const verify = {
      dry_run: true, target_node: "studio", repo: REPO, parent_thread_id: "t1", provider: "claude", model: "model-a",
      task_kind: "research", permission_mode: "read_only",
    };
    const calls: [() => Promise<unknown>, unknown, object][] = [
      [() => peerOnboardingClient.discover(), discovery(), { method: "GET", route: V1_ROUTES.getOnboardingDiscover }],
      [() => peerOnboardingClient.readiness(), readiness(), { method: "GET", route: `${V1_ROUTES.getPeers}?view=readiness` }],
      [() => peerOnboardingClient.plan(desired), plan(), { method: "POST", route: V1_ROUTES.postOnboardingPlan, body: desired }],
      [() => peerOnboardingClient.apply(apply), receipt(), { method: "POST", route: V1_ROUTES.postOnboardingApply, body: apply }],
      [() => peerOnboardingClient.verify(verify), { eligible: true }, { method: "POST", route: V1_ROUTES.postOnboardingVerify, body: verify }],
      [() => peerOnboardingClient.probe("claude", "model-a"), {},
        { method: "POST", route: V1_ROUTES.postModelsProbe, body: { provider_id: "claude", model_id: "model-a" } }],
    ];
    for (const [call, reply, request] of calls) {
      tauri.invoke.mockResolvedValueOnce(reply);
      expect(await call()).toEqual(reply);
      expect(tauri.invoke).toHaveBeenLastCalledWith("daemon_panel_request", { request });
    }
    expect(fetchSpy).not.toHaveBeenCalled();
  });

  it("keeps the stage of an apply that stopped partway", async () => {
    tauri.invoke.mockResolvedValueOnce({
      onboarding_refusal: { status: 503, body: { error: { code: "settings_unavailable" }, stage: "projects", blockers: ["project_changed"] } },
    });
    const error = await peerOnboardingClient.apply({ client_request_id: "a", desired: plan().desired, plan_hash: "h" }).catch((e: unknown) => e);
    expect(error).toMatchObject({ code: "settings_unavailable", status: 503, stage: "projects", blockers: ["project_changed"] });
    expect(applyFailure(error as OnboardingError)).toMatchObject({ unfinished: true });
  });

  it("asks for an update when the daemon has no setup routes", async () => {
    tauri.invoke.mockResolvedValueOnce({ onboarding_refusal: { status: 404, body: { error: { code: "not_found" } } } });
    await expect(peerOnboardingClient.discover()).rejects.toMatchObject({ code: UNSUPPORTED, status: 404 });
  });

  it("does not claim that nothing changed when the answer could not be read", () => {
    for (const code of ["unreachable", "malformed_response", "response_too_large", "schema_mismatch"]) {
      expect(applyFailure(toOnboardingError({ code })).unfinished).toBe(true);
    }
  });
});

describe("draft", () => {
  it("infers no sharing from an unconfigured computer", () => {
    const draft = draftFrom(discovery());
    expect(draft).toEqual({ role: "local_only", runners: {}, roots: [], senders: [], providers: [], incomingRoots: [], portable: false, schedules: false });
    expect(desiredFrom(draft, discovery()).incoming).toEqual({ allow: false });
  });

  it("drops incoming choices for a role that does not receive", () => {
    const draft = { ...draftFrom(discovery()), role: "send_only" as const, senders: ["studio"], portable: true };
    expect(desiredFrom(draft, discovery()).incoming).toEqual({ allow: false });
  });

  it("withdraws a folder or runner from incoming work when it is turned off", () => {
    const draft = { ...draftFrom(discovery()), runners: { claude: ["model-a"] }, providers: ["claude"], roots: ["app"], incomingRoots: ["app"] };
    expect(toggleItem(draft, "roots", "app", false).incomingRoots).toEqual([]);
    expect(toggleRunner(draft, "claude", false).providers).toEqual([]);
  });

  it("refuses two folders of one repository", () => {
    const found = discovery({ roots: ["one", "two"].map((name) => ({ name, repo: REPO, linked_worktree: false, reasons: [] })) });
    expect(draftProblems({ ...draftFrom(found), roots: ["one", "two"] }, found)[0]).toContain("same repository");
  });

  it("asks for incoming consent even if the daemon does not list it", () => {
    const desired = { ...plan().desired, incoming: { allow: true, portable: true, schedules: false } };
    const codes = requiredConsents(plan({ desired, confirmations: [{ code: "incoming_read_only_work" }] })).map((notice) => notice.code);
    expect(codes.sort()).toEqual(["incoming_portable", "incoming_read_only_work"]);
  });

  it("revokes to a role that receives nothing", () => {
    expect(desiredFrom(revokeDraft("receive_read_only"), discovery())).toEqual({
      schema_version: 1, role: "local_only", runners: [], projects: [], incoming: { allow: false },
    });
    expect(revokeDraft("send_and_receive").role).toBe("send_only");
  });
});
