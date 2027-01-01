import { useEffect, useState, type Dispatch } from "react";
import type { AgentBrainAction, AgentFileEntry } from "./agentBrainState";

/// What one agent's daemon memory slot held when the panel loaded it, or after this panel last saved it.
export interface AgentFileBaseline {
  /// Null when the slot did not exist.
  sha256: string | null;
  /// The file this panel would write for the unedited entry. Null when the slot did not exist.
  rendered: string | null;
}
export type AgentFileBaselines = Map<string, AgentFileBaseline>;

export type LoadAgentFiles = (files: readonly AgentFileEntry[]) => Promise<{ files: AgentFileEntry[]; baselines: AgentFileBaselines }>;

/// Reads daemon agent memory once, before the agent files can be edited or applied.
export function useAgentFileSettings(load: LoadAgentFiles | undefined, files: AgentFileEntry[], dispatch: Dispatch<AgentBrainAction>) {
  const [drafts] = useState(files);
  const [status, setStatus] = useState(load ? "loading" : "ready");
  const [baselines, setBaselines] = useState<AgentFileBaselines>(() => new Map());
  // eslint-disable-next-line no-restricted-syntax -- synchronize the initial daemon snapshot, ignoring late replies after unmount.
  useEffect(() => {
    if (!load) return;
    let live = true;
    void load(drafts).then((loaded) => {
      if (!live) return;
      dispatch({ type: "load_agent_files", files: loaded.files });
      setBaselines(loaded.baselines);
      setStatus("ready");
    }, () => { if (live) setStatus("failed"); });
    return () => { live = false; };
  }, [load, drafts, dispatch]);
  const agentNotice = status === "loading" ? "Reading daemon agent files..."
    : status === "failed" ? "Agent files unavailable. Reopen the panel to retry." : undefined;
  return { baselines, agentNotice };
}
