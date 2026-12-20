import { useState, type FormEvent } from "react";
import { api, isLiveTauri } from "../api";
import { getDaemonBalance, putDaemonBalancePolicy } from "../daemonPersistence";
import { bytes, reasonText, saveErrorText } from "../format";
import { SettingRow } from "../SettingsPrimitives";

function useCommand() {
  const [busy, setBusy] = useState(false);
  const [status, setStatus] = useState("");
  async function run(action: () => Promise<string>) {
    setBusy(true);
    setStatus("Working…");
    try {
      setStatus(await action());
    } catch (error) {
      setStatus(saveErrorText(error));
    } finally {
      setBusy(false);
    }
  }
  return { busy, status, run };
}

export function LocalDiagnostics() {
  const license = useCommand();
  const bundle = useCommand();
  if (!isLiveTauri()) return null;
  return (
    <article className="card">
      <h3>Desktop diagnostics</h3>
      <SettingRow label="License enforcement" description="Check the installed license and local configuration.">
        <button className="btn" disabled={license.busy} onClick={() => license.run(async () => {
          const result = await api.license();
          return [reasonText(result.mode), result.enforced ? "Enforced" : "Not enforced", reasonText(result.reason)].join(" · ");
        })}>Check license</button>
      </SettingRow>
      <p role="status">{license.status}</p>
      <SettingRow label="Diagnostics archive" description="Save a ZIP on this computer. Nothing is uploaded.">
        <button className="btn" disabled={bundle.busy} onClick={() => bundle.run(async () => {
          const result = await api.exportDiagnostics();
          return [result.folder_label + " / " + result.file_name, bytes(result.zip_bytes),
            result.included_count + " included", result.skipped_count + " skipped", result.missing_count + " missing"].join(" · ");
        })}>Export diagnostics ZIP</button>
      </SettingRow>
      <p role="status">{bundle.status}</p>
    </article>
  );
}

const MAX_PERCENT = 100;
const MAX_HEAVY_JOBS_PER_NODE = 256;
const MAX_SPREAD_PENALTY = 100;
const limits = [
  ["max_ram_pct", "RAM limit (%)", MAX_PERCENT],
  ["max_cpu_pct", "CPU limit (%)", MAX_PERCENT],
  ["max_heavy_jobs", "Heavy jobs per node", MAX_HEAVY_JOBS_PER_NODE],
  ["anti_pin_spread_penalty", "Spread penalty (points)", MAX_SPREAD_PENALTY],
] as const;
const advanced = [
  ["node_weights", "Node weights"],
  ["local_capabilities", "Local capabilities"],
  ["peers", "Peer hosts and ports"],
] as const;
type Policy = Record<string, unknown>;
function readPolicy(reply: Policy): Policy {
  const policy = reply.policy as Policy | undefined;
  if (!policy || !limits.every(([key]) => Number.isFinite(policy[key])) ||
      !advanced.every(([key]) => policy[key] != null && typeof policy[key] === "object" &&
        Array.isArray(policy[key]) === (key === "local_capabilities"))) {
    throw { code: "invalid_policy", message: "The daemon returned an incomplete delegation policy." };
  }
  return policy;
}

export function DelegationPolicy() {
  const { run, status, busy } = useCommand();
  const [policy, setPolicy] = useState<Policy | null>(null);
  const [revision, setRevision] = useState(0);
  function reload() {
    void run(async () => {
      const reply = await getDaemonBalance();
      setPolicy(readPolicy(reply));
      setRevision(previous => previous + 1);
      return "Loaded delegation policy";
    });
  }
  function save(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!policy) return;
    const data = new FormData(event.currentTarget);
    void run(async () => {
      const next = { ...policy };
      for (const [key] of limits) next[key] = Number(data.get(key));
      for (const [key, label] of advanced) {
        try {
          next[key] = JSON.parse(String(data.get(key)));
        } catch {
          return label + " must contain valid JSON.";
        }
      }
      const current = readPolicy(await getDaemonBalance());
      if (JSON.stringify(current) !== JSON.stringify(policy)) {
        return "Policy changed elsewhere. Reload before saving.";
      }
      const saved = await putDaemonBalancePolicy(readPolicy({ policy: next }));
      setPolicy(readPolicy(saved));
      return "Saved delegation policy";
    });
  }
  return (
    <article className="card">
      <div className="card-head">
        <h3>Delegation policy</h3>
        <button className="btn" disabled={busy} onClick={reload}>{policy ? "Reload policy" : "Load policy"}</button>
      </div>
      <p role="status">{status}</p>
      {policy && <form key={revision} onSubmit={save}>
        <fieldset disabled={busy}>
          {limits.map(([key, label, max]) => (
            <SettingRow key={key} label={label} htmlFor={key}>
              <input type="number" name={key} id={key} defaultValue={String(policy[key])} required
                min={key === "max_heavy_jobs" ? 1 : 0} max={max} step={key === "max_heavy_jobs" ? 1 : "any"} />
            </SettingRow>
          ))}
          <details>
            <summary>Node configuration (JSON)</summary>
            {advanced.map(([key, label]) => (
              <SettingRow key={key} label={label} htmlFor={key} wide>
                <textarea name={key} id={key} required defaultValue={JSON.stringify(policy[key], null, 2)} />
              </SettingRow>
            ))}
          </details>
          <div className="fw-settings-actions">
            <button className="btn primary" type="submit">Save delegation policy</button>
          </div>
        </fieldset>
      </form>}
    </article>
  );
}
