import type { CSSProperties } from "react";

interface HostBadgeProps {
  name?: string | null;
  className?: string;
  style?: CSSProperties;
}

/** The computer that runs a thread or delegate. Nothing is shown when the daemon did not name it. */
export function HostBadge({ name, className = "fw-mono-meta", style }: HostBadgeProps) {
  if (!name) return null;
  return (
    <span className={className} data-host-name={name} title={`Runs on ${name}`} style={{ textTransform: "none", ...style }}>
      {name}
    </span>
  );
}
