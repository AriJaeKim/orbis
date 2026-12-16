// Shared layout toggle for thread surfaces (drawer + conversation). Hook-free; the caller owns state.

import { THREAD_DENSITY_LABEL, otherThreadDensity, type ThreadDensity } from "./threadDensity";

export interface ThreadDensityToggleProps {
  density: ThreadDensity;
  onChange: (density: ThreadDensity) => void;
  className?: string;
}

export function ThreadDensityToggle({ density, onChange, className }: ThreadDensityToggleProps) {
  const next = otherThreadDensity(density);
  return (
    <button
      type="button"
      className={`btn threads-density-toggle${className ? ` ${className}` : ""}`}
      data-action="toggle-density"
      data-density={density}
      aria-label={`Switch to ${THREAD_DENSITY_LABEL[next]} layout`}
      title={`Layout: ${THREAD_DENSITY_LABEL[density]}`}
      onClick={() => onChange(next)}
    >
      {THREAD_DENSITY_LABEL[next]}
    </button>
  );
}
