import { describe, expect, it } from "vitest";
import { applyFailure } from "./onboardingText";
import { NATIVE_WINDOW, OnboardingError, refusal, toOnboardingError } from "./peerOnboardingClient";
import { desiredFrom, draftFrom, draftProblems, requiredConsents, revokeDesired, toggleItem, toggleRunner } from "./setupDraft";
import { discovery, plan, REPO } from "./testFixtures";

describe("errors", () => {
  it("keeps the stage and blockers of a refusal", () => {
    const error = refusal(422, { error: "onboarding_blocked", stage: "projects", blockers: ["a", { code: "b", subject: "c" }] });
    expect(error).toMatchObject({ code: "onboarding_blocked", status: 422, stage: "projects", blockers: ["a", "b: c"] });
    expect(refusal(500, null).code).toBe("http_500");
  });

  it("names the native window only when that window refused the route", () => {
    expect(toOnboardingError({ code: "invalid_input" }, true).code).toBe(NATIVE_WINDOW);
    expect(toOnboardingError({ code: "invalid_input" }).code).toBe("invalid_input");
    expect(toOnboardingError(new TypeError("x")).code).toBe("unreachable");
  });

  it("never claims that nothing changed when no answer arrived", () => {
    expect(applyFailure(new OnboardingError("unreachable"))).toMatchObject({ unfinished: true, replan: false });
    expect(applyFailure(new OnboardingError("unreachable")).message).not.toContain("Nothing was changed");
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
    expect(revokeDesired("receive_read_only")).toMatchObject({ role: "local_only", incoming: { allow: false } });
    expect(revokeDesired("send_and_receive").role).toBe("send_only");
  });
});
