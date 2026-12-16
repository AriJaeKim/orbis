// Applies the shared thread density preference (text-first by default) to the Live Chat composer
// without changing LiveChatComposerPanel itself; styling lives in liveChatTextLayout.css.

import type { ReactNode } from "react";
import { useThreadDensity, type ThreadDensity } from "../../threadDensity";
import { ThreadDensityToggle } from "../../ThreadDensityToggle";
import "./liveChatTextLayout.css";

export interface LiveChatDensityViewProps {
  density: ThreadDensity;
  onDensityChange?: (density: ThreadDensity) => void;
  children: ReactNode;
}

export function LiveChatDensityView({ density, onDensityChange, children }: LiveChatDensityViewProps) {
  return (
    <div className={`lc-density-frame lc-density-${density}`} data-density={density}>
      {onDensityChange && (
        <div className="lc-density-bar">
          <ThreadDensityToggle density={density} onChange={onDensityChange} />
        </div>
      )}
      {children}
    </div>
  );
}

export function LiveChatDensityFrame({ children }: { children: ReactNode }) {
  const [density, setDensity] = useThreadDensity();
  return <LiveChatDensityView density={density} onDensityChange={setDensity}>{children}</LiveChatDensityView>;
}
