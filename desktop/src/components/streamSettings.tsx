import { useEffect, useRef, useState } from "react";
import { toggles } from "../panelWorkbench/panelFeeds";
import { object } from "../panelWorkbench/panelFeedModels";
import { MAX_PARALLEL_STREAMS } from "./provider-pacing/providerPacingModel";
import {
  ORCHESTRATOR_PAGE_CONFIG, formatStreamsOption, type DelegateSetting, type DelegateStreams,
} from "./orchestrator-page/orchestratorPageModel";

function validCount(n: number) {
  return Number.isInteger(n) && n >= 1 && n <= MAX_PARALLEL_STREAMS;
}

export function StreamInput({ label, value, disabled, allowUnlimited, onCommit }: {
  label: string;
  value: DelegateStreams;
  disabled?: boolean;
  allowUnlimited?: boolean;
  onCommit: (n: number | "unlimited") => void;
}) {
  const input = useRef<HTMLInputElement>(null);
  const dirty = useRef(false);
  // eslint-disable-next-line no-restricted-syntax -- sync only pristine fields after asynchronous saves.
  useEffect(() => {
    const field = input.current;
    const next = typeof value === "number" ? String(value) : "";
    if (field && !dirty.current && field.value !== next) field.value = next;
  }, [value]);
  function apply() {
    const field = input.current;
    if (!field?.reportValidity()) return;
    const next = field.value === "" && allowUnlimited ? "unlimited" : field.valueAsNumber;
    if (next !== "unlimited" && !validCount(next)) return;
    dirty.current = false;
    onCommit(next);
  }
  return <div className="orch-menu-group">
    <label>{label} <input ref={input} onChange={() => { dirty.current = true; }} type="number" min={1} max={MAX_PARALLEL_STREAMS}
      step={1} inputMode="numeric" required={!allowUnlimited} disabled={disabled}
      defaultValue={typeof value === "number" ? value : ""}
      placeholder={disabled ? "Loading" : formatStreamsOption(value)}
      onKeyDown={e => { if (e.key === "Enter") { e.preventDefault(); apply(); } }} /></label>
    <button className="btn" type="button" disabled={disabled} onClick={apply}>Apply</button>
  </div>;
}

const defaults: DelegateSetting = { mode: "smart", streams: ORCHESTRATOR_PAGE_CONFIG.defaultDelegateStreams };

export function readDelegation(raw: unknown): DelegateSetting {
  if (raw == null) return defaults;
  const { mode, enabled, max_streams: limit } = object(raw);
  const streams = limit === "auto" || limit === "unlimited" ? limit : Number(limit);
  if ((mode !== "off" && mode !== "smart" && mode !== "full") || enabled !== (mode !== "off")
    || (typeof streams === "number" && !validCount(streams))) throw new Error("Invalid delegation settings");
  return { mode: mode === "full" ? "all" : mode, streams, ...(object(raw).always_delegate === true ? { always: true } : {}) };
}

export async function saveDelegation(change: Partial<DelegateSetting>) {
  const auto_delegation = {
    ...(change.always === undefined ? {} : { always_delegate: change.always }),
    ...(change.mode === undefined ? {} : {
      mode: change.mode === "all" ? "full" : change.mode, enabled: change.mode !== "off",
    }),
    ...(change.streams === undefined ? {} : { max_streams: String(change.streams) }),
  };
  const saved = (await toggles({ auto_delegation })).auto_delegation;
  if (!saved) throw new Error("Missing saved delegation settings");
  const confirmed = readDelegation(saved);
  if ((change.mode !== undefined && confirmed.mode !== change.mode)
    || (change.always !== undefined && Boolean(confirmed.always) !== change.always)
    || (change.streams !== undefined && confirmed.streams !== change.streams)) throw new Error("Delegation not confirmed");
  return confirmed;
}

export function useDelegateSettings(live: boolean) {
  const [setting, setSetting] = useState(defaults);
  const [loadError, setLoadError] = useState<string>();
  const [saveError, setSaveError] = useState<string>();
  const pending = useRef(Promise.resolve());
  const confirmed = useRef<DelegateSetting | null>(null);
  // eslint-disable-next-line no-restricted-syntax -- sync the live daemon snapshot until a newer local edit wins.
  useEffect(() => {
    if (!live) return;
    let active = true;
    const initial = pending.current;
    void initial.then(async () => {
      if (!active || initial !== pending.current) return;
      const data = await toggles();
      if (!active || initial !== pending.current) return;
      const next = readDelegation(data.auto_delegation);
      confirmed.current = next;
      setSetting(next);
      setLoadError(undefined);
    }).catch(() => {
      if (active && initial === pending.current) setLoadError("Could not load delegation settings.");
    });
    return () => { active = false; };
  }, [live]);
  function pick(change: Partial<DelegateSetting>) {
    if (!live || change.always === undefined) setSetting(prev => ({ ...prev, ...change }));
    if (!live) return;
    const job = pending.current.then(async () => {
      const saved = await saveDelegation(change);
      if (pending.current !== job) return;
      confirmed.current = saved;
      setSetting(saved);
      setLoadError(undefined);
      setSaveError(undefined);
    }).catch(() => {
      if (pending.current === job) {
        if (confirmed.current) setSetting(confirmed.current);
        setSaveError("Could not save delegation settings to the daemon.");
      }
    });
    pending.current = job;
  }
  return { ...setting, pick, syncError: saveError ?? loadError };
}

type Limits = Record<string, number | "unlimited">;
export function useProviderLimits(live: boolean) {
  const [values, setValues] = useState<Limits>();
  const [providers, setProviders] = useState<Record<string, unknown>>({});
  const [error, setError] = useState<string>();
  const pending = useRef(Promise.resolve());
  // eslint-disable-next-line no-restricted-syntax -- refresh daemon limits when the Advanced tab opens.
  useEffect(() => {
    if (!live) return;
    let active = true;
    const initial = pending.current;
    void initial.then(() => toggles()).then(data => {
      if (!active || initial !== pending.current) return;
      const limits: Limits = {};
      // The daemon omits an empty provider_granularity map.
      const saved = data.provider_granularity ?? {};
      const providers = object(saved);
      if (providers !== saved) throw new Error("Invalid provider settings");
      for (const [id, row] of Object.entries(providers)) {
        const n = object(row).stream_limit;
        if (typeof n === "number" && Number.isSafeInteger(n) && n > 0) limits[id] = n;
      }
      setProviders(providers);
      setValues(limits);
      setError(undefined);
    }).catch(() => { if (active) setError("Could not load provider stream limits."); });
    return () => { active = false; };
  }, [live]);
  function save(id: string, value: number | "unlimited") {
    if (value !== "unlimited" && !validCount(value)) {
      setError(`Enter a stream limit from 1 to ${MAX_PARALLEL_STREAMS}.`);
      return;
    }
    const stream_limit = value === "unlimited" ? null : value;
    pending.current = pending.current.then(async () => {
      const saved = await toggles({ provider_granularity: { [id]: { stream_limit } } });
      if (object(object(saved.provider_granularity)[id]).stream_limit !== stream_limit) throw new Error();
      setValues(prev => ({ ...prev, [id]: value }));
      setError(undefined);
    }).catch(() => setError("Could not confirm the provider stream limit."));
  }
  return { values, error, save, providers };
}
