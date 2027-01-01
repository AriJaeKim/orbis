import { Suspense } from "react";
import { PanelErrorBoundary } from "../components/PanelErrorBoundary";
import { SubagentInspectorDrawer, T3ThreadTranscript } from "../lazyPanels";
import type { ThreadView } from "./threadView";
import type { Delegates } from "./useDelegates";

interface SubagentHostProps {
  open: boolean;
  live: boolean;
  shellInert: boolean;
  root: ThreadView["subagentTreeRoot"];
  selectedId: string | null;
  onSelect: (id: string | null) => void;
  onCancelDelegate: Delegates["handleCancelDelegate"];
  onClose: () => void;
}

export function SubagentHost({
  open, live, shellInert, root, selectedId, onSelect, onCancelDelegate, onClose,
}: SubagentHostProps) {
  return (
    <div hidden={!open} className={open ? "subagent-drawer-host" : undefined}
      data-testid={open ? "subagent-drawer-host" : undefined}>
      <PanelErrorBoundary name="Subagents" onDismiss={onClose}>
        <Suspense fallback={null}>
          <SubagentInspectorDrawer
            open={open}
            root={root}
            selectedId={selectedId}
            onSelectNode={(nodeId) => onSelect(nodeId)}
            onBack={() => onSelect(null)}
            onStop={live ? (nodeId) => onCancelDelegate(nodeId, true) : undefined}
            renderDetail={(id) => live && id.startsWith("t3:")
              ? <PanelErrorBoundary key={id} name="Transcript"><T3ThreadTranscript threadId={id} /></PanelErrorBoundary>
              : null}
            disableEscape={shellInert}
            onClose={onClose}
          />
        </Suspense>
      </PanelErrorBoundary>
    </div>
  );
}
