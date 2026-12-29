// Loads this computer's setup and runs plan, apply and verify. Everything is held in memory.
import { useCallback, useEffect, useRef, useState } from "react";
import type {
  OnboardingApply, OnboardingDesired, OnboardingDiscovery, OnboardingPlan, OnboardingReceipt, PeerReadinessView,
} from "../../generated/v1-contract";
import { applyFailure, codeText, setupIsActive, type ApplyFailure } from "./onboardingText";
import { toOnboardingError, type PeerOnboardingClient } from "./peerOnboardingClient";
import type { SetupDraft } from "./setupDraft";

export type Busy = "load" | "plan" | "apply" | "models" | null;

/** "superseded" means a newer setup replaced the resumed one, so nothing here may be called applied. */
export type ApplyOutcome = "applied" | "superseded" | "failed";
const SUPERSEDED = "policy_superseded";

const newRequestId = () => `setup-${crypto.randomUUID()}`;
const errorText = (error: unknown) => {
  const { code, blockers } = toOnboardingError(error);
  return [codeText(code), ...blockers.map(codeText)].join(". ");
};

export function usePeerOnboarding(client: PeerOnboardingClient, enabled: boolean) {
  const [discovery, setDiscovery] = useState<OnboardingDiscovery | null>(null);
  const [readiness, setReadiness] = useState<PeerReadinessView | null>(null);
  const [sync, setSync] = useState<string | null>(null);
  const [busy, setBusy] = useState<Busy>(null);
  const [error, setError] = useState<string | null>(null);
  const [plan, setPlan] = useState<OnboardingPlan | null>(null);
  const [failure, setFailure] = useState<ApplyFailure | null>(null);
  const [receipt, setReceipt] = useState<OnboardingReceipt | null>(null);
  const [superseded, setSuperseded] = useState(false);
  // Kept beside the plan, so collapsing the card cannot drop a revoke and fall back to the saved access.
  const [draft, updateDraft] = useState<SetupDraft | null>(null);
  // Repeating the same request is what lets the daemon resume it, so a retry must not get a new ID.
  const attempt = useRef<{ request: OnboardingApply; unfinished: boolean } | null>(null);
  const draftVersion = useRef(0);
  const setDraft = useCallback((next: SetupDraft | null) => {
    draftVersion.current += 1;
    updateDraft(next);
    setPlan(null);
    setFailure(null);
    attempt.current = null;
  }, []);
  // Each read or plan replaces the one before it. Unmounting invalidates all of them.
  const latest = useRef(0);
  const applying = useRef(false);

  const load = useCallback(async (): Promise<OnboardingDiscovery | null> => {
    const turn = ++latest.current;
    const current = () => turn === latest.current;
    setBusy("load");
    setError(null);
    // Peer health and settings sync are extra detail. Their failure must not hide the setup.
    void client.readiness().then((view) => { if (current()) setReadiness(view); }, () => { if (current()) setReadiness(null); });
    void client.syncStatus().then((status) => { if (current()) setSync(status); }, () => { if (current()) setSync(null); });
    try {
      const found = await client.discover();
      if (!current()) return null;
      setDiscovery(found);
      return found;
    } catch (cause) {
      if (current()) setError(errorText(cause));
      return null;
    } finally {
      if (current()) setBusy(null);
    }
  }, [client]);

  // eslint-disable-next-line no-restricted-syntax -- external sync: invalidate outstanding requests on unmount or client change.
  useEffect(() => () => { latest.current += 1; }, [load]);

  // eslint-disable-next-line no-restricted-syntax -- external sync: read the daemon's setup while the card is shown.
  useEffect(() => {
    // Apply owns the next refresh, even if the card closes and reopens before its receipt arrives.
    if (applying.current) return;
    if (enabled) void load();
    else latest.current += 1;
  }, [enabled, load]);

  const discardPlan = useCallback(() => {
    latest.current += 1;
    attempt.current = null;
    setPlan(null);
    setFailure(null);
    setError(null);
    setBusy(null);
  }, []);

  const review = useCallback(async (desired: OnboardingDesired): Promise<boolean> => {
    const turn = ++latest.current;
    attempt.current = null;
    const version = draftVersion.current;
    setBusy("plan");
    setPlan(null);
    setFailure(null);
    setReceipt(null);
    setSuperseded(false);
    setError(null);
    try {
      const next = await client.plan(desired);
      if (turn !== latest.current || version !== draftVersion.current) return false;
      setPlan(next);
      return true;
    } catch (cause) {
      if (turn === latest.current && version === draftVersion.current) setError(errorText(cause));
      return false;
    } finally {
      if (turn === latest.current) setBusy(null);
    }
  }, [client]);

  /** Sends the reviewed plan. Call it only after every consent is ticked. */
  const apply = useCallback(async (): Promise<ApplyOutcome> => {
    if (!plan || applying.current) return "failed";
    applying.current = true;
    const turn = ++latest.current;
    const request = attempt.current?.request ?? {
      client_request_id: newRequestId(), desired: plan.desired, plan_hash: plan.plan_hash,
    };
    const unfinished = attempt.current?.unfinished ?? false;
    attempt.current = { request, unfinished };
    setBusy("apply");
    setFailure(null);
    try {
      const done = await client.apply(request);
      if (turn !== latest.current) return "failed";
      const replaced = done.drift.some((notice) => notice.code === SUPERSEDED);
      attempt.current = null;
      if (!replaced && !setupIsActive(done)) {
        setFailure({
          message: "Setup is not finished. Review the changes again.",
          blockers: done.drift.filter(({ code }) => code !== "onboarding_incomplete").map(({ code }) => codeText(code)),
          unfinished: true, replan: true,
        });
        void load();
        return "failed";
      }
      setReceipt(replaced ? null : done);
      setSuperseded(replaced);
      if (replaced) setDiscovery(null);
      setPlan(null);
      void load();
      return replaced ? "superseded" : "applied";
    } catch (cause) {
      if (turn !== latest.current) return "failed";
      const next = applyFailure(toOnboardingError(cause), unfinished);
      attempt.current = next.replan ? null : { request, unfinished: next.unfinished };
      setFailure(next);
      setBusy(null);
      return "failed";
    } finally {
      applying.current = false;
    }
  }, [client, load, plan]);

  /** A failed refresh still re-reads the lists, so the table shows what the daemon has now. */
  const refreshModels = useCallback(async (provider: string, model?: string): Promise<void> => {
    const turn = ++latest.current;
    setBusy("models");
    let problem: string | null = null;
    try {
      await client.probe(provider, model);
    } catch (cause) {
      problem = `Models were not refreshed. ${errorText(cause)}.`;
    }
    if (turn !== latest.current) return;
    if (await load() && problem) setError(problem);
  }, [client, load]);

  return {
    discovery, readiness, sync, busy, error, plan, failure, receipt, superseded, draft,
    load, review, apply, discardPlan, refreshModels, setDraft,
  };
}

export type PeerOnboarding = ReturnType<typeof usePeerOnboarding>;
