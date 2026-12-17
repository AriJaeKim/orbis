// Applies the shared thread density preference (text-first by default) to the Live Chat composer
// without changing LiveChatComposerPanel itself; styling lives in liveChatTextLayout.css.

import type { ReactNode } from "react";
import {
  resolveThreadDensityPreset,
  useCustomThreadLayout,
  useThreadDensity,
  type CustomThreadLayout,
  type ThreadDensity,
} from "../../threadDensity";
import { ThreadDensityToggle } from "../../ThreadDensityToggle";
import "./liveChatTextLayout.css";

export interface LiveChatDensityViewProps {
  density: ThreadDensity;
  onDensityChange?: (density: ThreadDensity) => void;
  customLayout?: CustomThreadLayout;
  children: ReactNode;
}

export function LiveChatDensityView({ density, onDensityChange, customLayout, children }: LiveChatDensityViewProps) {
  const preset = resolveThreadDensityPreset(density, customLayout);
  return (
    <div className={`lc-density-frame lc-density-${preset}`} data-density={density}>
      {onDensityChange && (
        <div className="lc-density-bar">
          <ThreadDensityToggle density={density} onChange={onDensityChange} customLayout={customLayout} />
        </div>
      )}
      {children}
    </div>
  );
}

export function LiveChatDensityFrame({ children }: { children: ReactNode }) {
  const [density, setDensity] = useThreadDensity();
  const [customLayout] = useCustomThreadLayout();
  return <LiveChatDensityView density={density} onDensityChange={setDensity} customLayout={customLayout}>{children}</LiveChatDensityView>;
}
