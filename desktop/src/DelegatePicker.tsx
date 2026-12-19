import { CARBON } from "./carbon";
import type { DelegateTarget } from "./delegateTargets";

export interface DelegatePickerProps {
  delegateTargets?: DelegateTarget[];
  delegateTarget?: DelegateTarget;
  onTarget?: (target?: DelegateTarget) => void;
}

export function DelegatePicker({ delegateTargets, delegateTarget, onTarget }: DelegatePickerProps) {
  if (!delegateTargets) return null;
  return (
    <div>
      <select aria-label="Delegate provider" value={delegateTarget?.provider ?? ""}
        onChange={e => onTarget?.(delegateTargets.find(t => t.provider === e.target.value))}>
        <option value="">Parent provider</option>
        {delegateTargets.map(t => <option key={t.provider} value={t.provider} disabled={t.disabled}>
          {t.label}{t.disabled ? " - needs loopback bridge" : t.textOnly ? " - text only" : ""}
        </option>)}
      </select>
      {delegateTarget && delegateTarget.provider !== "auto" &&
        <input list={delegateTarget.provider === "agy" ? "agy-models" : undefined} aria-label="Delegate model" maxLength={128} value={delegateTarget.model}
          onChange={e => onTarget?.({ ...delegateTarget, model: e.target.value })} />}
      <datalist id="agy-models">
        <option value="gemini-helium" />
        <option value="gemini-4-neon" />
        <option value={CARBON.value}>{CARBON.label}</option>
      </datalist>
    </div>
  );
}
