// The chat destination: tools row, threads drawer and orchestrator page.

import { Suspense } from "react";
import { SkipWhileHidden } from "../chatViewport";
import type { SendPromptHandler, StreamEntry } from "../components/orchestrator-page/orchestratorPageModel";
import { PanelErrorBoundary } from "../components/PanelErrorBoundary";
import { OrchestratorPage, preloadSubagents, preloadThreads, ThreadsWorkspaceDrawer } from "../lazyPanels";
import { panelId, tabId } from "../NavTabs";
import { PROMPTER_LABEL, prompterStateFromThread } from "../prompterShell";
import type { ExperienceMode } from "../shellState";
import { ThreadsToggleButton } from "../ThreadsToggleButton";
import type { DashboardSnapshot } from "../types";
import type { ThreadView } from "./threadView";
import type { DaemonEventStream } from "./useDaemonEventStream";
import type { ThreadActions } from "./useThreadActions";
import type { ThreadsDrawer } from "./useThreadsDrawer";
import type { WorkspaceModel } from "./useWorkspaceHistory";

interface ChatHostProps {
  open: boolean;
  live: boolean;
  mode: ExperienceMode;
  shellInert: boolean;
  snapshot: DashboardSnapshot | null;
  entries: readonly StreamEntry[];
  onSendPrompt: SendPromptHandler | undefined;
  model: WorkspaceModel;
  view: ThreadView;
  actions: ThreadActions;
  stream: DaemonEventStream;
  drawer: ThreadsDrawer;
  subagentsOpen: boolean;
  onOpenSubagents: () => void;
  onCloseSubagents: () => void;
  onBack: () => void;
}

export function ChatHost({
  open, live, mode, shellInert, snapshot, entries, onSendPrompt, model, view, actions, stream, drawer,
  subagentsOpen, onOpenSubagents, onCloseSubagents, onBack,
}: ChatHostProps) {
  const { workspace, threadPageById } = model;
  const {
    threadSummaries, delegateList, activeThread, selectedThreadId, workingSubagentsCount,
    sideChatItems, activeExecutionStage, prompterThreadPills,
  } = view;
  const {
    handleSelectThread, handleLoadOlderMessages, handleRefreshThreadHistory, handleChangeThread, handleSelectSideChat,
  } = actions;
  const { summaryError, retrySummaries } = stream;
  const { threadsOpen, setThreadsOpen, threadsDrawerProps } = drawer;
  return (
    <div className="content prompter-host" role="tabpanel" id={panelId("chats")} aria-labelledby={tabId("chats")}
      hidden={!open} style={open ? undefined : { display: "none" }}>
      {open && <div className="head-actions chat-actions" role="group" aria-label="Chat tools">
        <ThreadsToggleButton
          open={threadsOpen}
          threads={threadSummaries}
          onToggle={() => setThreadsOpen((o) => !o)}
          onIntent={preloadThreads}
        />
        <button
          type="button"
          className="btn subagents-toggle-btn"
          aria-expanded={subagentsOpen}
          aria-label={subagentsOpen ? "Hide subagent inspector" : "Show subagent inspector"}
          data-subagents-toggle="true"
          onMouseEnter={preloadSubagents}
          onFocus={preloadSubagents}
          onClick={() => { if (subagentsOpen) onCloseSubagents(); else onOpenSubagents(); }}
        >
          <span>Subagents</span>
          {delegateList.length > 0 && (
            <span className="chip subagents-count-badge" data-badge="subagents-total">
              {delegateList.length}
            </span>
          )}
          {workingSubagentsCount > 0 && (
            <span className="badge subagents-working-badge" data-badge="subagents-working">
              {workingSubagentsCount} live
            </span>
          )}
        </button>
      </div>}
      {open && summaryError && (
        <div role="status">
          {summaryError} <button type="button" disabled={!live} onClick={() => void retrySummaries.current?.()}>Retry thread list</button>
        </div>
      )}
      <div style={{ display: "flex", gap: "12px", flex: 1, minHeight: 0 }}>
        {open && threadsOpen && (
          <PanelErrorBoundary name="Threads">
            <Suspense fallback={null}>
              <ThreadsWorkspaceDrawer {...threadsDrawerProps} />
            </Suspense>
          </PanelErrorBoundary>
        )}
        <div style={{ flex: 1, minWidth: 0 }}>
          <PanelErrorBoundary name={PROMPTER_LABEL}><SkipWhileHidden active={open}><Suspense fallback={null}>
            <OrchestratorPage
              syncDelegation={live}
              routeThread={live && activeThread?.role !== "project_feed" ? activeThread ?? undefined : undefined}
              state={prompterStateFromThread(
                snapshot,
                live,
                activeThread,
                workspace.promptInFlight,
                workspace.localReading,
              )}
              entries={entries}
              onSaveEffort={live ? (id, effort) => handleChangeThread(id, { type: "update", patch: { effort } }) : undefined}
              onSendPrompt={onSendPrompt}
              threadPills={threadsOpen ? undefined : prompterThreadPills}
              onSelectThread={handleSelectThread}
              executionStage={activeExecutionStage}
              disableEscape={!open || shellInert || subagentsOpen}
              onBack={onBack}
              sideChats={threadsOpen ? undefined : sideChatItems}
              activeSideChatId={selectedThreadId}
              onSelectSideChat={handleSelectSideChat}
              onInspectSubagents={onOpenSubagents}
              experienceMode={mode}
            />
            {/* Inside the boundary: a page requested before the lazy list mounts would land above its window. */}
            {selectedThreadId && threadPageById[selectedThreadId]?.gapCursor && (
              <button type="button" onClick={() => void handleLoadOlderMessages(true)} disabled={!live || threadPageById[selectedThreadId].loading}>
                Load missing messages
              </button>
            )}
            {selectedThreadId && threadPageById[selectedThreadId]?.hasMore && (
              <button type="button" onClick={() => void handleLoadOlderMessages()} disabled={!live || threadPageById[selectedThreadId]?.loading}>
                {threadPageById[selectedThreadId]?.loading ? "Loading older messages…" : "Load older messages"}
              </button>
            )}
            {selectedThreadId && threadPageById[selectedThreadId]?.refreshNeeded && (
              <button type="button" onClick={() => void handleRefreshThreadHistory()} disabled={!live || threadPageById[selectedThreadId]?.loading}>
                {threadPageById[selectedThreadId]?.loading ? "Refreshing thread history…" : "Refresh thread history"}
              </button>
            )}
          </Suspense></SkipWhileHidden></PanelErrorBoundary>
        </div>
      </div>
    </div>
  );
}
