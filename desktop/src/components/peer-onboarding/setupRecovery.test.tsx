// @vitest-environment jsdom
// Revoking, resuming and first-run cases where a wrong screen could claim or reopen access.
import { act, cleanup, fireEvent, render, renderHook, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { OnboardingDesired } from "../../generated/v1-contract";
import { OnboardingError, type PeerOnboardingClient } from "./peerOnboardingClient";
import { draftFrom } from "./setupDraft";
import { usePeerOnboarding } from "./usePeerOnboarding";
import { ReviewStep } from "./ReviewStep";
import { FirstRunSetupCard, PeerSetupSettingsCard } from "./SetUpComputerCard";
import { discovery, fakeClient, plan, receipt } from "./testFixtures";

vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => false, invoke: vi.fn(async () => undefined) }));

const INCOMING = { allow: true, senders: ["studio"], providers: ["claude"], roots: ["app"], portable: false, schedules: false };
const ACTIVE = discovery({ state: "active", role: "send_and_receive", incoming: INCOMING });
const REVOKED: OnboardingDesired = { schema_version: 1, role: "send_only", runners: [], projects: [], incoming: { allow: false } };
const REVIEW = { name: /Review changes on desk-1/ };

const click = (name: string) => fireEvent.click(screen.getByRole("button", { name }));
const clickSoon = async (name: string) => fireEvent.click(await screen.findByRole("button", { name }));
const checkedRole = () => screen.getAllByRole<HTMLInputElement>("radio").find((radio) => radio.checked)?.value;
const card = (client: PeerOnboardingClient, minimized = false) =>
  <PeerSetupSettingsCard minimized={minimized} onToggleMinimize={() => undefined} client={client} />;
const activeClient = (patch: Partial<PeerOnboardingClient> = {}) => fakeClient({ discover: vi.fn(async () => ACTIVE), ...patch });
const planner = () => vi.fn(async (desired: OnboardingDesired) => plan({ desired, audience: ["studio"] }));

/** From the first step, asks for a review and expects the revoke, not the access being stopped. */
async function expectRevokeReviewedAgain(planned: ReturnType<typeof planner>) {
  expect(checkedRole()).toBe("send_only");
  click("Next");
  await waitFor(() => expect(screen.getByRole<HTMLButtonElement>("button", { name: "Review changes" }).disabled).toBe(false));
  click("Review changes");
  await screen.findByRole("heading", REVIEW);
  expect(planned.mock.lastCall?.[0]).toEqual(REVOKED);
}

afterEach(cleanup);

describe("review and apply recovery", () => {
  it.each([
    new OnboardingError("settings_unavailable", { status: 503, stage: "capabilities" }),
    new OnboardingError("unreachable"),
  ])("keeps an unfinished attempt after a second refusal (%s)", async (first) => {
    const apply = vi.fn(async (_request: unknown) => receipt())
      .mockRejectedValueOnce(first)
      .mockRejectedValueOnce(new OnboardingError("local_session_required", { status: 403 }));
    render(card(activeClient({ apply })));
    await clickSoon("Stop incoming work");
    await clickSoon("Apply to desk-1");
    await clickSoon("Finish setup");
    await screen.findByText(/Open Orbis on the computer/);
    expect(screen.queryByText(/Nothing was changed/)).toBeNull();
    click("Finish setup");
    await screen.findByText(/Setup applied/);
    expect(apply.mock.calls[2][0]).toBe(apply.mock.calls[0][0]);
  });

  it.each([
    receipt({ state: "denied", drift: [{ code: "onboarding_incomplete" }] }),
    receipt({ state: "denied" }),
    receipt({ state: "active", drift: [{ code: "onboarding_incomplete" }] }),
  ])("keeps the revoke on an incomplete receipt %#", async (done) => {
    const apply = vi.fn(async () => done);
    const planned = planner();
    render(card(activeClient({ apply, plan: planned })));
    await clickSoon("Stop incoming work");
    await clickSoon("Apply to desk-1");
    await screen.findByRole("button", { name: "Review changes again" });
    expect(screen.queryByText(/Setup applied/)).toBeNull();
    click("Back");
    await expectRevokeReviewedAgain(planned);
  });

  it("freezes controls while the review is pending", async () => {
    let finish!: (value: ReturnType<typeof plan>) => void;
    const pending = new Promise<ReturnType<typeof plan>>((resolve) => { finish = resolve; });
    render(card(fakeClient({ plan: () => pending })));
    await clickSoon("Set up this computer");
    click("Next");
    click("Review changes");
    expect(screen.getByRole("checkbox", { name: "app" }).matches(":disabled")).toBe(true);
    await act(async () => { finish(plan()); });
    await screen.findByRole("heading", REVIEW);
  });

  it("discards a pending review if the draft changes independently", async () => {
    let finish!: (value: ReturnType<typeof plan>) => void;
    const pending = new Promise<ReturnType<typeof plan>>((resolve) => { finish = resolve; });
    const client = fakeClient({ plan: () => pending });
    const { result } = renderHook(() => usePeerOnboarding(client, false));
    act(() => { void result.current.review(REVOKED); });
    act(() => result.current.setDraft(draftFrom(ACTIVE)));
    await act(async () => { finish(plan({ desired: REVOKED })); });
    expect(result.current.busy).toBeNull();
    expect(result.current.plan).toBeNull();
    expect(client.apply).not.toHaveBeenCalled();
  });
});

describe("who can send work", () => {
  const show = (incoming: OnboardingDesired["incoming"], audience: string[]) => render(
    <ReviewStep plan={plan({ desired: { ...REVOKED, incoming }, audience })} consents={new Set()} busy={false} failure={null}
      onConsent={() => undefined} />,
  );

  it("never says a revoked computer can send work", () => {
    show({ allow: false, senders: ["studio"] }, ["studio"]);
    expect(screen.getByText(/No computer can send work here after you apply/)).toBeTruthy();
    expect(screen.queryByText(/Computers that can send work/)).toBeNull();
    expect(screen.getByText("Computers affected by this change: studio.")).toBeTruthy();
  });

  it("lists a removed sender only as affected", () => {
    show(INCOMING, ["laptop", "studio"]);
    expect(screen.getByText(/Computers that can send work after you apply: studio\./)).toBeTruthy();
    expect(screen.getByText("Computers affected by this change: laptop, studio.")).toBeTruthy();
  });
});

describe("stopping incoming work", () => {
  it("is kept after Back", async () => {
    const planned = planner();
    render(card(activeClient({ plan: planned })));
    await clickSoon("Stop incoming work");
    await screen.findByRole("heading", REVIEW);
    click("Back");
    await expectRevokeReviewedAgain(planned);
  });

  it("is kept when the first plan is refused", async () => {
    const planned = planner().mockRejectedValueOnce(new OnboardingError("local_session_required", { status: 403 }));
    render(card(activeClient({ plan: planned })));
    await clickSoon("Stop incoming work");
    await screen.findByRole("radio", { name: /^Send only/ });
    expect(screen.getByRole("alert").textContent).toContain("Open Orbis on the computer you are setting up");
    await expectRevokeReviewedAgain(planned);
  });

  it.each([
    [403, "local_session_required"],
    [409, "onboarding_plan_changed"],
    [422, "onboarding_blocked"],
  ])("is kept when apply answers %i and the person goes back", async (status, code) => {
    const planned = planner();
    render(card(activeClient({ plan: planned, apply: vi.fn(async () => { throw new OnboardingError(code, { status }); }) })));
    await clickSoon("Stop incoming work");
    await clickSoon("Apply to desk-1");
    await screen.findByRole("alert");
    click("Back");
    await expectRevokeReviewedAgain(planned);
  });

  it("is kept when reviewing again fails", async () => {
    const planned = planner();
    render(card(activeClient({
      plan: planned, apply: vi.fn(async () => { throw new OnboardingError("onboarding_plan_changed", { status: 409 }); }),
    })));
    await clickSoon("Stop incoming work");
    await clickSoon("Apply to desk-1");
    planned.mockRejectedValueOnce(new OnboardingError("unreachable"));
    await clickSoon("Review changes again");
    await screen.findByRole("radio", { name: /^Send only/ });
    await expectRevokeReviewedAgain(planned);
  });

  it("is kept when the card is collapsed during review", async () => {
    const planned = planner();
    const client = activeClient({ plan: planned });
    const view = render(card(client));
    await clickSoon("Stop incoming work");
    await screen.findByRole("heading", REVIEW);
    view.rerender(card(client, true));
    view.rerender(card(client));
    await clickSoon("Resume setup");
    click("Back");
    await expectRevokeReviewedAgain(planned);
  });
});

describe("a setup replaced by a newer one", () => {
  const replaced = () => receipt({ drift: [{ code: "policy_superseded" }] });

  it.each([true, false])("keeps the Apply receipt across collapse (superseded: %s)", async (superseded) => {
    let finish!: (value: ReturnType<typeof receipt>) => void;
    const pending = new Promise<ReturnType<typeof receipt>>((resolve) => { finish = resolve; });
    const apply = vi.fn(() => pending);
    const client = activeClient({ apply });
    const view = render(card(client));
    await clickSoon("Stop incoming work");
    await clickSoon("Apply to desk-1");
    view.rerender(card(client, true));
    if (!superseded) view.rerender(card(client));
    await act(async () => { finish(superseded ? replaced() : receipt()); });
    if (superseded) view.rerender(card(client));
    await screen.findByText(superseded ? /A newer setup replaced this one/ : /Setup applied on desk-1/);
    expect(screen.queryByRole("button", { name: "Resume setup" })).toBeNull();
    expect(apply).toHaveBeenCalledTimes(1);
  });

  it("blocks review until rediscovery succeeds after replacement", async () => {
    const discover = vi.fn(async () => discovery({ state: "active", role: "peer_only" }))
      .mockResolvedValueOnce(ACTIVE)
      .mockRejectedValueOnce(new OnboardingError("unreachable"));
    const client = activeClient({ discover, apply: vi.fn(async () => replaced()) });
    render(card(client));
    await clickSoon("Stop incoming work");
    await clickSoon("Apply to desk-1");
    await screen.findByRole("button", { name: "Retry" });
    expect(screen.getByText(/A newer setup replaced this one/)).toBeTruthy();
    expect(screen.queryByRole("radio")).toBeNull();
    expect(screen.queryByRole("button", { name: /Next|Review changes|Resume setup/ })).toBeNull();
    click("Retry");
    await screen.findByRole("radio", { name: /^Send only/ });
    expect(discover).toHaveBeenCalledTimes(3);
    expect(client.plan).toHaveBeenCalledTimes(1);
  });

  it("is not reported as applied and must be reviewed again from the current settings", async () => {
    const discover = vi.fn(async () => ACTIVE).mockResolvedValueOnce(discovery({ state: "denied", role: "receive_read_only" }));
    const apply = vi.fn(async (_request: { client_request_id: string }) => receipt())
      .mockRejectedValueOnce(new OnboardingError("settings_unavailable", { status: 503, stage: "capabilities" }))
      .mockResolvedValueOnce(replaced());
    render(card(fakeClient({ discover, apply })));
    await clickSoon("Resume setup");
    fireEvent.click(screen.getByRole("radio", { name: /^Send only/ }));
    click("Next");
    click("Review changes");
    await clickSoon("Apply to desk-1");
    await clickSoon("Finish setup");
    expect((await screen.findByText(/A newer setup replaced this one/)).getAttribute("role")).toBe("alert");
    expect(screen.queryByText(/Setup applied/)).toBeNull();
    expect(screen.queryByRole("heading", REVIEW)).toBeNull();
    expect(screen.getByRole("group", { name: "Set up desk-1" })).toBeTruthy();
    expect(discover).toHaveBeenCalledTimes(2);

    click("Next");
    await waitFor(() => expect(screen.getByRole<HTMLButtonElement>("button", { name: "Review changes" }).disabled).toBe(false));
    click("Review changes");
    await clickSoon("Apply to desk-1");
    await screen.findByText("Setup applied on desk-1.");
    expect(screen.queryByText(/A newer setup replaced this one/)).toBeNull();
    const ids = apply.mock.calls.map(([request]) => request.client_request_id);
    expect(ids[1]).toBe(ids[0]);
    expect(ids[2]).not.toBe(ids[0]);
  });

  it("drops old choices that would let others send work here", async () => {
    const now = discovery({ state: "active", role: "peer_only", incoming: { allow: false } });
    const discover = vi.fn(async () => now).mockResolvedValueOnce(discovery());
    render(card(fakeClient({ discover, apply: vi.fn(async () => replaced()) })));
    await clickSoon("Set up this computer");
    fireEvent.click(screen.getByRole("radio", { name: /^Receive read-only work/ }));
    click("Next");
    for (const name of ["claude", /Model A/, "app", "studio"]) fireEvent.click(screen.getByRole("checkbox", { name }));
    fireEvent.click(screen.getAllByRole("checkbox", { name: "claude" })[1]);
    fireEvent.click(screen.getByRole("checkbox", { name: "Read app" }));
    click("Review changes");
    await screen.findByRole("heading", REVIEW);
    for (const consent of screen.getAllByRole("checkbox")) fireEvent.click(consent);
    click("Apply to desk-1");
    await screen.findByText(/A newer setup replaced this one/);
    await waitFor(() => expect(checkedRole()).toBe("peer_only"));
  });

  it("keeps send only without restoring hidden permissions after replacement", async () => {
    const saved = discovery({ ...ACTIVE, incoming: { ...INCOMING, portable: true, schedules: true } });
    render(card(activeClient({ discover: async () => saved, apply: async () => replaced() })));
    await clickSoon("Review changes");
    fireEvent.click(screen.getByRole("radio", { name: /^Send only/ }));
    click("Next");
    click("Review changes");
    await clickSoon("Apply to desk-1");
    await screen.findByText(/A newer setup replaced this one/);
    expect(checkedRole()).toBe("send_only");
    fireEvent.click(screen.getByRole("radio", { name: /^Receive read-only work/ }));
    click("Next");
    const incoming = screen.getByRole("region", { name: "Incoming read-only work" });
    expect(incoming.querySelectorAll("input:checked")).toHaveLength(0);
    expect(incoming.querySelectorAll("input")).toHaveLength(5);
  });

  it("keeps a revoke", async () => {
    const planned = planner();
    render(card(activeClient({ plan: planned, apply: vi.fn(async () => replaced()) })));
    await clickSoon("Stop incoming work");
    await clickSoon("Apply to desk-1");
    await screen.findByText(/A newer setup replaced this one/);
    await expectRevokeReviewedAgain(planned);
  });
});

describe("first-run offer", () => {
  it("is not shown on a computer that is already set up", async () => {
    const view = render(<FirstRunSetupCard client={activeClient()} />);
    await waitFor(() => expect(view.container.childElementCount).toBe(0));
  });

  it("is still shown for an unfinished setup", async () => {
    render(<FirstRunSetupCard client={fakeClient({ discover: vi.fn(async () => discovery({ state: "denied", role: "send_only" })) })} />);
    expect(await screen.findByRole("button", { name: "Resume setup" })).toBeTruthy();
  });

  it("still shows the result of a setup finished in it", async () => {
    const discover = vi.fn(async () => ACTIVE).mockResolvedValueOnce(discovery());
    render(<FirstRunSetupCard client={fakeClient({ discover })} />);
    await clickSoon("Set up this computer");
    click("Next");
    click("Review changes");
    await clickSoon("Apply to desk-1");
    await waitFor(() => expect(screen.getByRole("button", { name: "Review changes" })).toBeTruthy());
    expect(screen.getByText("Setup applied on desk-1.")).toBeTruthy();
  });
});
