// A dry run from this computer to a linked one. It asks the receiver and never starts work.
import { useRef, useState } from "react";
import type { OnboardingVerifyResponse, PeerReadinessView } from "../../generated/v1-contract";
import { codeText } from "./onboardingText";
import { toOnboardingError, type ParentThread, type PeerOnboardingClient } from "./peerOnboardingClient";

const MS_PER_SEC = 1_000;
const SEPARATOR = "\u0000";

/** A pass needs an answer from the receiver itself. */
export const verifyPassed = (reply: OnboardingVerifyResponse) => reply.eligible && reply.receiver_checked && !reply.launched;

interface PickProps {
  label: string;
  value: string;
  options: { value: string; text: string }[];
  onPick: (value: string) => void;
}

function Pick({ label, value, options, onPick }: PickProps) {
  return (
    <label className="ob-option-row">
      <span>{label}</span>
      <select value={value} disabled={!options.length} onChange={(event) => onPick(event.target.value)}>
        <option value="">{options.length ? "Choose…" : "None available"}</option>
        {options.map((option) => <option key={option.value} value={option.value}>{option.text}</option>)}
      </select>
    </label>
  );
}

export interface VerifyHandoffProps {
  client: PeerOnboardingClient;
  readiness: PeerReadinessView | null;
}

export function VerifyHandoff({ client, readiness }: VerifyHandoffProps) {
  const [threads, setThreads] = useState<ParentThread[] | null>(null);
  const [target, setTarget] = useState("");
  const [repo, setRepo] = useState("");
  const [runner, setRunner] = useState("");
  const [thread, setThread] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [reply, setReply] = useState<OnboardingVerifyResponse | null>(null);
  const turn = useRef(0);

  const peers = readiness?.peers ?? [];
  const peer = peers.find((entry) => entry.node_id === target);
  /** An old result must not sit beside new choices. */
  const change = (set: (value: string) => void) => (value: string) => {
    turn.current += 1;
    setBusy(false);
    setReply(null);
    setError(null);
    set(value);
  };
  const run = async (work: () => Promise<void>) => {
    const mine = ++turn.current;
    setBusy(true);
    setError(null);
    setReply(null);
    try {
      await work();
    } catch (cause) {
      if (mine === turn.current) setError(`${codeText(toOnboardingError(cause).code)}.`);
    } finally {
      if (mine === turn.current) setBusy(false);
    }
  };
  const open = () => run(async () => setThreads(await client.threads()));
  const verify = () => run(async () => {
    const mine = turn.current;
    const [provider, model] = runner.split(SEPARATOR);
    const next = await client.verify({
      dry_run: true, target_node: target, repo, parent_thread_id: thread, provider, model,
      task_kind: "research", permission_mode: "read_only",
    });
    if (mine === turn.current) setReply(next);
  });

  return (
    <section className="po-stack" aria-label="Check a handoff">
      <h4 className="ob-section-title">Check a handoff</h4>
      <p className="fms-note">Asks a linked computer whether it would accept work from here. Nothing is started.</p>
      {threads === null ? (
        <div className="po-actions"><button type="button" className="btn" disabled={busy} onClick={() => void open()}>Choose what to check</button></div>
      ) : (
        <>
          <Pick label="Computer" value={target} options={peers.map((entry) => ({ value: entry.node_id, text: `${entry.node_id} (${entry.status})` }))}
            onPick={change((value) => { setTarget(value); setRepo(""); setRunner(""); })} />
          <Pick label="Project" value={repo} onPick={change(setRepo)}
            options={(peer?.projects ?? []).filter((p) => p.repo_tag).map((p) => ({ value: p.repo_tag, text: p.name }))} />
          <Pick label="Provider and model" value={runner} onPick={change(setRunner)}
            options={(peer?.agents ?? []).flatMap((agent) => agent.models.map((model) => ({
              value: `${agent.provider}${SEPARATOR}${model}`, text: `${agent.provider} / ${model}`,
            })))} />
          <Pick label="From thread" value={thread} options={threads.map(({ id, title }) => ({ value: id, text: title }))} onPick={change(setThread)} />
          <div className="po-actions">
            <button type="button" className="btn" disabled={busy || !target || !repo || !runner || !thread} onClick={() => void verify()}>
              {busy ? "Checking…" : "Verify without starting work"}
            </button>
          </div>
        </>
      )}
      {error && <p className="banner error" role="alert">{error}</p>}
      <div role="status">
        {reply && (
          <div className={`banner${verifyPassed(reply) ? "" : " warn"}`}>
            {verifyPassed(reply)
              ? `${reply.target_node} would accept this work now. Nothing was started.`
              : `${reply.target_node} would not accept this work${reply.stage ? ` (stopped at ${reply.stage})` : ""}.`}
            {reply.launched && " The daemon reported that work was started. Check Delegates."}
            {!reply.receiver_checked && " The other computer did not confirm."}
            {reply.blockers.length > 0 && <ul className="po-list">{reply.blockers.map((code) => <li key={code}>{codeText(code)}</li>)}</ul>}
            <div className="fms-note">Checked {new Date(reply.checked_at * MS_PER_SEC).toLocaleString()}</div>
          </div>
        )}
      </div>
    </section>
  );
}
