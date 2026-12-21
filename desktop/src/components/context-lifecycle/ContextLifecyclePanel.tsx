import { useContext } from "react";
import { WorkbenchChatContext } from "../live-chat/WorkbenchChatContext";
import { BookmarkActionsSection } from "./BookmarkActionsSection";
import { EvaluatorSection, ProfileOverridesSection } from "./ContextLifecycleSections";
import { defaultLifecycleClient, type LifecycleClient } from "./lifecycleClient";
import { useContextLifecycle } from "./useContextLifecycle";
import "./contextLifecycle.css";

export interface ContextLifecyclePanelProps {
  client?: LifecycleClient;
  activeThreadId?: string | null;
  confirmAction?: (message: string) => boolean;
  copyToClipboard?: (text: string) => Promise<void>;
}

export function ContextLifecyclePanel({
  client = defaultLifecycleClient,
  activeThreadId: activeThreadProp,
  confirmAction,
  copyToClipboard,
}: ContextLifecyclePanelProps = {}) {
  const chatCtx = useContext(WorkbenchChatContext);
  const liveActiveId = (activeThreadProp ?? chatCtx.thread?.id ?? "").trim();
  const state = useContextLifecycle({ client, liveActiveId, confirmAction, copyToClipboard });

  return (
    <section className="cl-panel" aria-label="Context Lifecycle" data-testid="context-lifecycle-panel">
      <div className="cl-card">
        <form className="cl-actions" onSubmit={state.handleLoadSubmit}>
          <label className="cl-field" style={{ flex: 1 }}>
            <span>Thread key</span>
            <input
              name="thread_key"
              className="cl-input"
              placeholder="orbis:main-console or t3:<id>"
              value={state.keyInput}
              onChange={(e) => state.onKeyChange(e.target.value)}
            />
          </label>
          <button type="submit" className="btn" disabled={state.busy}>Load thread</button>
          <button type="button" className="btn" disabled={state.busy} onClick={state.onRefresh}>
            Refresh
          </button>
        </form>
        <p className="cl-status" role="status" data-testid="lifecycle-status">{state.statusText}</p>
      </div>

      <section className="cl-card" aria-label="Thread Health">
        <div className="cl-card-head">
          <h3 className="cl-title">Thread Health</h3>
          {state.mlExcluded && (
            <strong className="cl-badge cl-badge-ml" data-testid="lifecycle-ml-badge">
              ML-Isolated (Claude Excluded)
            </strong>
          )}
        </div>
        <p className="cl-status" data-testid="lifecycle-health-summary">{state.healthSummary}</p>
        <p className="cl-status" data-testid="lifecycle-health-warnings">{state.healthWarnings}</p>
      </section>

      <ProfileOverridesSection
        draft={state.profileDraft}
        effectivePolicy={state.effectivePolicy}
        overriddenFields={state.overriddenFields}
        profileError={state.profileError}
        controlsDisabled={!state.keyMatches}
        canReset={state.keyMatches || state.resetMatches}
        busy={state.busy}
        onFieldChange={state.onFieldChange}
        onSave={state.handleSaveProfile}
        onReset={state.onResetOverrides}
      />

      <EvaluatorSection
        draft={state.evalDraft}
        output={state.evalOutput}
        disabled={!state.keyMatches || state.busy}
        onChange={state.setEvalDraft}
        onSubmit={state.handleEvaluate}
      />

      <BookmarkActionsSection
        bookmarkInfo={state.bookmarkInfo}
        bookmarkPreview={state.bookmarkPreview}
        bookmarkSummary={state.bookmarkSummary}
        bookmarkGoals={state.bookmarkGoals}
        bookmarkNext={state.bookmarkNext}
        clearLastMsg={state.clearLastMsg}
        clearHandoff={state.clearHandoff}
        restoreSha={state.restoreSha}
        restorePrompt={state.restorePrompt}
        keyMatches={state.keyMatches}
        isNative={state.isNative}
        bookmarkStale={state.bookmarkStale}
        busy={state.busy}
        onBookmarkSummaryChange={state.onBookmarkSummaryChange}
        onBookmarkGoalsChange={state.onBookmarkGoalsChange}
        onBookmarkNextChange={state.onBookmarkNextChange}
        onSaveBookmark={state.handleSaveBookmark}
        onClearLastMsgChange={state.onClearLastMsgChange}
        onClearHandoffChange={state.onClearHandoffChange}
        onClear={state.handleClear}
        onRestoreShaChange={state.onRestoreShaChange}
        onRestore={state.handleRestore}
        onCopyPrompt={state.handleCopyPrompt}
      />
    </section>
  );
}

export default ContextLifecyclePanel;
