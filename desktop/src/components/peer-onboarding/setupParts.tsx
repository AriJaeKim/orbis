import { useId, type ReactNode } from "react";
import { codeText } from "./onboardingText";

/** Moves focus to a step heading when it appears, so a keyboard or screen reader user lands on the new step. */
export const focusOnMount = (element: HTMLElement | null) => element?.focus();

export function StepHeading({ children }: { children: ReactNode }) {
  return <h4 className="ob-section-title" tabIndex={-1} ref={focusOnMount}>{children}</h4>;
}

export interface CheckProps {
  label: ReactNode;
  detail?: ReactNode;
  checked: boolean;
  disabled?: boolean;
  onChange: (checked: boolean) => void;
}

export function Check({ label, detail, checked, disabled, onChange }: CheckProps) {
  const detailId = useId();
  return (
    <div className="po-choice">
      <label className="po-choice">
        <input type="checkbox" checked={checked} disabled={disabled} aria-describedby={detail ? detailId : undefined}
          onChange={(event) => onChange(event.target.checked)} />
        <span>{label}</span>
      </label>
      {detail && <small id={detailId} className="fms-note">{detail}</small>}
    </div>
  );
}

export function Reasons({ codes }: { codes: string[] }) {
  return codes.length ? <span className="fms-note">{codes.map(codeText).join(". ")}</span> : null;
}
