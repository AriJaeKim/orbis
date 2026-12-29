// Providers, exact models and other runners on this computer, with the Quick Connect handoff.
import { Suspense, lazy, useState } from "react";
import type { OnboardingDiscovery, OnboardingProvider } from "../../generated/v1-contract";
import { ageText, yesNo } from "./onboardingText";
import { toggleModel, toggleRunner, type SetupDraft } from "./setupDraft";
import { Check, Reasons } from "./setupParts";

const QuickConnect = lazy(() => import("./QuickConnectHandoff"));

export interface ChoiceProps {
  discovery: OnboardingDiscovery;
  draft: SetupDraft;
  busy: boolean;
  onChange: (draft: SetupDraft) => void;
}

export interface ProviderChoicesProps extends ChoiceProps {
  nowMs: number;
  onRecheck: () => void;
  onRefreshModels: (provider: string, model?: string) => void;
}

function ModelChoices({ entry, draft, onChange }: { entry: OnboardingProvider } & Pick<ChoiceProps, "draft" | "onChange">) {
  const chosen = draft.runners[entry.provider];
  if (!chosen) return null;
  const current = entry.models.filter((model) => !model.retired);
  return (
    <fieldset className="po-group">
      <legend>{entry.provider} models</legend>
      {!current.length && <p className="fms-note">No model list. Refresh models or connect the provider first.</p>}
      <div className="po-models">
        {current.map((model) => (
          <Check key={model.id} checked={chosen.includes(model.id)}
            label={<>{model.label} <code>{model.id}</code></>}
            onChange={(on) => onChange(toggleModel(draft, entry.provider, model.id, on))} />
        ))}
      </div>
    </fieldset>
  );
}

export function ProviderChoices(props: ProviderChoicesProps) {
  const { discovery, draft, busy, nowMs, onChange, onRecheck, onRefreshModels } = props;
  const [connecting, setConnecting] = useState(false);
  const builtin = new Map(discovery.runners.filter((r) => r.kind === "builtin").map((r) => [r.id, r]));
  const others = discovery.runners.filter((runner) => runner.kind !== "builtin");
  const pick = (id: string, on: boolean) => onChange(toggleRunner(draft, id, on));
  return (
    <section className="po-stack" aria-label="Providers and models">
      <div className="ob-section-head">
        <h5 className="ob-section-title">Providers and models</h5>
        <div className="po-actions">
          <button type="button" className="btn" aria-expanded={connecting} onClick={() => setConnecting(!connecting)}>
            {connecting ? "Close Quick Connect" : "Quick Connect"}
          </button>
          <button type="button" className="btn" disabled={busy} onClick={onRecheck}>Check again</button>
        </div>
      </div>
      {connecting && (
        <Suspense fallback={<p className="fms-note" role="status">Loading Quick Connect…</p>}>
          <QuickConnect />
          <p className="fms-note">After you sign in, choose Check again.</p>
        </Suspense>
      )}
      <div className="fms-matrix-wrap">
        <table className="fms-matrix">
          <caption className="fms-note">Provider status on {discovery.host}</caption>
          <thead>
            <tr>
              <th scope="col" className="fms-col-machine">Use</th><th scope="col">Installed</th><th scope="col">Enabled</th>
              <th scope="col">Signed in</th><th scope="col">On hold</th><th scope="col">Work here</th>
              <th scope="col">Work from others</th><th scope="col">Models</th>
            </tr>
          </thead>
          <tbody>
            {discovery.providers.map((entry) => (
              <tr key={entry.provider} data-provider={entry.provider}>
                <td className="fms-col-machine">
                  <Check label={entry.provider} checked={entry.provider in draft.runners} onChange={(on) => pick(entry.provider, on)} />
                  <Reasons codes={entry.reasons} />
                </td>
                <td>{yesNo(entry.installed)}</td>
                <td>{yesNo(builtin.get(entry.provider)?.enabled ?? builtin.get(entry.instance)?.enabled)}</td>
                <td>{yesNo(entry.authenticated)}</td>
                <td>{yesNo(!entry.admitted)}</td>
                <td>{yesNo(entry.local_eligible)}</td>
                <td>{yesNo(entry.remote_eligible)}</td>
                <td>
                  {entry.models.filter((model) => !model.retired).length || "None listed"}
                  <div className="fms-note">{entry.catalog_id} list, {ageText(entry.catalog_fetched_at, nowMs)}</div>
                  <button type="button" className="fms-reset-btn" disabled={busy} aria-label={`Refresh ${entry.provider} models`}
                    onClick={() => onRefreshModels(entry.catalog_id, entry.models.find((model) => !model.retired)?.id)}>
                    Refresh models
                  </button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {discovery.providers.map((entry) => <ModelChoices key={entry.provider} entry={entry} draft={draft} onChange={onChange} />)}
      {others.length > 0 && (
        <fieldset className="po-group">
          <legend>Other runners on this computer</legend>
          {others.map((runner) => (
            <Check key={runner.id} checked={runner.id in draft.runners} onChange={(on) => pick(runner.id, on)}
              label={`${runner.name} (${runner.kind === "local_llm" ? "local model" : "custom harness"})`}
              detail={<>Installed: {yesNo(runner.installed)}. Enabled: {yesNo(runner.enabled)}. Work from others: {yesNo(runner.remote_eligible)}. <Reasons codes={runner.reasons} /></>} />
          ))}
        </fieldset>
      )}
    </section>
  );
}
