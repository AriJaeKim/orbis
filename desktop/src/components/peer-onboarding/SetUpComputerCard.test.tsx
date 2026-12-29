// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { OnboardingError, type PeerOnboardingClient } from "./peerOnboardingClient";
import { FirstRunSetupCard, PeerSetupSettingsCard } from "./SetUpComputerCard";
import { OPT_OUT_KEY } from "./setupDraft";
import { discovery, fakeClient, plan, readiness, receipt, REPO } from "./testFixtures";

vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => false, invoke: vi.fn(async () => undefined) }));
vi.mock("./QuickConnectHandoff", () => ({ default: () => <p>Quick Connect panel</p> }));

const button = (name: string | RegExp) => screen.getByRole("button", { name });
const click = (name: string | RegExp) => fireEvent.click(button(name));
const box = (name: string | RegExp) => screen.getByRole<HTMLInputElement>("checkbox", { name });
const off = (name: string | RegExp) => (button(name) as HTMLButtonElement).disabled;
const settings = (client: PeerOnboardingClient) =>
  render(<PeerSetupSettingsCard minimized={false} onToggleMinimize={() => undefined} client={client} />);

async function toAccess(role = "Local only") {
  fireEvent.click(await screen.findByRole("button", { name: "Set up this computer" }));
  fireEvent.click(screen.getByRole("radio", { name: new RegExp(`^${role}`) }));
  click("Next");
}
async function toReview() {
  await toAccess();
  click("Review changes");
  await screen.findByRole("heading", { name: /Review changes on desk-1/ });
}

// A plain store, so every write is visible whichever storage the Node version provides.
const stored = new Map<string, string>();
const writes = vi.fn((key: string, value: string) => { stored.set(key, value); });
beforeEach(() => {
  stored.clear();
  writes.mockClear();
  vi.stubGlobal("localStorage", {
    getItem: (key: string) => stored.get(key) ?? null, setItem: writes, removeItem: (key: string) => stored.delete(key),
  });
});
afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

const ACTIVE = discovery({
  state: "active", role: "send_and_receive",
  incoming: { allow: true, senders: ["studio"], providers: ["claude"], roots: ["app"], portable: false, schedules: false },
});

describe("entry", () => {
  it("shows the daemon's host and defaults to local only without asking for anything", async () => {
    const client = fakeClient();
    settings(client);
    expect((await screen.findAllByText("desk-1")).length).toBeGreaterThan(0);
    click("Set up this computer");
    expect(screen.getByRole<HTMLInputElement>("radio", { name: /^Local only/ }).checked).toBe(true);
    expect(client.plan).not.toHaveBeenCalled();
  });

  it("does not read anything while the settings card is minimized", () => {
    const client = fakeClient();
    render(<PeerSetupSettingsCard minimized onToggleMinimize={() => undefined} client={client} />);
    expect(client.discover).not.toHaveBeenCalled();
  });

  it("keeps connection, sync, consent and capacity apart, and unknown is not zero", async () => {
    settings(fakeClient());
    const facts = await screen.findByLabelText("Health");
    await waitFor(() => expect(facts.textContent).toContain("1 of 1 linked computers online"));
    expect([...facts.querySelectorAll("dt")].map((dt) => dt.textContent)).toEqual(["Connection", "Settings sync", "Incoming work", "Capacity"]);
    expect(facts.textContent).toContain("studio: Unknown");
  });

  it("shows an offline error and recovers with Retry", async () => {
    const discover = vi.fn(async () => discovery()).mockRejectedValueOnce(new OnboardingError("unreachable"));
    settings(fakeClient({ discover }));
    expect((await screen.findByRole("alert")).textContent).toContain("did not answer");
    click("Retry");
    expect(await screen.findByRole("button", { name: "Set up this computer" })).toBeTruthy();
  });

  it("still offers setup when peer health cannot be read", async () => {
    const fail = async () => { throw new OnboardingError("unreachable"); };
    settings(fakeClient({ readiness: fail, syncStatus: fail }));
    expect(await screen.findByRole("button", { name: "Set up this computer" })).toBeTruthy();
    expect(screen.getByText(/Linked computers: unknown/)).toBeTruthy();
  });

  it("separates available runners from recent workers", async () => {
    settings(fakeClient());
    const available = await screen.findByRole("list", { name: "Available runners on studio" });
    const recent = screen.getByRole("list", { name: "Recent workers on studio" });
    expect(available.textContent).toBe("codex: model-b");
    expect(recent.textContent).toContain("gemini / model-c: completed");
  });
});

describe("wizard", () => {
  it("moves focus to each step and back to the entry when skipped", async () => {
    settings(fakeClient());
    await toAccess();
    expect(document.activeElement?.textContent).toContain("Step 2 of 3");
    click("Back");
    expect(document.activeElement?.textContent).toContain("Step 1 of 3");
    click("Skip for now");
    expect(document.activeElement).toBe(button("Set up this computer"));
  });

  it("shows unknown provider facts as unknown and hands off to Quick Connect", async () => {
    const client = fakeClient();
    settings(client);
    await toAccess();
    const cells = [...document.querySelectorAll('[data-provider="claude"] td')].map((cell) => cell.textContent);
    expect(cells.slice(1, 7)).toEqual(["Yes", "Yes", "Unknown", "No", "Yes", "No"]);
    expect(cells[7]).toContain("age unknown");
    click("Quick Connect");
    expect(await screen.findByText("Quick Connect panel")).toBeTruthy();
    click("Check again");
    await waitFor(() => expect(client.discover).toHaveBeenCalledTimes(2));
    await waitFor(() => expect(off("Refresh claude models")).toBe(false));
    click("Refresh claude models");
    await waitFor(() => expect(client.discover).toHaveBeenCalledTimes(3));
    expect(client.probe).toHaveBeenCalledWith("claude", "model-a");
  });

  it("reads the lists again and says so when a model refresh fails", async () => {
    const client = fakeClient({ probe: vi.fn(async () => { throw new OnboardingError("model_not_found", { status: 404 }); }) });
    settings(client);
    await toAccess();
    click("Refresh claude models");
    expect((await screen.findByRole("alert")).textContent).toContain("Models were not refreshed");
    expect(client.discover).toHaveBeenCalledTimes(2);
  });

  it("asks for separate, unticked permission for incoming, portable and scheduled work", async () => {
    const client = fakeClient();
    settings(client);
    await toAccess("Receive read-only work");
    click("Review changes");
    expect(screen.getByRole("alert").textContent).toContain("Choose at least one computer");
    expect(client.plan).not.toHaveBeenCalled();

    for (const name of ["claude", /Model A/, "app", "studio"]) fireEvent.click(box(name));
    fireEvent.click(within(screen.getByRole("group", { name: "Providers they may use" })).getByRole("checkbox"));
    for (const name of ["Read app", "Work without a project", "Scheduled work and failover"]) fireEvent.click(box(name));
    click("Review changes");
    await screen.findByRole("heading", { name: /Review changes on desk-1/ });
    expect(client.plan).toHaveBeenCalledWith({
      schema_version: 1, role: "receive_read_only",
      runners: [{ provider: "claude", instance: "claude-main", models: ["model-a"] }],
      projects: [{ root: "app", repo: REPO, preferred_id: "app", name: "app" }],
      incoming: { allow: true, senders: ["studio"], providers: ["claude"], roots: ["app"], portable: true, schedules: true },
    });
    const consents = screen.getAllByRole<HTMLInputElement>("checkbox");
    expect(consents).toHaveLength(3);
    expect(consents.some((consent) => consent.checked)).toBe(false);
    for (const consent of consents) {
      expect(off("Apply to desk-1")).toBe(true);
      fireEvent.click(consent);
    }
    expect(off("Apply to desk-1")).toBe(false);

    click("Back");
    click("Review changes");
    await screen.findByRole("heading", { name: /Review changes on desk-1/ });
    expect(screen.getAllByRole<HTMLInputElement>("checkbox").some((consent) => consent.checked)).toBe(false);
  });

  it("shows removals and blockers, and a blocked plan cannot be applied", async () => {
    settings(fakeClient({
      plan: vi.fn(async () => plan({
        changes: [{ action: "remove", section: "sender", value: "laptop" }], blockers: [{ code: "root_unavailable", subject: "app" }],
      })),
    }));
    await toReview();
    expect(screen.getByRole("region", { name: "Removals" }).textContent).toContain("Allowed computer: laptop");
    expect(screen.getByRole("alert").textContent).toContain("The folder is missing: app");
    expect(off("Apply to desk-1")).toBe(true);
  });
});

describe("apply", () => {
  it("sends the plan hash and a request ID, then shows the receipt", async () => {
    const client = fakeClient({ apply: vi.fn(async () => receipt({ drift: [{ code: "capability_missing" }] })) });
    settings(client);
    await toReview();
    click("Apply to desk-1");
    await waitFor(() => expect(document.activeElement?.textContent).toBe("Setup applied on desk-1."));
    expect(screen.getByText("A capability in the setup is off")).toBeTruthy();
    expect(client.apply).toHaveBeenCalledWith(expect.objectContaining({
      plan_hash: "hash-1", client_request_id: expect.stringMatching(/^setup-/), desired: expect.objectContaining({ role: "local_only" }),
    }));
  });

  it("finishes a partial apply with the same request", async () => {
    const apply = vi.fn(async (_request: unknown) => receipt())
      .mockRejectedValueOnce(new OnboardingError("settings_unavailable", { status: 503, stage: "capabilities" }));
    settings(fakeClient({ apply }));
    await toReview();
    click("Apply to desk-1");
    expect((await screen.findByRole("alert")).textContent).toContain("stopped partway");
    click("Finish setup");
    await screen.findByText("Setup applied on desk-1.");
    expect(apply.mock.calls[1][0]).toEqual(apply.mock.calls[0][0]);
  });

  it("explains a 403 and lets the person try again", async () => {
    settings(fakeClient({ apply: vi.fn(async () => { throw new OnboardingError("local_session_required", { status: 403 }); }) }));
    await toReview();
    click("Apply to desk-1");
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Open Orbis on the computer you are setting up");
    expect(alert.textContent).toContain("Nothing was changed");
    expect(button("Try again")).toBeTruthy();
  });

  it.each([
    [409, "onboarding_plan_changed"],
    [422, "onboarding_blocked"],
  ])("asks for a new review after a %i", async (status, code) => {
    const apply = vi.fn(async (_request: { client_request_id: string }) => receipt())
      .mockRejectedValueOnce(new OnboardingError(code, { status, blockers: ["project_archived: app"] }));
    const client = fakeClient({ apply });
    settings(client);
    await toReview();
    click("Apply to desk-1");
    expect((await screen.findByRole("alert")).textContent).toContain("The project is archived: app");
    click("Review changes again");
    fireEvent.click(await screen.findByRole("button", { name: "Apply to desk-1" }));
    await screen.findByText("Setup applied on desk-1.");
    expect(client.plan).toHaveBeenCalledTimes(2);
    expect(apply.mock.calls[1][0].client_request_id).not.toBe(apply.mock.calls[0][0].client_request_id);
  });

  it("offers Resume after a restart when the daemon reports an unfinished setup", async () => {
    settings(fakeClient({ discover: vi.fn(async () => discovery({ state: "denied", role: "send_only" })) }));
    fireEvent.click(await screen.findByRole("button", { name: "Resume setup" }));
    expect(screen.getByRole<HTMLInputElement>("radio", { name: /^Send only/ }).checked).toBe(true);
  });

  it("revokes incoming work through a reviewed plan and keeps sending", async () => {
    const client = fakeClient({ discover: vi.fn(async () => ACTIVE) });
    settings(client);
    fireEvent.click(await screen.findByRole("button", { name: "Stop incoming work" }));
    await screen.findByRole("heading", { name: /Review changes on desk-1/ });
    expect(client.plan).toHaveBeenCalledWith(expect.objectContaining({ role: "send_only", incoming: { allow: false } }));
    expect(client.apply).not.toHaveBeenCalled();
    click("Apply to desk-1");
    await waitFor(() => expect(client.apply).toHaveBeenCalledTimes(1));
  });
});

describe("verify", () => {
  async function verify(client: PeerOnboardingClient) {
    settings(client);
    fireEvent.click(await screen.findByRole("button", { name: "Choose what to check" }));
    const pick = async (label: string, index = 1) => {
      const select = await screen.findByLabelText<HTMLSelectElement>(label);
      fireEvent.change(select, { target: { value: select.options[index].value } });
    };
    for (const label of ["Computer", "Project", "Provider and model", "From thread"]) await pick(label);
    click("Verify without starting work");
  }

  it("runs only a read-only dry run", async () => {
    const client = fakeClient();
    await verify(client);
    expect(await screen.findByText(/studio would accept this work now. Nothing was started/)).toBeTruthy();
    expect(client.verify).toHaveBeenCalledWith({
      dry_run: true, target_node: "studio", repo: REPO, parent_thread_id: "t1", provider: "codex", model: "model-b",
      task_kind: "research", permission_mode: "read_only",
    });
  });

  it("does not pass when the receiver did not confirm", async () => {
    await verify(fakeClient({
      verify: vi.fn(async () => ({
        schema_version: 1, eligible: true, receiver_checked: false, launched: false, blockers: ["preflight_unsupported"],
        checked_at: 1, version: "1", target_node: "studio", provider: "codex", model: "model-b",
      })),
    }));
    expect(await screen.findByText(/would not accept this work/)).toBeTruthy();
    expect(screen.getByText("The computer runs a version without this check")).toBeTruthy();
  });
});

describe("first run", () => {
  it("never writes the setup or a permission to browser storage", async () => {
    render(<FirstRunSetupCard client={fakeClient({ discover: vi.fn(async () => ACTIVE), readiness: vi.fn(async () => readiness()) })} />);
    fireEvent.click(await screen.findByRole("button", { name: "Stop incoming work" }));
    fireEvent.click(await screen.findByRole("button", { name: "Apply to desk-1" }));
    await screen.findByText("Setup applied on desk-1.");
    expect(writes).not.toHaveBeenCalled();
  });

  it("stays hidden on the next launch after opting out, and can be shown again", async () => {
    const first = render(<FirstRunSetupCard client={fakeClient()} />);
    fireEvent.click(await screen.findByRole("button", { name: "Don't ask again" }));
    expect(writes.mock.calls).toEqual([[OPT_OUT_KEY, "hidden"]]);
    first.unmount();
    const client = fakeClient();
    render(<FirstRunSetupCard client={client} />);
    expect(client.discover).not.toHaveBeenCalled();
    click("Show setup");
    expect(await screen.findByRole("button", { name: "Set up this computer" })).toBeTruthy();
  });

  it("keeps Enter from submitting the form around it", async () => {
    const submit = vi.fn();
    render(<form onSubmit={submit}><FirstRunSetupCard client={fakeClient()} /></form>);
    fireEvent.click(await screen.findByRole("button", { name: "Set up this computer" }));
    expect(fireEvent.keyDown(screen.getByRole("radio", { name: /^Local only/ }), { key: "Enter" })).toBe(false);
    expect(screen.getAllByRole("button").every((el) => el.getAttribute("type") === "button")).toBe(true);
    expect(submit).not.toHaveBeenCalled();
  });
});
